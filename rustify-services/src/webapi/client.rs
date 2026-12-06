use std::{
    collections::HashMap, fmt::Display, io::Read, path::PathBuf, sync::Arc, thread, time::Duration,
};

use im::Vector;

use itertools::Itertools;
use log::info;
use parking_lot::Mutex;
use rustify_core::{
    oauth::{self, WebApiToken},
    session::{
        client_token::{ClientTokenProvider, ClientTokenProviderHandle},
        login5::Login5,
        SessionService,
    },
    system_info::{OS, SPOTIFY_SEMANTIC_VERSION},
};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::json;
use std::sync::OnceLock;
use time::{Date, Month};
use ureq::{
    http::{Response, StatusCode},
    Agent, Body,
};

use rustify_model::{
    self as data, utils::sanitize_html_string, Album, AlbumLink, AlbumType, Artist, ArtistAlbums,
    ArtistInfo, ArtistLink, ArtistOverview, ArtistStats, Cached, DatePrecision, Episode, Error,
    Image, MixedView, Nav, Page, Playlist, PublicUser, Range, Recommendations,
    RecommendationsRequest, SearchResults, SearchTopic, Show, ShowLink, SpotifyUrl, Track,
    TrackCredits, TrackId, TrackLines, UserProfile,
};

use super::{cache::WebApiCache, local::LocalTrackManager};
use sanitize_html::{rules::predefined::DEFAULT, sanitize_str};

/// Limit for a whole Web API request, from connecting to reading the body.
const WEBAPI_TIMEOUT: Duration = Duration::from_secs(30);
/// Limit for opening the connection, so an unreachable host fails fast.
const WEBAPI_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Receives a refreshed Web API token, or `None` when the stored one should be
/// cleared to ask for a new login.
type TokenListener = Box<dyn Fn(Option<WebApiToken>) + Send + Sync>;

pub struct WebApi {
    agent: Agent,
    cache: WebApiCache,
    local_track_manager: Mutex<LocalTrackManager>,
    paginated_limit: usize,
    webapi_token: Mutex<Option<WebApiToken>>,
    webapi_client_id: Mutex<Option<String>>,
    // First-party session credentials, used for `api-partner.spotify.com`
    // (pathfinder GraphQL) calls, which reject the Web API OAuth token.
    session: Mutex<Option<SessionService>>,
    login5: Login5,
    client_token_provider: ClientTokenProviderHandle,
    // Hands refreshed tokens to the UI, which owns the config.
    token_listener: OnceLock<TokenListener>,
}

impl WebApi {
    pub fn new(
        proxy_url: Option<&str>,
        cache_base: Option<PathBuf>,
        paginated_limit: usize,
    ) -> Self {
        // Statuses are checked in `with_retry`, which needs to see 429s.
        // Development-mode apps can wait several seconds for some endpoints
        // (`v1/search` takes up to ~7.5 s), so the whole request gets a
        // generous limit while an unreachable host still fails fast.
        let mut agent = Agent::config_builder()
            .timeout_global(Some(WEBAPI_TIMEOUT))
            .timeout_connect(Some(WEBAPI_CONNECT_TIMEOUT))
            .http_status_as_error(false);
        if let Some(proxy_url) = proxy_url {
            let proxy = ureq::Proxy::new(proxy_url).ok();
            agent = agent.proxy(proxy);
        }
        let client_token_provider = ClientTokenProvider::new_shared(proxy_url);
        Self {
            agent: agent.build().into(),
            cache: WebApiCache::new(cache_base),
            local_track_manager: Mutex::new(LocalTrackManager::new()),
            paginated_limit,
            webapi_token: Mutex::new(None),
            webapi_client_id: Mutex::new(None),
            session: Mutex::new(None),
            login5: Login5::new(Some(Arc::clone(&client_token_provider)), proxy_url),
            client_token_provider,
            token_listener: OnceLock::new(),
        }
    }

    // Similar to how librespot does this https://github.com/librespot-org/librespot/blob/dev/core/src/version.rs
    fn user_agent() -> String {
        let platform = match OS {
            "macos" => "OSX",
            "windows" => "Win32",
            _ => "Linux",
        };
        format!(
            "Spotify/{} {}/0 (rustify/{})",
            SPOTIFY_SEMANTIC_VERSION,
            platform,
            env!("CARGO_PKG_VERSION")
        )
    }

    /// Update the cached Web API token and client ID (called from GUI on config changes).
    pub fn set_webapi_credentials(&self, client_id: Option<String>, token: Option<WebApiToken>) {
        *self.webapi_client_id.lock() = client_id;
        *self.webapi_token.lock() = token;
    }

    /// Set the callback that stores refreshed (or cleared) tokens. Only the
    /// first call has an effect.
    pub fn set_token_listener(
        &self,
        listener: impl Fn(Option<WebApiToken>) + Send + Sync + 'static,
    ) {
        let _ = self.token_listener.set(Box::new(listener));
    }

    /// Store a refreshed token in the config, or clear it to ask for a new
    /// login.
    fn persist_webapi_token(&self, token: Option<WebApiToken>) {
        if let Some(listener) = self.token_listener.get() {
            listener(token);
        }
    }

    /// Install the authenticated core session, used to mint the first-party
    /// tokens that `api-partner.spotify.com` requires.
    pub fn set_session(&self, session: SessionService) {
        *self.session.lock() = Some(session);
    }

    /// Mint the `(bearer, client-token)` pair accepted by `api-partner`.  Uses
    /// the Login5 access token from the core session plus a protobuf client
    /// token — the same credentials the web player and `Cdn` use.
    fn partner_token(&self) -> Result<(String, String), Error> {
        let session =
            self.session.lock().clone().ok_or_else(|| {
                Error::WebApiError("No active session for api-partner".to_string())
            })?;
        let access_token = self
            .login5
            .get_access_token(&session)
            .map_err(|err| Error::WebApiError(format!("Login5 token request failed: {err}")))?;
        let client_token = self
            .client_token_provider
            .get()
            .map_err(|err| Error::WebApiError(format!("client token request failed: {err}")))?;
        Ok((access_token.access_token, client_token))
    }

    fn access_token(&self) -> Result<String, Error> {
        let mut token_guard = self.webapi_token.lock();
        if let Some(ref token) = *token_guard {
            if !token.is_expired() {
                return Ok(token.access_token.clone());
            }
            // Try to refresh
            let client_id_guard = self.webapi_client_id.lock();
            if let (Some(ref client_id), Some(ref refresh_token)) =
                (&*client_id_guard, &token.refresh_token)
            {
                log::info!("Web API token expired, attempting refresh...");
                match oauth::refresh_webapi_token(client_id, refresh_token) {
                    Ok(new_token) => {
                        let access_token = new_token.access_token.clone();
                        self.persist_webapi_token(Some(new_token.clone()));
                        *token_guard = Some(new_token);
                        return Ok(access_token);
                    }
                    Err(e @ rustify_core::error::Error::OAuthInvalidGrant) => {
                        drop(client_id_guard);
                        *token_guard = None;
                        self.persist_webapi_token(None);
                        return Err(Error::WebApiError(e.to_string()));
                    }
                    Err(e) => {
                        log::error!("Failed to refresh Web API token: {e}");
                    }
                }
            }
        }
        Err(Error::WebApiError(
            "No valid Web API token available. Did you enable Web API for the Spotify Developer Client?".to_string(),
        ))
    }

    fn request(&self, request: &RequestBuilder) -> Result<Response<Body>, Error> {
        // `api-partner.spotify.com` rejects the Web API OAuth token, so those
        // requests carry the first-party Login5 bearer + client-token instead.
        // Credentials are only ever sent to Spotify, not to e.g. image CDNs.
        let (token, client_token) = if !request.base_uri.ends_with(".spotify.com") {
            (None, None)
        } else if request.partner_auth {
            let (bearer, client_token) = self.partner_token()?;
            (Some(bearer), Some(client_token))
        } else {
            (Some(self.access_token()?), None)
        };
        let url = request.build();

        fn configure_request<B>(
            mut req: ureq::RequestBuilder<B>,
            token: Option<&str>,
            client_token: Option<&str>,
            headers: &HashMap<String, String>,
        ) -> ureq::RequestBuilder<B> {
            if let Some(token) = token {
                req = req.header("Authorization", &format!("Bearer {token}"));
            }
            if let Some(client_token) = client_token {
                req = req.header("client-token", client_token);
            }
            headers
                .iter()
                .fold(req, |current_req, (k, v)| current_req.header(k, v))
        }

        let token = token.as_deref();
        let ct = client_token.as_deref();
        let headers = request.get_headers();
        match request.get_method() {
            Method::Get => configure_request(self.agent.get(&url), token, ct, headers)
                .call()
                .map_err(|err| Error::WebApiError(err.to_string())),
            Method::Post => configure_request(self.agent.post(&url), token, ct, headers)
                .send_json(request.get_body())
                .map_err(|err| Error::WebApiError(err.to_string())),
            Method::Put => configure_request(self.agent.put(&url), token, ct, headers)
                .send_json(request.get_body())
                .map_err(|err| Error::WebApiError(err.to_string())),
            Method::Delete => configure_request(self.agent.delete(&url), token, ct, headers)
                .force_send_body()
                .send_json(request.get_body())
                .map_err(|err| Error::WebApiError(err.to_string())),
        }
    }

    fn with_retry(f: impl Fn() -> Result<Response<Body>, Error>) -> Result<Response<Body>, Error> {
        const MAX_RETRIES: u32 = 4;
        // Spotify can ask to wait for hours; don't block a worker that long.
        const MAX_RETRY_AFTER_SECS: u64 = 30;

        let mut attempt = 0;
        loop {
            let response = f()?;
            let status = response.status();
            if status == StatusCode::TOO_MANY_REQUESTS && attempt < MAX_RETRIES {
                let secs = response
                    .headers()
                    .get("Retry-After")
                    .and_then(|secs| secs.to_str().ok()?.trim().parse::<u64>().ok())
                    .unwrap_or(1 << attempt);
                if secs <= MAX_RETRY_AFTER_SECS {
                    log::warn!("rate limited by Spotify, retrying in {secs}s");
                    thread::sleep(Duration::from_secs(secs));
                    attempt += 1;
                    continue;
                }
            }
            if !status.is_success() {
                return Err(Error::WebApiStatus(status.as_u16()));
            }
            return Ok(response);
        }
    }

    /// Send a request, retrying on rate limits, and log a failure with the
    /// endpoint it came from.  The UI only shows the error text, so the log
    /// is the only place that says which call failed.
    fn send(&self, request: &RequestBuilder) -> Result<Response<Body>, Error> {
        Self::with_retry(|| self.request(request)).inspect_err(|err| match err {
            Error::WebApiStatus(403 | 404) if request.has_fallback => {
                log::debug!("{} failed: {err}", request.describe());
            }
            _ => log::warn!("{} failed: {err}", request.describe()),
        })
    }

    /// Send a request with an empty JSON object, throw away the response body.
    /// Use for POST/PUT/DELETE requests.
    fn send_empty_json(&self, request: &RequestBuilder) -> Result<(), Error> {
        self.send(request).map(|_| ())
    }

    /// Send a request and return the deserialized JSON body.  Use for GET
    /// requests.
    fn load<T: DeserializeOwned>(&self, request: &RequestBuilder) -> Result<T, Error> {
        let mut response = self.send(request)?;
        response.body_mut().read_json().map_err(|err| {
            log::warn!("{} returned an unexpected body: {err}", request.describe());
            Error::WebApiError(err.to_string())
        })
    }

    /// Send a request using `self.load()`, but only if it isn't already present
    /// in cache.
    ///
    /// The value comes back in an `Arc` only because `data::Cached` needs
    /// `T: Data` (the UI toolkit's trait), which `Arc<T>` always is, so the
    /// parsed responses don't have to implement it. That can go once
    /// `Cached` drops the bound.
    fn load_cached<T: DeserializeOwned + 'static>(
        &self,
        request: &RequestBuilder,
        bucket: &str,
        key: &str,
    ) -> Result<Cached<Arc<T>>, Error> {
        if let Some(file) = self.cache.get(bucket, key) {
            let cached_at = file.metadata()?.modified()?;
            let value = serde_json::from_reader(file)?;
            Ok(Cached::new(Arc::new(value), cached_at))
        } else {
            let response = self.send(request)?;
            let body = {
                let mut reader = response.into_body().into_reader();
                let mut body = Vec::new();
                reader.read_to_end(&mut body)?;
                body
            };
            let value = serde_json::from_slice(&body).inspect_err(|err| {
                log::warn!("{} returned an unexpected body: {err}", request.describe());
            })?;
            self.cache.set(bucket, key, &body);
            Ok(Cached::fresh(Arc::new(value)))
        }
    }

    /// Iterate a paginated result set by sending `request` with added
    /// pagination parameters.  Mostly used through `load_all_pages`.
    fn for_all_pages<T: DeserializeOwned + Clone>(
        &self,
        request: &RequestBuilder,
        mut func: impl FnMut(Page<T>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        // TODO: Some result sets, like very long playlists and saved tracks/albums can
        // be very big.  Implement virtualized scrolling and lazy-loading of results.
        let mut limit = 50;
        let mut offset = 0;
        loop {
            let req = request
                .clone()
                .query("limit".to_string(), limit.to_string())
                .query("offset".to_string(), offset.to_string());
            let page: Page<T> = self.load(&req)?;

            let page_total = page.total;
            let page_offset = page.offset;
            let page_limit = page.limit;
            func(page)?;

            if page_total > offset && offset < self.paginated_limit {
                limit = page_limit;
                offset = page_offset + page_limit;
            } else {
                break Ok(());
            }
        }
    }

    /// Very similar to `for_all_pages`, but only returns a certain number of results
    fn for_some_pages<T: DeserializeOwned + Clone>(
        &self,
        request: &RequestBuilder,
        lim: usize,
        mut func: impl FnMut(Page<T>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut limit = 50;
        let mut offset = 0;
        if lim < limit {
            limit = lim;
            let req = request
                .clone()
                .query("limit".to_string(), limit.to_string())
                .query("offset".to_string(), offset.to_string());

            let page: Page<T> = self.load(&req)?;

            func(page)?;
        } else {
            loop {
                let req = request
                    .clone()
                    .query("limit".to_string(), limit.to_string())
                    .query("offset".to_string(), offset.to_string());

                let page: Page<T> = self.load(&req)?;

                let page_total = limit / lim;
                let page_offset = page.offset;
                let page_limit = page.limit;
                func(page)?;

                if page_total > offset && offset < self.paginated_limit {
                    limit = page_limit;
                    offset = page_offset + page_limit;
                } else {
                    break;
                }
            }
        }
        Ok(())
    }
    /// Load a paginated result set by sending `request` with added pagination
    /// parameters and return the aggregated results.  Use with GET requests.
    fn load_all_pages<T: DeserializeOwned + Clone>(
        &self,
        request: &RequestBuilder,
    ) -> Result<Vector<T>, Error> {
        let mut results = Vector::new();

        self.for_all_pages(request, |page| {
            results.append(page.items);
            Ok(())
        })?;

        Ok(results)
    }

    /// Does a similar thing as `load_all_pages`, but limiting the number of results
    fn load_some_pages<T: DeserializeOwned + Clone>(
        &self,
        request: &RequestBuilder,
        number: usize,
    ) -> Result<Vector<T>, Error> {
        let mut results = Vector::new();

        self.for_some_pages(request, number, |page| {
            results.append(page.items);
            Ok(())
        })?;

        Ok(results)
    }

    /// Load local track files from the official client's database.
    pub fn load_local_tracks(&self, username: &str) {
        if let Err(err) = self
            .local_track_manager
            .lock()
            .load_tracks_for_user(username)
        {
            log::error!("failed to read local tracks: {err}");
        }
    }

    fn load_and_return_home_section(&self, request: &RequestBuilder) -> Result<MixedView, Error> {
        #[derive(Deserialize)]
        pub struct Welcome {
            data: WelcomeData,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct WelcomeData {
            home_sections: HomeSections,
        }

        #[derive(Deserialize)]
        pub struct HomeSections {
            sections: Vec<Section>,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct Section {
            data: SectionData,
            section_items: SectionItems,
        }

        #[derive(Deserialize)]
        pub struct SectionData {
            title: Title,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct Title {
            text: String,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct SectionItems {
            items: Vec<Item>,
        }

        #[derive(Deserialize)]
        pub struct Item {
            content: Content,
        }

        #[derive(Deserialize)]
        pub struct Content {
            data: ContentData,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct ContentData {
            #[serde(rename = "__typename")]
            typename: DataTypename,
            name: Option<String>,
            uri: Option<String>,

            // Playlist-specific fields
            attributes: Option<Vec<Attribute>>,
            description: Option<String>,
            images: Option<Images>,
            owner_v2: Option<OwnerV2>,

            // Artist-specific fields
            artists: Option<Artists>,
            profile: Option<Profile>,
            visuals: Option<Visuals>,

            // Show-specific fields
            cover_art: Option<CoverArt>,
            publisher: Option<Publisher>,
            total_episodes: Option<usize>,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct Visuals {
            avatar_image: CoverArt,
        }

        #[derive(Deserialize)]
        pub struct Artists {
            items: Vec<ArtistsItem>,
        }

        #[derive(Deserialize)]
        pub struct ArtistsItem {
            profile: Profile,
            uri: String,
        }

        #[derive(Deserialize)]
        pub struct Profile {
            name: String,
        }

        #[derive(Deserialize)]
        pub struct Attribute {
            key: String,
            value: String,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct CoverArt {
            sources: Vec<Source>,
        }

        #[derive(Deserialize)]
        pub struct Source {
            url: String,
        }

        #[derive(Deserialize)]
        #[allow(dead_code)]
        pub enum MediaType {
            #[serde(rename = "AUDIO")]
            Audio,
            #[serde(rename = "MIXED")]
            Mixed,
        }

        #[derive(Deserialize)]
        pub struct Publisher {
            name: String,
        }

        #[derive(Deserialize)]
        pub enum DataTypename {
            Podcast,
            Playlist,
            Artist,
            Album,
            NotFound,
        }

        #[derive(Deserialize)]
        pub struct Images {
            items: Vec<ImagesItem>,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct ImagesItem {
            sources: Vec<Source>,
        }

        #[derive(Deserialize)]
        pub struct OwnerV2 {
            data: OwnerV2Data,
        }

        #[derive(Deserialize)]
        pub struct OwnerV2Data {
            #[serde(default)]
            name: String,
        }

        // Extract the playlists
        let result: Welcome = match self.load(request) {
            Ok(res) => res,
            Err(e) => {
                info!("Error loading home section: {e}");
                return Err(e);
            }
        };

        let mut title: Arc<str> = Arc::from("");
        let mut playlist: Vector<Playlist> = Vector::new();
        let mut album: Vector<Arc<Album>> = Vector::new();
        let mut artist: Vector<Artist> = Vector::new();
        let mut show: Vector<Arc<Show>> = Vector::new();

        result
            .data
            .home_sections
            .sections
            .iter()
            .for_each(|section| {
                title = section.data.title.text.clone().into();

                section.section_items.items.iter().for_each(|item| {
                    let Some(uri) = &item.content.data.uri else {
                        return;
                    };
                    let id = uri.split(':').next_back().unwrap_or("").to_string();

                    // Items without a name (or profile) cannot be shown: skip them.
                    let name = item.content.data.name.as_deref().unwrap_or_default();
                    if name.is_empty()
                        && matches!(
                            item.content.data.typename,
                            DataTypename::Playlist | DataTypename::Album | DataTypename::Podcast
                        )
                    {
                        return;
                    }

                    match item.content.data.typename {
                        DataTypename::Playlist => {
                            playlist.push_back(Playlist {
                                id: id.into(),
                                name: Arc::from(name),
                                images: Some(item.content.data.images.as_ref().map_or_else(
                                    Vector::new,
                                    |images| {
                                        images
                                            .items
                                            .iter()
                                            .filter_map(|img| img.sources.first())
                                            .filter(|source| !source.url.is_empty())
                                            .map(|source| data::utils::Image {
                                                url: Arc::from(source.url.as_str()),
                                                width: None,
                                                height: None,
                                            })
                                            .collect()
                                    },
                                )),
                                description: {
                                    let desc = sanitize_html_string(
                                        item.content
                                            .data
                                            .description
                                            .as_deref()
                                            .unwrap_or_default(),
                                    );

                                    // This is roughly 3 lines of description, truncated if too long
                                    if desc.chars().count() > 55 {
                                        Arc::from(desc.chars().take(52).collect::<String>() + "...")
                                    } else {
                                        desc
                                    }
                                },
                                track_count: item.content.data.attributes.as_ref().and_then(
                                    |attrs| {
                                        attrs
                                            .iter()
                                            .find(|attr| attr.key == "track_count")
                                            .and_then(|attr| attr.value.parse().ok())
                                    },
                                ),
                                owner: PublicUser {
                                    id: Arc::from(""),
                                    display_name: Arc::from(
                                        item.content
                                            .data
                                            .owner_v2
                                            .as_ref()
                                            .map(|owner| owner.data.name.as_str())
                                            .unwrap_or_default(),
                                    ),
                                },
                                collaborative: false,
                                public: None,
                            });
                        }
                        DataTypename::Artist => {
                            let Some(profile) = item.content.data.profile.as_ref() else {
                                return;
                            };
                            artist.push_back(Artist {
                                id: id.into(),
                                name: Arc::from(profile.name.as_str()),
                                images: item.content.data.visuals.as_ref().map_or_else(
                                    Vector::new,
                                    |images| {
                                        images
                                            .avatar_image
                                            .sources
                                            .iter()
                                            .filter(|img| !img.url.is_empty())
                                            .map(|img| data::utils::Image {
                                                url: Arc::from(img.url.as_str()),
                                                width: None,
                                                height: None,
                                            })
                                            .collect()
                                    },
                                ),
                            });
                        }
                        DataTypename::Album => album.push_back(Arc::new(Album {
                            id: id.into(),
                            name: Arc::from(name),
                            album_type: AlbumType::Album,
                            images: item.content.data.cover_art.as_ref().map_or_else(
                                Vector::new,
                                |images| {
                                    images
                                        .sources
                                        .iter()
                                        .filter(|src| !src.url.is_empty())
                                        .map(|src| data::utils::Image {
                                            url: Arc::from(src.url.clone()),
                                            width: None,
                                            height: None,
                                        })
                                        .collect()
                                },
                            ),
                            artists: item.content.data.artists.as_ref().map_or_else(
                                Vector::new,
                                |artists| {
                                    artists
                                        .items
                                        .iter()
                                        .map(|artist| ArtistLink {
                                            id: Arc::from(
                                                artist
                                                    .uri
                                                    .split(':')
                                                    .next_back()
                                                    .unwrap_or("")
                                                    .to_string(),
                                            ),
                                            name: Arc::from(artist.profile.name.clone()),
                                        })
                                        .collect()
                                },
                            ),
                            copyrights: Vector::new(),
                            label: "".into(),
                            tracks: Vector::new(),
                            release_date: None,
                            release_date_precision: None,
                        })),
                        DataTypename::Podcast => show.push_back(Arc::new(Show {
                            id: id.into(),
                            name: Arc::from(name),
                            images: item.content.data.cover_art.as_ref().map_or_else(
                                Vector::new,
                                |images| {
                                    images
                                        .sources
                                        .iter()
                                        .filter(|src| !src.url.is_empty())
                                        .map(|src| data::utils::Image {
                                            url: Arc::from(src.url.clone()),
                                            width: None,
                                            height: None,
                                        })
                                        .collect()
                                },
                            ),
                            publisher: Arc::from(
                                item.content
                                    .data
                                    .publisher
                                    .as_ref()
                                    .map(|p| p.name.as_str())
                                    .unwrap_or(""),
                            ),
                            description: Arc::from(
                                item.content.data.description.as_deref().unwrap_or(""),
                            ),
                            total_episodes: item.content.data.total_episodes,
                        })),
                        // For section items we don't cover yet
                        DataTypename::NotFound => {}
                    }
                });
            });

        Ok(MixedView {
            title,
            playlists: playlist,
            artists: artist,
            albums: album,
            shows: show,
        })
    }
}

static GLOBAL_WEBAPI: OnceLock<Arc<WebApi>> = OnceLock::new();

/// Global instance.
impl WebApi {
    pub fn install_as_global(self) {
        GLOBAL_WEBAPI
            .set(Arc::new(self))
            .map_err(|_| "Cannot install more than once")
            .unwrap()
    }

    pub fn global() -> Arc<Self> {
        GLOBAL_WEBAPI.get().unwrap().clone()
    }
}

/// User endpoints.
impl WebApi {
    // https://developer.spotify.com/documentation/web-api/reference/get-users-profile
    pub fn get_user_profile(&self) -> Result<UserProfile, Error> {
        let result = self.load(&RequestBuilder::new("v1/me".to_string(), Method::Get, None))?;
        Ok(result)
    }

    /// Web API access token, refreshed if needed, for the web player's
    /// Web Playback SDK (it uses the same token and `streaming` scope).
    pub fn streaming_access_token(&self) -> Result<String, Error> {
        self.access_token()
    }

    // https://developer.spotify.com/documentation/web-api/reference/start-a-users-playback
    /// Start playing `uris` on the Connect device `device_id`.
    pub fn play_on_device(
        &self,
        device_id: &str,
        uris: &[String],
        position_ms: u64,
    ) -> Result<(), Error> {
        let request = &RequestBuilder::new("v1/me/player/play", Method::Put, None)
            .query("device_id", device_id)
            .set_body(Some(json!({ "uris": uris, "position_ms": position_ms })));
        self.send_empty_json(request)
    }

    /// Check a freshly issued Web API token with a test call to `v1/me`,
    /// before it is saved. Returns the profile, or a message that explains
    /// the most common Development Mode setup mistakes.
    pub fn verify_access_token(&self, access_token: &str) -> Result<UserProfile, Error> {
        let mut response = self
            .agent
            .get("https://api.spotify.com/v1/me")
            .header("Authorization", &format!("Bearer {access_token}"))
            .call()
            .map_err(|err| Error::WebApiError(format!("Could not reach Spotify: {err}")))?;
        let status = response.status().as_u16();
        if (200..300).contains(&status) {
            return response
                .body_mut()
                .read_json()
                .map_err(|err| Error::WebApiError(err.to_string()));
        }
        let body = response.body_mut().read_to_string().unwrap_or_default();
        log::warn!("Web API token check failed with {status}: {body}");
        let message = match status {
            401 => "Spotify rejected the new token (401). Try logging in again.".to_string(),
            403 => "Spotify refused access (403). In Development Mode the app owner needs \
                    Spotify Premium, and every account that uses the app must be added under \
                    User Management in the Developer Dashboard."
                .to_string(),
            429 => "Spotify is rate limiting this Client ID (429). Wait a minute and try again."
                .to_string(),
            _ => format!("Spotify returned HTTP {status} when checking the Client ID."),
        };
        Err(Error::WebApiError(message))
    }

    // https://developer.spotify.com/documentation/web-api/reference/get-users-top-artists-and-tracks
    pub fn get_user_top_tracks(&self) -> Result<Vector<Arc<Track>>, Error> {
        let request = &RequestBuilder::new("v1/me/top/tracks".to_string(), Method::Get, None)
            .query("market", "from_token");
        let result: Vector<Arc<Track>> = self.load_some_pages(request, 30)?;

        Ok(result)
    }

    pub fn get_user_top_artist(&self) -> Result<Vector<Artist>, Error> {
        #[derive(Clone, Deserialize)]
        #[allow(dead_code)]
        struct Artists {
            artists: Artist,
        }
        let request = &RequestBuilder::new("v1/me/top/artists", Method::Get, None);

        Ok(self
            .load_some_pages(request, 10)?
            .into_iter()
            .map(|item: Artist| item)
            .collect())
    }
}

/// Persisted-query hashes for the pathfinder discography operations, extracted
/// from the web player bundle.  Albums, singles and compilations all share one
/// document (selected by `operationName`); appears-on is a separate one.
const DISCOGRAPHY_HASH: &str = "5e07d323febb57b4a56a42abbf781490e58764aa45feb6e3dc0591564fc56599";
const APPEARS_ON_HASH: &str = "9a4bb7a20d6720fe52d7b47bc001cfa91940ddf5e7113761460b4a288d18a4c1";

// Shape of the `queryArtistDiscography*` / `queryArtistAppearsOn` responses.
// Each operation populates a different field, so all are optional and the
// caller selects the one it wants.
#[derive(Deserialize)]
struct DiscographyResponse {
    data: DiscographyData,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiscographyData {
    artist_union: DiscographyUnion,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiscographyUnion {
    #[serde(default)]
    discography: Discography,
    #[serde(default)]
    related_content: RelatedContent,
}

#[derive(Default, Deserialize)]
struct Discography {
    #[serde(default)]
    albums: Option<DiscographySection>,
    #[serde(default)]
    singles: Option<DiscographySection>,
    #[serde(default)]
    compilations: Option<DiscographySection>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RelatedContent {
    #[serde(default)]
    appears_on: Option<DiscographySection>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiscographySection {
    #[serde(default)]
    total_count: i64,
    #[serde(default)]
    items: Vec<ReleaseHolder>,
}

#[derive(Deserialize)]
struct ReleaseHolder {
    releases: Releases,
}

#[derive(Deserialize)]
struct Releases {
    #[serde(default)]
    items: Vec<Release>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Release {
    id: Arc<str>,
    name: Arc<str>,
    #[serde(default)]
    cover_art: CoverArt,
    #[serde(default)]
    date: Option<ReleaseDate>,
    #[serde(rename = "type", default)]
    release_type: Option<String>,
    #[serde(default)]
    artists: ReleaseArtists,
}

#[derive(Default, Deserialize)]
struct CoverArt {
    #[serde(default)]
    sources: Vector<Image>,
}

#[derive(Deserialize)]
struct ReleaseDate {
    #[serde(default)]
    year: Option<i32>,
    #[serde(default)]
    month: Option<u8>,
    #[serde(default)]
    day: Option<u8>,
    #[serde(default)]
    precision: Option<String>,
}

#[derive(Default, Deserialize)]
struct ReleaseArtists {
    #[serde(default)]
    items: Vec<ReleaseArtist>,
}

impl ReleaseArtists {
    fn to_links(&self) -> Vector<ArtistLink> {
        self.items
            .iter()
            .map(|artist| ArtistLink {
                id: uri_id(&artist.uri),
                name: artist.profile.name.clone(),
            })
            .collect()
    }
}

/// The bare ID at the end of a `spotify:kind:id` URI.
fn uri_id(uri: &str) -> Arc<str> {
    uri.rsplit(':').next().unwrap_or_default().into()
}

#[derive(Deserialize)]
struct ReleaseArtist {
    uri: String,
    profile: ReleaseArtistProfile,
}

#[derive(Deserialize)]
struct ReleaseArtistProfile {
    name: Arc<str>,
}

impl Release {
    fn to_album(&self, default_type: AlbumType) -> Album {
        let album_type = match self.release_type.as_deref() {
            Some("ALBUM") => AlbumType::Album,
            Some("SINGLE") => AlbumType::Single,
            Some("COMPILATION") => AlbumType::Compilation,
            _ => default_type,
        };
        let (release_date, release_date_precision) = self
            .date
            .as_ref()
            .map(ReleaseDate::to_date)
            .unwrap_or((None, None));

        Album {
            id: self.id.clone(),
            name: self.name.clone(),
            album_type,
            images: self.cover_art.sources.clone(),
            artists: self.artists.to_links(),
            copyrights: Vector::new(),
            label: "".into(),
            tracks: Vector::new(),
            release_date,
            release_date_precision,
        }
    }
}

impl ReleaseDate {
    fn to_date(&self) -> (Option<Date>, Option<DatePrecision>) {
        let precision = match self.precision.as_deref() {
            Some("DAY") => Some(DatePrecision::Day),
            Some("MONTH") => Some(DatePrecision::Month),
            Some("YEAR") => Some(DatePrecision::Year),
            _ => None,
        };
        // Only the year is required; month/day default to 1 so we can still form
        // a valid `Date` even when precision is coarser than a full day.
        let date = self.year.and_then(|year| {
            let month = self
                .month
                .and_then(|month| Month::try_from(month).ok())
                .unwrap_or(Month::January);
            let day = self.day.filter(|day| *day >= 1).unwrap_or(1);
            Date::from_calendar_date(year, month, day).ok()
        });
        (date, precision)
    }
}

/// Artist endpoints.
impl WebApi {
    // https://developer.spotify.com/documentation/web-api/reference/get-artist/
    pub fn get_artist(&self, id: &str) -> Result<Artist, Error> {
        let request = &RequestBuilder::new(format!("v1/artists/{id}"), Method::Get, None);
        let result: Cached<Arc<Artist>> = self.load_cached(request, "artist", id)?;
        Ok(Arc::unwrap_or_clone(result.data))
    }

    // Albums, singles, compilations and appears-on each come from a separate
    // pathfinder discography operation on `api-partner.spotify.com`, paginated
    // independently.
    pub fn get_artist_albums(&self, id: &str) -> Result<ArtistAlbums, Error> {
        Ok(ArtistAlbums {
            albums: self.artist_releases(
                id,
                "queryArtistDiscographyAlbums",
                DISCOGRAPHY_HASH,
                true,
                AlbumType::Album,
                |union| union.discography.albums.as_ref(),
            )?,
            singles: self.artist_releases(
                id,
                "queryArtistDiscographySingles",
                DISCOGRAPHY_HASH,
                true,
                AlbumType::Single,
                |union| union.discography.singles.as_ref(),
            )?,
            compilations: self.artist_releases(
                id,
                "queryArtistDiscographyCompilations",
                DISCOGRAPHY_HASH,
                true,
                AlbumType::Compilation,
                |union| union.discography.compilations.as_ref(),
            )?,
            appears_on: self.artist_releases(
                id,
                "queryArtistAppearsOn",
                APPEARS_ON_HASH,
                false,
                AlbumType::Album,
                |union| union.related_content.appears_on.as_ref(),
            )?,
        })
    }

    /// Fetch one discography section, paging until `totalCount` is exhausted.
    /// `select` picks the section out of the response, `default_type` fills in
    /// releases that omit their `type`, and `order` sends `DATE_DESC` (which the
    /// appears-on operation rejects).
    fn artist_releases(
        &self,
        id: &str,
        operation: &str,
        hash: &str,
        order: bool,
        default_type: AlbumType,
        select: impl Fn(&DiscographyUnion) -> Option<&DiscographySection>,
    ) -> Result<Vector<Arc<Album>>, Error> {
        const PAGE: usize = 50;

        let mut releases = Vector::new();
        let mut offset = 0;
        loop {
            let mut variables = json!({
                "uri": format!("spotify:artist:{id}"),
                "offset": offset,
                "limit": PAGE,
            });
            if order {
                variables["order"] = json!("DATE_DESC");
            }
            let json = json!({
                "operationName": operation,
                "variables": variables,
                "extensions": {
                    "persistedQuery": { "version": 1, "sha256Hash": hash }
                },
            });
            let request =
                &RequestBuilder::new("pathfinder/v2/query".to_string(), Method::Post, Some(json))
                    .set_base_uri("api-partner.spotify.com")
                    .header("User-Agent", Self::user_agent())
                    .partner_auth();

            let response: DiscographyResponse = self.load(request)?;
            let union = response.data.artist_union;
            let Some(section) = select(&union) else {
                break;
            };

            for holder in &section.items {
                if let Some(release) = holder.releases.items.first() {
                    releases.push_back(Arc::new(release.to_album(default_type.clone())));
                }
            }

            offset += PAGE;
            if section.items.is_empty() || offset >= section.total_count.max(0) as usize {
                break;
            }
        }
        Ok(releases)
    }

    // Artist bio, stats, image, external links and related artists, from the
    // pathfinder GraphQL `queryArtistOverview` operation.  One response feeds
    // the whole artist page, so it is fetched, cached and parsed as one.
    pub fn get_artist_overview(&self, id: &str) -> Result<Cached<ArtistOverview>, Error> {
        #[derive(Clone, Deserialize)]
        struct Welcome {
            data: WelcomeData,
        }
        #[derive(Clone, Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct WelcomeData {
            artist_union: ArtistUnion,
        }
        // Sparse artists (no monthly listeners yet) omit `profile`, `stats`,
        // `visuals` and `relatedContent` entirely, so every branch must
        // tolerate their absence.
        #[derive(Clone, Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ArtistUnion {
            profile: Option<Profile>,
            stats: Option<Stats>,
            visuals: Option<Visuals>,
            related_content: Option<RelatedContent>,
        }
        #[derive(Clone, Default, Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Profile {
            biography: Option<Biography>,
            #[serde(default)]
            external_links: ExternalLinks,
        }
        #[derive(Clone, Deserialize)]
        struct Biography {
            text: Option<String>,
        }
        #[derive(Clone, Default, Deserialize)]
        struct ExternalLinks {
            #[serde(default)]
            items: Vector<ExternalLinksItem>,
        }
        #[derive(Clone, Deserialize)]
        struct ExternalLinksItem {
            url: String,
        }
        // Individual counters can also be null even when `stats` is present.
        #[derive(Clone, Default, Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Stats {
            followers: Option<i64>,
            monthly_listeners: Option<i64>,
            world_rank: Option<i64>,
        }
        #[derive(Clone, Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Visuals {
            avatar_image: Option<AvatarImage>,
        }
        #[derive(Clone, Deserialize)]
        struct AvatarImage {
            #[serde(default)]
            sources: Vector<Image>,
        }
        #[derive(Clone, Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct RelatedContent {
            #[serde(default)]
            related_artists: RelatedArtists,
        }
        #[derive(Clone, Default, Deserialize)]
        struct RelatedArtists {
            #[serde(default)]
            items: Vector<RelatedArtist>,
        }
        // Related artists carry the same `visuals` shape as the artist itself.
        #[derive(Clone, Deserialize)]
        struct RelatedArtist {
            id: Arc<str>,
            profile: RelatedProfile,
            visuals: Option<Visuals>,
        }
        #[derive(Clone, Deserialize)]
        struct RelatedProfile {
            name: Arc<str>,
        }

        let json = json!({
            "extensions": {
                "persistedQuery": {
                    "version": 1,
                    "sha256Hash": "1ac33ddab5d39a3a9c27802774e6d78b9405cc188c6f75aed007df2a32737c72"
                }
            },
            "operationName": "queryArtistOverview",
            "variables": {
                "locale": "",
                "uri": format!("spotify:artist:{id}"),
            },
        });
        let request =
            &RequestBuilder::new("pathfinder/v2/query".to_string(), Method::Post, Some(json))
                .set_base_uri("api-partner.spotify.com")
                .header("User-Agent", Self::user_agent())
                // `api-partner` rejects the Web API OAuth token with a 403; it
                // needs the first-party Login5 bearer + client-token.
                .partner_auth();
        // The cache has no versioning, so the bucket name is effectively the
        // schema version: changing the shape parsed here needs a new one.
        let result: Cached<Arc<Welcome>> = self.load_cached(request, "artist-overview", id)?;
        Ok(result.map(|welcome| {
            let union = Arc::unwrap_or_clone(welcome).data.artist_union;

            let main_image = union
                .visuals
                .and_then(|visuals| visuals.avatar_image)
                .and_then(|image| image.sources.into_iter().next())
                .map(|source| source.url)
                .unwrap_or_else(|| Arc::from(""));

            let profile = union.profile.unwrap_or_default();
            let stats = union.stats.unwrap_or_default();

            let bio = profile
                .biography
                .and_then(|biography| biography.text)
                .map(|text| {
                    let sanitized = sanitize_str(&DEFAULT, &text).unwrap_or_default();
                    sanitized.replace("&amp;", "&")
                })
                .unwrap_or_default();

            let artist_links = profile
                .external_links
                .items
                .into_iter()
                .map(|link| link.url)
                .collect();

            let related = union
                .related_content
                .map(|content| content.related_artists.items)
                .unwrap_or_default()
                .into_iter()
                .map(|artist| Artist {
                    id: artist.id,
                    name: artist.profile.name,
                    images: artist
                        .visuals
                        .and_then(|visuals| visuals.avatar_image)
                        .map(|image| image.sources)
                        .unwrap_or_default(),
                })
                .collect();

            ArtistOverview {
                info: ArtistInfo {
                    main_image,
                    stats: ArtistStats {
                        followers: stats.followers.unwrap_or(0),
                        monthly_listeners: stats.monthly_listeners.unwrap_or(0),
                        world_rank: stats.world_rank.unwrap_or(0),
                    },
                    bio,
                    artist_links,
                },
                related,
            }
        }))
    }
}

/// Album endpoints.
impl WebApi {
    // https://developer.spotify.com/documentation/web-api/reference/get-an-album/
    pub fn get_album(&self, id: &str) -> Result<Cached<Arc<Album>>, Error> {
        let request = &RequestBuilder::new(format!("v1/albums/{id}"), Method::Get, None)
            .query("market", "from_token");
        let result = self.load_cached(request, "album", id)?;
        Ok(result)
    }
}

/// Show endpoints. (Podcasts)
impl WebApi {
    // https://developer.spotify.com/documentation/web-api/reference/get-a-show/Add commentMore actions
    pub fn get_show(&self, id: &str) -> Result<Cached<Arc<Show>>, Error> {
        let request = &RequestBuilder::new(format!("v1/shows/{id}"), Method::Get, None)
            .query("market", "from_token");

        let result = self.load_cached(request, "show", id)?;

        Ok(result)
    }

    // https://developer.spotify.com/documentation/web-api/reference/get-a-shows-episodes
    pub fn get_show_episodes(&self, link: &ShowLink) -> Result<Vector<Arc<Episode>>, Error> {
        let request =
            &RequestBuilder::new(format!("v1/shows/{}/episodes", link.id), Method::Get, None)
                .query("market", "from_token");
        let mut episodes: Vector<Arc<Episode>> = self.load_all_pages(request)?;
        for episode in episodes.iter_mut() {
            Arc::make_mut(episode).show = link.clone();
        }
        Ok(episodes)
    }
}

/// The answer of Spotify's `inspiredby-mix` endpoint (see
/// [`WebApi::get_track_radio`]).
#[derive(Deserialize)]
struct RadioMix {
    #[serde(default, rename = "mediaItems")]
    media_items: Vec<RadioMixItem>,
}

#[derive(Deserialize)]
struct RadioMixItem {
    uri: String,
}

impl RadioMix {
    /// The first item that is a playlist.
    fn playlist_uri(self) -> Option<String> {
        self.media_items
            .into_iter()
            .map(|item| item.uri)
            .find(|uri| uri.starts_with("spotify:playlist:"))
    }
}

/// Track endpoints.
impl WebApi {
    // https://developer.spotify.com/documentation/web-api/reference/get-track
    pub fn get_track(&self, id: &str) -> Result<Arc<Track>, Error> {
        let request = &RequestBuilder::new(format!("v1/tracks/{id}"), Method::Get, None)
            .query("market", "from_token");
        self.load(request)
    }

    pub fn get_track_credits(&self, track_id: &str) -> Result<TrackCredits, Error> {
        let request = &RequestBuilder::new(
            format!("track-credits-view/v0/experimental/{track_id}/credits"),
            Method::Get,
            None,
        )
        .set_base_uri("spclient.wg.spotify.com")
        .partner_auth();
        let result: TrackCredits = self.load(request)?;
        Ok(result)
    }

    /// The playlist Spotify builds as the radio ("Inspired by") of a track, as
    /// a `spotify:playlist:` URI.  `None` when Spotify answers without one.
    /// This is what the official clients play from once a queue runs out.
    pub fn get_track_radio(&self, track_uri: &str) -> Result<Option<String>, Error> {
        let request = &RequestBuilder::new(
            format!("inspiredby-mix/v2/seed_to_playlist/{track_uri}"),
            Method::Get,
            None,
        )
        .set_base_uri("spclient.wg.spotify.com")
        .partner_auth()
        .query("response-format", "json");
        let mix: RadioMix = self.load(request)?;
        Ok(mix.playlist_uri())
    }

    pub fn get_lyrics(&self, track_id: String) -> Result<Vector<TrackLines>, Error> {
        #[derive(Default, Debug, Clone, PartialEq, Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct Root {
            pub lyrics: Lyrics,
        }

        #[derive(Default, Debug, Clone, PartialEq, Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct Lyrics {
            pub lines: Vector<TrackLines>,
            pub provider: String,
            pub provider_lyrics_id: String,
        }

        let request = &RequestBuilder::new(
            format!("color-lyrics/v2/track/{track_id}"),
            Method::Get,
            None,
        )
        .set_base_uri("spclient.wg.spotify.com")
        .partner_auth()
        .query("format", "json")
        .query("vocalRemoval", "false")
        .query("market", "from_token")
        .header("app-platform", "WebPlayer");

        let lyrics: Cached<Arc<Root>> = self.load_cached(request, "lyrics", &track_id)?;
        Ok(Arc::unwrap_or_clone(lyrics.data).lyrics.lines)
    }
}

/// A playlist's loaded tracks and, only when loading was cut short at the page
/// limit, how many items the source says it has in all.  `None` means nothing
/// was cut (items that aren't tracks, like episodes and unreadable local
/// files, are skipped without counting as a cut).
pub type PlaylistTrackPage = (Vector<Arc<Track>>, Option<usize>);

/// One row of a playlist or of Liked Songs: the track plus what the list
/// itself knows about it.
#[derive(Clone, Debug)]
pub struct PlaylistEntry {
    pub track: Arc<Track>,
    /// When it was added, as seconds since the Unix epoch.  `None` when the
    /// source did not say (or it could not be read).
    pub added_at: Option<i64>,
    /// Who added it, as a user id.  The Web API gives no display name.
    pub added_by: Option<Arc<str>>,
}

/// A playlist's or Liked Songs' entries and, only when loading was cut short,
/// the source's total.  Same meaning as [`PlaylistTrackPage`].
pub type PlaylistEntryPage = (Vector<PlaylistEntry>, Option<usize>);

/// `total` when paging got only as far as `reached` items (so the rest was
/// cut off), and `None` when it covered everything or the total is unknown.
fn cut_total(total: Option<usize>, reached: usize) -> Option<usize> {
    total.filter(|&total| reached < total)
}

/// Save (`Put`) or remove (`Delete`) an item through `v1/me/library`, which
/// takes the URIs as a query parameter; a JSON body is refused with a 400.
// https://developer.spotify.com/documentation/web-api/reference/save-library-items
fn library_request(method: Method, uri: &str) -> RequestBuilder {
    RequestBuilder::new("v1/me/library", method, None).query("uris", uri)
}

/// Library endpoints.
impl WebApi {
    // https://developer.spotify.com/documentation/web-api/reference/get-users-saved-albums/
    pub fn get_saved_albums(&self) -> Result<Vector<Arc<Album>>, Error> {
        #[derive(Clone, Deserialize)]
        struct SavedAlbum {
            album: Arc<Album>,
        }

        let request =
            &RequestBuilder::new("v1/me/albums", Method::Get, None).query("market", "from_token");

        Ok(self
            .load_all_pages(request)?
            .into_iter()
            .map(|item: SavedAlbum| item.album)
            .collect())
    }

    // https://developer.spotify.com/documentation/web-api/reference/save-to-library/
    pub fn save_album(&self, id: &str) -> Result<(), Error> {
        self.send_empty_json(&library_request(
            Method::Put,
            &format!("spotify:album:{id}"),
        ))
    }

    // https://developer.spotify.com/documentation/web-api/reference/remove-from-library/
    pub fn unsave_album(&self, id: &str) -> Result<(), Error> {
        self.send_empty_json(&library_request(
            Method::Delete,
            &format!("spotify:album:{id}"),
        ))
    }

    // https://developer.spotify.com/documentation/web-api/reference/get-users-saved-tracks/
    pub fn get_saved_tracks(&self) -> Result<Vector<Arc<Track>>, Error> {
        Ok(self
            .get_saved_items()?
            .0
            .into_iter()
            .map(|entry| entry.track)
            .collect())
    }

    // https://developer.spotify.com/documentation/web-api/reference/get-users-saved-shows
    pub fn get_saved_shows(&self) -> Result<Vector<Arc<Show>>, Error> {
        #[derive(Clone, Deserialize)]
        struct SavedShow {
            show: Arc<Show>,
        }

        let request =
            &RequestBuilder::new("v1/me/shows", Method::Get, None).query("market", "from_token");

        Ok(self
            .load_all_pages(request)?
            .into_iter()
            .map(|item: SavedShow| item.show)
            .collect())
    }

    // https://developer.spotify.com/documentation/web-api/reference/save-to-library/
    pub fn save_track(&self, id: &str) -> Result<(), Error> {
        // `PUT v1/me/tracks` answers 200 but saves nothing for Development
        // Mode apps, so tracks go through the newer library endpoint.
        self.send_empty_json(&library_request(
            Method::Put,
            &format!("spotify:track:{id}"),
        ))
    }

    // https://developer.spotify.com/documentation/web-api/reference/remove-from-library/
    pub fn unsave_track(&self, id: &str) -> Result<(), Error> {
        self.send_empty_json(&library_request(
            Method::Delete,
            &format!("spotify:track:{id}"),
        ))
    }

    // https://developer.spotify.com/documentation/web-api/reference/save-to-library/
    pub fn save_show(&self, id: &str) -> Result<(), Error> {
        self.send_empty_json(&library_request(Method::Put, &format!("spotify:show:{id}")))
    }

    // https://developer.spotify.com/documentation/web-api/reference/remove-from-library/
    pub fn unsave_show(&self, id: &str) -> Result<(), Error> {
        self.send_empty_json(&library_request(
            Method::Delete,
            &format!("spotify:show:{id}"),
        ))
    }

    // https://developer.spotify.com/documentation/web-api/reference/get-followed
    /// The artists the user follows. Cursor paged, read-only; stops at
    /// `paginated_limit` artists. Needs the `user-follow-read` scope, so it
    /// can fail with 403 for a token that lacks it.
    pub fn get_followed_artists(&self) -> Result<Vector<Artist>, Error> {
        collect_followed_artists(self.paginated_limit, |after| {
            let mut request = RequestBuilder::new("v1/me/following", Method::Get, None)
                .query("type", "artist")
                .query("limit", 50);
            if let Some(after) = after {
                request = request.query("after", after);
            }
            let page: FollowedArtists = self.load(&request)?;
            Ok(page.artists)
        })
    }

    // https://developer.spotify.com/documentation/web-api/reference/get-categories
    /// Browse categories for the search page's "Browse all" grid. Development
    /// Mode apps may get 403/404 here; the caller falls back to its own list.
    pub fn get_categories(&self) -> Result<Vector<BrowseCategory>, Error> {
        // No `locale`: Spotify then names the categories in the account's own
        // language. 40 covers the whole grid (one page, no paging needed).
        let request =
            RequestBuilder::new("v1/browse/categories", Method::Get, None).query("limit", 40);
        let response: CategoriesResponse = self.load(&request)?;
        Ok(response.categories.items)
    }
}

/// The most followed-artist pages read, whatever Spotify answers: a guard
/// against a cursor that never ends (50 artists a page).
const MAX_FOLLOWED_PAGES: usize = 100;

/// Reads followed artists page by page through `fetch(after)` until `limit`
/// artists are collected, the cursor ends, a page comes back empty, a cursor
/// repeats, or [`MAX_FOLLOWED_PAGES`] pages were read.
fn collect_followed_artists(
    limit: usize,
    mut fetch: impl FnMut(Option<&str>) -> Result<FollowedArtistsPage, Error>,
) -> Result<Vector<Artist>, Error> {
    let mut artists = Vector::new();
    let mut after: Option<String> = None;
    let mut seen = std::collections::HashSet::new();
    for _ in 0..MAX_FOLLOWED_PAGES {
        let page = fetch(after.as_deref())?;
        let empty = page.items.is_empty();
        artists.append(page.items);
        let next = page.cursors.and_then(|cursors| cursors.after);
        match next {
            Some(next) if !empty && artists.len() < limit && seen.insert(next.clone()) => {
                after = Some(next);
            }
            _ => break,
        }
    }
    Ok(artists)
}

/// A "Browse all" category: a name that can be searched for, and its tile art.
#[derive(Clone, Debug, Deserialize)]
pub struct BrowseCategory {
    pub id: Arc<str>,
    pub name: Arc<str>,
    #[serde(default)]
    pub icons: Vec<data::Image>,
}

#[derive(Deserialize)]
struct CategoriesResponse {
    categories: Page<BrowseCategory>,
}

#[derive(Deserialize)]
struct FollowedArtists {
    artists: FollowedArtistsPage,
}

#[derive(Deserialize)]
struct FollowedArtistsPage {
    // Unavailable items come back as `null`.
    #[serde(deserialize_with = "skip_nulls")]
    items: Vector<Artist>,
    cursors: Option<FollowCursors>,
}

#[derive(Deserialize)]
struct FollowCursors {
    after: Option<String>,
}

fn skip_nulls<'de, D, T>(deserializer: D) -> Result<Vector<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Clone,
{
    let items: Vec<Option<T>> = Vec::deserialize(deserializer)?;
    Ok(items.into_iter().flatten().collect())
}

/// View endpoints.
impl WebApi {
    /// Country (from the session) and IANA time zone for the home sections.
    fn get_user_info(&self) -> (String, String) {
        let country = self
            .session
            .lock()
            .as_ref()
            .and_then(|session| session.connected().ok()?.get_country_code())
            .unwrap_or_else(|| "US".to_string());
        let time_zone = iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".to_string());
        (country, time_zone)
    }

    pub fn get_section(&self, section_uri: &str) -> Result<MixedView, Error> {
        let (country, time_zone) = self.get_user_info();
        let access_token = self.access_token()?;

        let json = json!({
            "extensions": {
                "persistedQuery": {
                    "version": 1,
                    "sha256Hash": "eb3fba2d388cf4fc4d696b1757a58584e9538a3b515ea742e9cc9465807340be"
                }
            },
            "operationName": "homeSection",
            "variables":  {
                "sectionItemsLimit": 20,
                "sectionItemsOffset": 0,
                "sp_t": access_token,
                "timeZone": time_zone,
                "country": country,
                "uri": section_uri
            },
        });

        let request =
            &RequestBuilder::new("pathfinder/v2/query".to_string(), Method::Post, Some(json))
                .set_base_uri("api-partner.spotify.com")
                .header("User-Agent", Self::user_agent())
                .partner_auth();

        // Extract the playlists
        self.load_and_return_home_section(request)
    }

    pub fn get_made_for_you(&self) -> Result<MixedView, Error> {
        // 0JQ5DAUnp4wcj0bCb3wh3S -> Made for you
        self.get_section("spotify:section:0JQ5DAUnp4wcj0bCb3wh3S")
    }

    pub fn get_top_mixes(&self) -> Result<MixedView, Error> {
        // 0JQ5DAnM3wGh0gz1MXnu89 -> Top mixes
        self.get_section("spotify:section:0JQ5DAnM3wGh0gz1MXnu89")
    }

    pub fn recommended_stations(&self) -> Result<MixedView, Error> {
        // 0JQ5DAnM3wGh0gz1MXnu3R -> Recommended stations
        self.get_section("spotify:section:0JQ5DAnM3wGh0gz1MXnu3R")
    }

    pub fn uniquely_yours(&self) -> Result<MixedView, Error> {
        // 0JQ5DAUnp4wcj0bCb3wh3S -> Uniquely yours
        self.get_section("spotify:section:0JQ5DAUnp4wcj0bCb3wh3S")
    }

    pub fn best_of_artists(&self) -> Result<MixedView, Error> {
        // 0JQ5DAnM3wGh0gz1MXnu3n -> Best of artists
        self.get_section("spotify:section:0JQ5DAnM3wGh0gz1MXnu3n")
    }

    // Need to make a mix of it!
    pub fn jump_back_in(&self) -> Result<MixedView, Error> {
        // 0JQ5DAIiKWzVFULQfUm85X -> Jump back in
        self.get_section("spotify:section:0JQ5DAIiKWzVFULQfUm85X")
    }

    // Shows
    pub fn your_shows(&self) -> Result<MixedView, Error> {
        // 0JQ5DAnM3wGh0gz1MXnu3N -> Your shows
        self.get_section("spotify:section:0JQ5DAnM3wGh0gz1MXnu3N")
    }

    pub fn shows_that_you_might_like(&self) -> Result<MixedView, Error> {
        // 0JQ5DAnM3wGh0gz1MXnu3P -> Shows that you might like
        self.get_section("spotify:section:0JQ5DAnM3wGh0gz1MXnu3P")
    }
}

// `fetchPlaylist` response.  Spotify-generated playlists leave many fields
// unset, so everything the UI can do without is optional.
#[derive(Deserialize)]
struct FetchPlaylistResponse {
    data: FetchPlaylistData,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FetchPlaylistData {
    playlist_v2: PartnerPlaylist,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartnerPlaylist {
    uri: String,
    #[serde(default)]
    name: Arc<str>,
    description: Option<String>,
    #[serde(default)]
    images: PartnerImages,
    owner_v2: Option<PartnerOwner>,
    #[serde(default)]
    collaborative: bool,
    #[serde(default)]
    content: PartnerContent,
}

#[derive(Default, Deserialize)]
struct PartnerImages {
    #[serde(default)]
    items: Vec<CoverArt>,
}

#[derive(Deserialize)]
struct PartnerOwner {
    data: PartnerOwnerData,
}

#[derive(Deserialize)]
struct PartnerOwnerData {
    #[serde(default)]
    username: Arc<str>,
    #[serde(default)]
    name: Arc<str>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartnerContent {
    #[serde(default)]
    total_count: Option<usize>,
    #[serde(default)]
    items: Vec<PartnerContentItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartnerContentItem {
    item_v2: Option<PartnerItem>,
    // Kept loose: these are optional extras and must never fail a page.
    #[serde(default)]
    added_at: Option<serde_json::Value>,
    #[serde(default)]
    added_by: Option<serde_json::Value>,
}

impl PartnerContentItem {
    fn added_at(&self) -> Option<i64> {
        parse_iso8601(self.added_at.as_ref()?.get("isoString")?.as_str()?)
    }

    fn added_by(&self) -> Option<Arc<str>> {
        user_id_of(self.added_by.as_ref()?)
    }
}

/// Seconds since the Unix epoch for an ISO 8601 / RFC 3339 timestamp such as
/// `2026-12-05T10:11:12Z` (fractional seconds and offsets are ignored; Spotify
/// sends UTC).
fn parse_iso8601(text: &str) -> Option<i64> {
    let (date, time) = text.split_once('T')?;
    let mut date = date.split('-');
    let year: i64 = date.next()?.parse().ok()?;
    let month: i64 = date.next()?.parse().ok()?;
    let day: i64 = date.next()?.parse().ok()?;
    let mut time = time.split(['Z', '+', '.']).next()?.split(':');
    let hour: i64 = time.next()?.parse().ok()?;
    let minute: i64 = time.next()?.parse().ok()?;
    let second: i64 = time.next().unwrap_or("0").parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Days since 1970-01-01 (Howard Hinnant's `days_from_civil`).
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// A user id from the `added_by` of a Web API item (`{"id": ..}`) or of a
/// pathfinder item (`{"data": {"username": ..}}`); both also carry a URI.
fn user_id_of(user: &serde_json::Value) -> Option<Arc<str>> {
    let user = user.get("data").unwrap_or(user);
    let id = ["id", "username"]
        .iter()
        .find_map(|key| user.get(key)?.as_str())
        .or_else(|| user.get("uri")?.as_str()?.strip_prefix("spotify:user:"))?;
    (!id.is_empty()).then(|| Arc::from(id))
}

// Episodes and local files fall into `Unsupported` instead of failing the page.
#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum PartnerItem {
    #[serde(rename = "TrackResponseWrapper")]
    Track { data: Box<PartnerTrack> },
    #[serde(other)]
    Unsupported,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartnerTrack {
    uri: String,
    #[serde(default)]
    name: Arc<str>,
    track_duration: Option<PartnerDuration>,
    album_of_track: Option<PartnerAlbum>,
    #[serde(default)]
    artists: ReleaseArtists,
    #[serde(default)]
    disc_number: usize,
    #[serde(default)]
    track_number: usize,
    playability: Option<PartnerPlayability>,
    content_rating: Option<PartnerContentRating>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartnerDuration {
    total_milliseconds: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartnerAlbum {
    uri: String,
    #[serde(default)]
    name: Arc<str>,
    #[serde(default)]
    cover_art: CoverArt,
}

#[derive(Deserialize)]
struct PartnerPlayability {
    #[serde(default)]
    playable: bool,
}

#[derive(Deserialize)]
struct PartnerContentRating {
    #[serde(default)]
    label: String,
}

impl PartnerPlaylist {
    fn to_playlist(&self) -> Playlist {
        Playlist {
            id: uri_id(&self.uri),
            name: self.name.clone(),
            images: Some(
                self.images
                    .items
                    .iter()
                    .flat_map(|image| image.sources.iter().cloned())
                    .collect(),
            ),
            description: sanitize_html_string(self.description.as_deref().unwrap_or_default()),
            track_count: self.content.total_count,
            owner: self.owner_v2.as_ref().map_or_else(
                || PublicUser {
                    id: "".into(),
                    display_name: "".into(),
                },
                |owner| PublicUser {
                    id: owner.data.username.clone(),
                    display_name: owner.data.name.clone(),
                },
            ),
            collaborative: self.collaborative,
            public: None,
        }
    }
}

impl PartnerTrack {
    fn to_track(&self, track_pos: usize) -> Option<Track> {
        Some(Track {
            id: TrackId::try_from(uri_id(&self.uri).to_string()).ok()?,
            name: self.name.clone(),
            album: self.album_of_track.as_ref().map(|album| AlbumLink {
                id: uri_id(&album.uri),
                name: album.name.clone(),
                images: album.cover_art.sources.clone(),
            }),
            artists: self.artists.to_links(),
            duration: Duration::from_millis(
                self.track_duration
                    .as_ref()
                    .map_or(0, |d| d.total_milliseconds),
            ),
            disc_number: self.disc_number,
            track_number: self.track_number,
            explicit: self
                .content_rating
                .as_ref()
                .is_some_and(|rating| rating.label != "NONE"),
            is_local: false,
            local_path: None,
            is_playable: self.playability.as_ref().map(|p| p.playable),
            popularity: None,
            track_pos,
            lyrics: None,
        })
    }
}

/// Playlist endpoints.
impl WebApi {
    /// Read one page of a playlist through pathfinder.  Development-mode apps
    /// get a 404 for Spotify-generated playlists and a 403 for other users'
    /// playlists on the Web API, but pathfinder serves both.
    fn fetch_playlist(
        &self,
        id: &str,
        offset: usize,
        limit: usize,
    ) -> Result<PartnerPlaylist, Error> {
        let json = json!({
            "operationName": "fetchPlaylist",
            "variables": {
                "uri": format!("spotify:playlist:{id}"),
                "offset": offset,
                "limit": limit,
            },
            "extensions": {
                "persistedQuery": {
                    "version": 1,
                    "sha256Hash": "73a3b3470804983e4d55d83cd6cc99715019228fd999d51429cc69473a18789d"
                }
            },
        });
        let request =
            &RequestBuilder::new("pathfinder/v2/query".to_string(), Method::Post, Some(json))
                .set_base_uri("api-partner.spotify.com")
                .header("User-Agent", Self::user_agent())
                .partner_auth();
        let response: FetchPlaylistResponse = self.load(request)?;
        Ok(response.data.playlist_v2)
    }

    // https://developer.spotify.com/documentation/web-api/reference/get-a-list-of-current-users-playlists
    pub fn get_playlists(&self) -> Result<Vector<Playlist>, Error> {
        let request = &RequestBuilder::new("v1/me/playlists", Method::Get, None);
        let result: Vector<Playlist> = self.load_all_pages(request)?;
        Ok(result)
    }

    pub fn follow_playlist(&self, id: &str) -> Result<(), Error> {
        self.send_empty_json(&library_request(
            Method::Put,
            &format!("spotify:playlist:{id}"),
        ))?;
        Ok(())
    }

    pub fn unfollow_playlist(&self, id: &str) -> Result<(), Error> {
        self.send_empty_json(&library_request(
            Method::Delete,
            &format!("spotify:playlist:{id}"),
        ))?;
        Ok(())
    }

    // https://developer.spotify.com/documentation/web-api/reference/get-playlist
    pub fn get_playlist(&self, id: &str) -> Result<Playlist, Error> {
        let request =
            &RequestBuilder::new(format!("v1/playlists/{id}"), Method::Get, None).with_fallback();
        match self.load(request) {
            Err(Error::WebApiStatus(status @ (403 | 404))) => {
                log::info!("playlist {id}: Web API answered {status}, trying pathfinder");
                Ok(self.fetch_playlist(id, 0, 1)?.to_playlist())
            }
            result => result,
        }
    }

    // https://developer.spotify.com/documentation/web-api/reference/get-playlist-items
    /// A playlist's tracks.  The total is returned only when loading stopped
    /// at the page limit before the end.
    pub fn get_playlist_tracks(&self, id: &str) -> Result<PlaylistTrackPage, Error> {
        let (entries, total) = self.get_playlist_items(id)?;
        Ok((
            entries.into_iter().map(|entry| entry.track).collect(),
            total,
        ))
    }

    /// A playlist's tracks with when and by whom each was added (where the
    /// source says).  Falls back to pathfinder like `get_playlist_tracks`.
    pub fn get_playlist_items(&self, id: &str) -> Result<PlaylistEntryPage, Error> {
        #[derive(Clone, Deserialize)]
        struct PlaylistItem {
            #[serde(default)]
            item: Option<OptionalTrack>,
            #[serde(default)]
            track: Option<OptionalTrack>,
            #[serde(default)]
            added_at: Option<String>,
            #[serde(default)]
            added_by: Option<serde_json::Value>,
        }

        // Spotify API likes to return _really_ bogus data for local tracks. Much better
        // would be to ignore parsing this completely if `is_local` is true, but this
        // will do as well.
        #[derive(Clone, Deserialize)]
        #[serde(untagged)]
        enum OptionalTrack {
            Track(Arc<Track>),
            Json(serde_json::Value),
        }

        let request = &RequestBuilder::new(format!("v1/playlists/{id}/items"), Method::Get, None)
            .query("market", "from_token")
            .query("additional_types", "track")
            .with_fallback();

        let mut result: Vector<PlaylistItem> = Vector::new();
        let mut total = 0;
        let mut reached = 0;
        let paged = self.for_all_pages(request, |page: Page<PlaylistItem>| {
            total = page.total;
            reached = reached.max(page.offset + page.limit);
            result.append(page.items);
            Ok(())
        });
        match paged {
            Err(Error::WebApiStatus(status @ (403 | 404))) => {
                log::info!("playlist {id} tracks: Web API answered {status}, trying pathfinder");
                return self.fetch_playlist_entries(id);
            }
            other => other?,
        }

        let local_track_manager = self.local_track_manager.lock();

        let entries = result
            .into_iter()
            .enumerate()
            .filter_map(|(index, item)| {
                let track_source = item.item.or(item.track);
                let mut track = match track_source {
                    Some(OptionalTrack::Track(track)) => track,
                    Some(OptionalTrack::Json(json)) => {
                        local_track_manager.find_local_track(json)?
                    }
                    None => return None,
                };
                Arc::make_mut(&mut track).track_pos = index;
                Some(PlaylistEntry {
                    track,
                    added_at: item.added_at.as_deref().and_then(parse_iso8601),
                    added_by: item.added_by.as_ref().and_then(user_id_of),
                })
            })
            .collect();
        Ok((entries, cut_total(Some(total), reached)))
    }

    /// The playlist's entries through pathfinder.  The playlist's length as
    /// pathfinder reports it comes back only if paging stopped before it.
    fn fetch_playlist_entries(&self, id: &str) -> Result<PlaylistEntryPage, Error> {
        const PAGE: usize = 100;

        let mut entries = Vector::new();
        let mut total = None;
        let mut offset = 0;
        loop {
            let playlist = self.fetch_playlist(id, offset, PAGE)?;
            total = total.or(playlist.content.total_count);
            for item in &playlist.content.items {
                if let Some(PartnerItem::Track { data }) = &item.item_v2 {
                    entries.extend(data.to_track(entries.len()).map(|track| PlaylistEntry {
                        track: Arc::new(track),
                        added_at: item.added_at(),
                        added_by: item.added_by(),
                    }));
                }
            }
            offset += PAGE;
            // Without a total, page until an empty page comes back.
            let page_total = playlist.content.total_count.unwrap_or(usize::MAX);
            if playlist.content.items.is_empty() || offset >= page_total.min(self.paginated_limit) {
                break Ok((entries, cut_total(total, offset)));
            }
        }
    }

    // https://developer.spotify.com/documentation/web-api/reference/get-users-saved-tracks/
    /// The user's Liked Songs, most recently saved first, with the time each
    /// was saved.  The total comes back only if loading stopped at the page
    /// limit before the end.
    pub fn get_saved_items(&self) -> Result<PlaylistEntryPage, Error> {
        #[derive(Clone, Deserialize)]
        struct SavedTrack {
            track: Arc<Track>,
            #[serde(default)]
            added_at: Option<String>,
        }
        let request =
            &RequestBuilder::new("v1/me/tracks", Method::Get, None).query("market", "from_token");
        let mut entries = Vector::new();
        let mut total = 0;
        let mut reached = 0;
        self.for_all_pages(request, |page: Page<SavedTrack>| {
            total = page.total;
            reached = reached.max(page.offset + page.limit);
            entries.extend(page.items.into_iter().map(|item| PlaylistEntry {
                track: item.track,
                added_at: item.added_at.as_deref().and_then(parse_iso8601),
                added_by: None,
            }));
            Ok(())
        })?;
        Ok((entries, cut_total(Some(total), reached)))
    }

    // https://developer.spotify.com/documentation/web-api/reference/check-library-contains
    /// For each of `uris` (`spotify:track:...`), whether it is in the user's
    /// library.  Read-only.  The answers come back in the order asked.  (The
    /// older `v1/me/tracks/contains` is refused for Development Mode apps.)
    pub fn library_contains(&self, uris: &[String]) -> Result<Vec<bool>, Error> {
        // The endpoint takes at most 40 URIs per request.
        const CHUNK: usize = 40;

        let mut saved = Vec::with_capacity(uris.len());
        for chunk in uris.chunks(CHUNK) {
            let request = &RequestBuilder::new("v1/me/library/contains", Method::Get, None)
                .query("uris", chunk.join(","));
            let answers: Vec<bool> = self.load(request)?;
            if answers.len() != chunk.len() {
                return Err(Error::WebApiError(format!(
                    "library/contains answered {} values for {} URIs",
                    answers.len(),
                    chunk.len()
                )));
            }
            saved.extend(answers);
        }
        Ok(saved)
    }

    // https://developer.spotify.com/documentation/web-api/reference/change-playlist-details
    pub fn change_playlist_details(&self, id: &str, name: &str) -> Result<(), Error> {
        let request = &RequestBuilder::new(format!("v1/playlists/{id}"), Method::Put, None)
            .set_body(Some(json!({ "name": name })));
        self.send_empty_json(request)?;
        Ok(())
    }

    // https://developer.spotify.com/documentation/web-api/reference/add-items-to-playlist
    pub fn add_track_to_playlist(&self, playlist_id: &str, track_uri: &str) -> Result<(), Error> {
        let request = &RequestBuilder::new(
            format!("v1/playlists/{playlist_id}/items"),
            Method::Post,
            Some(json!({"uris": [track_uri]})),
        );
        self.send_empty_json(request)
    }

    // https://developer.spotify.com/documentation/web-api/reference/remove-playlist-items
    pub fn remove_track_from_playlist(
        &self,
        playlist_id: &str,
        track_uri: &str,
    ) -> Result<(), Error> {
        let request = &RequestBuilder::new(
            format!("v1/playlists/{playlist_id}/items"),
            Method::Delete,
            Some(json!({ "items": [{ "uri": track_uri }] })),
        );
        self.send_empty_json(request)
    }
}

/// Search endpoints.
impl WebApi {
    // https://developer.spotify.com/documentation/web-api/reference/search/
    pub fn search(
        &self,
        query: &str,
        topics: &[SearchTopic],
        limit: usize,
    ) -> Result<SearchResults, Error> {
        #[derive(Deserialize)]
        struct ApiSearchResults {
            artists: Option<Page<Artist>>,
            albums: Option<Page<Arc<Album>>>,
            tracks: Option<Page<Arc<Track>>>,
            playlists: Option<Page<Playlist>>,
            shows: Option<Page<Arc<Show>>>,
        }

        let encoded_query = urlencoding::encode(query);
        let type_query_param = topics.iter().map(SearchTopic::as_str).join(",");
        let request = &RequestBuilder::new("v1/search", Method::Get, None)
            .query("q", encoded_query)
            .query("type", &type_query_param)
            .query("limit", limit.to_string())
            .query("market", "from_token");

        let result: ApiSearchResults = self.load(request)?;

        let artists = result.artists.map_or_else(Vector::new, |page| page.items);
        let albums = result.albums.map_or_else(Vector::new, |page| page.items);
        let tracks = result.tracks.map_or_else(Vector::new, |page| page.items);
        let playlists = result.playlists.map_or_else(Vector::new, |page| page.items);
        let shows = result.shows.map_or_else(Vector::new, |page| page.items);
        let topic = (topics.len() == 1).then_some(topics[0]);

        Ok(SearchResults {
            query: query.into(),
            topic,
            artists,
            albums,
            tracks,
            playlists,
            shows,
        })
    }

    pub fn load_spotify_link(&self, link: &SpotifyUrl) -> Result<Nav, Error> {
        let nav = match link {
            SpotifyUrl::Playlist(id) => Nav::PlaylistDetail(self.get_playlist(id)?.link()),
            SpotifyUrl::Artist(id) => Nav::ArtistDetail(self.get_artist(id)?.link()),
            SpotifyUrl::Album(id) => Nav::AlbumDetail(self.get_album(id)?.data.link(), None),
            SpotifyUrl::Show(id) => Nav::ShowDetail(self.get_show(id)?.data.link()),
            SpotifyUrl::Track(id) => {
                let track = self.get_track(id)?;
                let album = track.album.clone().ok_or_else(|| {
                    Error::WebApiError("Track was found but has no album".to_string())
                })?;
                Nav::AlbumDetail(album, Some(track.id))
            }
        };
        Ok(nav)
    }
}

/// Recommendation endpoints.
impl WebApi {
    // https://developer.spotify.com/documentation/web-api/reference/get-recommendations
    pub fn get_recommendations(
        &self,
        data: Arc<RecommendationsRequest>,
    ) -> Result<Recommendations, Error> {
        let seed_artists = data.seed_artists.iter().map(|link| &link.id).join(", ");
        let seed_tracks = data
            .seed_tracks
            .iter()
            .map(|track| track.0.to_base62())
            .join(", ");

        let mut request = RequestBuilder::new("v1/recommendations", Method::Get, None)
            .query("market", "from_token")
            .query("limit", "100")
            .query("seed_artists", &seed_artists)
            .query("seed_tracks", &seed_tracks);

        fn add_range_param(
            req: RequestBuilder,
            r: Range<impl ToString>,
            s: &str,
        ) -> RequestBuilder {
            let mut req = req;
            if let Some(v) = r.min {
                req = req.query(format!("min_{s}"), v.to_string());
            }
            if let Some(v) = r.max {
                req = req.query(format!("max_{s}"), v.to_string());
            }
            if let Some(v) = r.target {
                req = req.query(format!("target_{s}"), v.to_string());
            }
            req
        }

        request = add_range_param(request, data.params.duration_ms, "duration_ms");
        request = add_range_param(request, data.params.popularity, "popularity");
        request = add_range_param(request, data.params.key, "key");
        request = add_range_param(request, data.params.mode, "mode");
        request = add_range_param(request, data.params.tempo, "tempo");
        request = add_range_param(request, data.params.time_signature, "time_signature");
        request = add_range_param(request, data.params.acousticness, "acousticness");
        request = add_range_param(request, data.params.danceability, "danceability");
        request = add_range_param(request, data.params.energy, "energy");
        request = add_range_param(request, data.params.instrumentalness, "instrumentalness");
        request = add_range_param(request, data.params.liveness, "liveness");
        request = add_range_param(request, data.params.loudness, "loudness");
        request = add_range_param(request, data.params.speechiness, "speechiness");
        request = add_range_param(request, data.params.valence, "valence");

        let mut result: Recommendations = self.load(&request)?;
        result.request = data;
        Ok(result)
    }
}

/// Image endpoints.
impl WebApi {
    /// Load the image at `uri` and decode it with `decode`, which gets the
    /// encoded bytes (JPEG, PNG, WebP, ...) and returns whatever the UI draws.
    /// The disk cache is tried first; a cached file that doesn't decode is
    /// fetched again. Keeping decoded images in memory is up to the caller.
    pub fn get_image<T, E: Display>(
        &self,
        uri: Arc<str>,
        decode: impl Fn(&[u8]) -> Result<T, E>,
    ) -> Result<T, Error> {
        if let Some(image) = self
            .cache
            .get_image_from_disk(&uri)
            .and_then(|bytes| decode(&bytes).ok())
        {
            return Ok(image);
        }

        // Split the URI into its components
        let parsed = url::Url::parse(&uri)
            .map_err(|err| Error::WebApiError(format!("invalid image url: {err}")))?;

        let protocol = parsed.scheme();
        let base_uri = parsed
            .host_str()
            .ok_or_else(|| Error::WebApiError("invalid image url: no host".to_string()))?;
        let path = parsed.path().trim_start_matches('/');

        let mut queries = std::collections::HashMap::new();
        for (k, v) in parsed.query_pairs() {
            queries.insert(k.to_string(), v.to_string());
        }

        let request = RequestBuilder::new(path, Method::Get, None)
            .set_protocol(protocol)
            .set_base_uri(base_uri);

        let response = self.send(&request)?;
        let mut body = Vec::new();
        response.into_body().into_reader().read_to_end(&mut body)?;

        // Save raw image data to disk cache
        self.cache.save_image_to_disk(&uri, &body);

        decode(&body).map_err(|err| Error::WebApiError(err.to_string()))
    }
}

#[derive(Debug, Clone)]
enum Method {
    Post,
    Put,
    Delete,
    Get,
}

// Creating a new URI builder so aid in the creation of uris with extendable queries.
#[derive(Debug, Clone)]
struct RequestBuilder {
    protocol: String,
    base_uri: String,
    path: String,
    queries: HashMap<String, String>,
    headers: HashMap<String, String>,
    method: Method,
    body: Option<serde_json::Value>,
    // When set, authenticate with the first-party Login5 bearer + client-token
    // (for `api-partner.spotify.com`) instead of the Web API OAuth token.
    partner_auth: bool,
    // The caller handles 403 and 404 itself (by trying pathfinder), so they
    // aren't logged as failures.
    has_fallback: bool,
}

impl RequestBuilder {
    // By default, we use https and the api.spotify.com
    fn new(path: impl Display, method: Method, body: Option<serde_json::Value>) -> Self {
        Self {
            protocol: "https".to_string(),
            base_uri: "api.spotify.com".to_string(),
            path: path.to_string(),
            queries: HashMap::new(),
            headers: HashMap::new(),
            method,
            body,
            partner_auth: false,
            has_fallback: false,
        }
    }

    /// The caller falls back to another source on 403 or 404, so those are
    /// expected and logged at debug rather than as failures.
    fn with_fallback(mut self) -> Self {
        self.has_fallback = true;
        self
    }

    /// Authenticate this request with the first-party Login5 bearer +
    /// client-token, as required by `api-partner.spotify.com`.
    fn partner_auth(mut self) -> Self {
        self.partner_auth = true;
        self
    }

    fn query(mut self, key: impl Display, value: impl Display) -> Self {
        self.queries.insert(key.to_string(), value.to_string());
        self
    }

    fn header(mut self, key: impl Display, value: impl Display) -> Self {
        self.headers.insert(key.to_string(), value.to_string());
        self
    }

    fn set_protocol(mut self, protocol: impl Display) -> Self {
        self.protocol = protocol.to_string();
        self
    }
    fn get_headers(&self) -> &HashMap<String, String> {
        &self.headers
    }
    fn get_body(&self) -> Option<&serde_json::Value> {
        self.body.as_ref()
    }
    fn set_body(mut self, body: Option<serde_json::Value>) -> Self {
        self.body = body;
        self
    }
    fn get_method(&self) -> &Method {
        &self.method
    }
    fn set_base_uri(mut self, url: impl Display) -> Self {
        self.base_uri = url.to_string();
        self
    }
    /// Method and endpoint for log messages, without the query (which can
    /// hold user data) and never with credentials.  Pathfinder requests all
    /// share one path, so they are told apart by their operation name.
    fn describe(&self) -> String {
        let method = match self.method {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Delete => "DELETE",
        };
        let operation = self
            .body
            .as_ref()
            .and_then(|body| body.get("operationName")?.as_str())
            .map(|name| format!(" ({name})"))
            .unwrap_or_default();
        format!("{method} {}/{}{operation}", self.base_uri, self.path)
    }

    fn build(&self) -> String {
        let mut url = format!("{}://{}/{}", self.protocol, self.base_uri, self.path);
        if !self.queries.is_empty() {
            url.push('?');
            url.push_str(
                &self
                    .queries
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join("&"),
            );
        }
        url
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_total_is_reported_only_when_paging_was_cut() {
        // Everything was reached: nothing cut, even if some items were skipped.
        assert_eq!(cut_total(Some(120), 150), None);
        assert_eq!(cut_total(Some(120), 120), None);
        // Stopped at the limit.
        assert_eq!(cut_total(Some(900), 550), Some(900));
        // No total to report.
        assert_eq!(cut_total(None, 550), None);
    }

    #[test]
    fn describe_leaves_out_the_query() {
        let request = RequestBuilder::new("v1/me/tracks", Method::Get, None)
            .query("limit", 50)
            .query("market", "from_token");
        assert_eq!(request.describe(), "GET api.spotify.com/v1/me/tracks");
    }

    #[test]
    fn describe_names_the_pathfinder_operation() {
        let request = RequestBuilder::new(
            "pathfinder/v2/query",
            Method::Post,
            Some(json!({ "operationName": "fetchPlaylist", "variables": { "sp_t": "x" } })),
        )
        .set_base_uri("api-partner.spotify.com");
        assert_eq!(
            request.describe(),
            "POST api-partner.spotify.com/pathfinder/v2/query (fetchPlaylist)"
        );
    }

    #[test]
    fn followed_artists_page_parses_and_skips_nulls() {
        let body = json!({ "artists": {
            "items": [
                { "id": "0TnOYISbd1XYRBk9myaseg", "name": "Pitbull", "images": [
                    { "url": "https://i.scdn.co/image/a", "height": 640, "width": 640 }
                ] },
                null
            ],
            "next": null,
            "cursors": { "after": "0TnOYISbd1XYRBk9myaseg" },
            "total": 2,
            "limit": 50
        } });
        let page: FollowedArtists = serde_json::from_value(body).unwrap();
        assert_eq!(page.artists.items.len(), 1);
        assert_eq!(&*page.artists.items[0].name, "Pitbull");
        assert_eq!(
            page.artists.cursors.unwrap().after.as_deref(),
            Some("0TnOYISbd1XYRBk9myaseg")
        );
    }

    #[test]
    fn last_followed_artists_page_has_no_cursor() {
        let body = json!({ "artists": {
            "items": [], "cursors": { "after": null }, "total": 0, "limit": 50
        } });
        let page: FollowedArtists = serde_json::from_value(body).unwrap();
        assert!(page.artists.cursors.unwrap().after.is_none());
    }

    fn followed_page(names: &[&str], after: Option<&str>) -> FollowedArtistsPage {
        let items: Vec<_> = names
            .iter()
            .map(|name| json!({ "id": name, "name": name, "images": [] }))
            .collect();
        serde_json::from_value(json!({ "items": items, "cursors": { "after": after } })).unwrap()
    }

    #[test]
    fn followed_artists_follow_the_cursor_until_it_ends() {
        let mut calls = Vec::new();
        let artists = collect_followed_artists(100, |after| {
            calls.push(after.map(str::to_string));
            Ok(match after {
                None => followed_page(&["a", "b"], Some("b")),
                _ => followed_page(&["c"], None),
            })
        })
        .unwrap();
        assert_eq!(artists.len(), 3);
        assert_eq!(calls, [None, Some("b".to_string())]);
    }

    #[test]
    fn followed_artists_stop_on_an_empty_page_with_a_cursor() {
        let mut calls = 0;
        let artists = collect_followed_artists(100, |_| {
            calls += 1;
            Ok(match calls {
                1 => followed_page(&["a"], Some("a")),
                _ => followed_page(&[], Some("zzz")),
            })
        })
        .unwrap();
        assert_eq!(artists.len(), 1);
        assert_eq!(calls, 2);
    }

    #[test]
    fn followed_artists_stop_on_a_repeated_cursor() {
        let mut calls = 0;
        collect_followed_artists(100, |_| {
            calls += 1;
            Ok(followed_page(&["a"], Some("same")))
        })
        .unwrap();
        assert_eq!(calls, 2);
    }

    #[test]
    fn followed_artists_stop_at_the_page_cap_and_the_limit() {
        let mut calls = 0;
        collect_followed_artists(usize::MAX, |_| {
            calls += 1;
            Ok(followed_page(&["a"], Some(&calls.to_string())))
        })
        .unwrap();
        assert_eq!(calls, MAX_FOLLOWED_PAGES);

        let artists = collect_followed_artists(2, |after| {
            Ok(followed_page(&["a", "b"], Some(after.unwrap_or("first"))))
        })
        .unwrap();
        assert_eq!(artists.len(), 2);
    }

    #[test]
    fn categories_parse_with_and_without_icons() {
        let body = json!({ "categories": {
            "items": [
                { "id": "pop", "name": "Pop", "icons": [
                    { "url": "https://t.scdn.co/pop.jpg", "height": 274, "width": 274 }
                ] },
                { "id": "party", "name": "Party" },
                null
            ],
            "limit": 40, "offset": 0, "total": 3
        } });
        let response: CategoriesResponse = serde_json::from_value(body).unwrap();
        let items = response.categories.items;
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].icons.len(), 1);
        assert!(items[1].icons.is_empty());
    }

    #[test]
    fn library_request_sends_uris_as_query() {
        let request = library_request(Method::Put, "spotify:track:3sK8wGT43QFpWrvNQsrQya");
        assert_eq!(
            request.build(),
            "https://api.spotify.com/v1/me/library?uris=spotify:track:3sK8wGT43QFpWrvNQsrQya"
        );
        assert!(request.get_body().is_none());
    }

    // Trimmed from a live `fetchPlaylist` response for a playlist owned by
    // another user.
    fn fetch_playlist_sample() -> serde_json::Value {
        json!({
            "data": {
                "playlistV2": {
                    "__typename": "Playlist",
                    "uri": "spotify:playlist:0RVsYPVZ7UoJvmNdh7bq7q",
                    "name": "5SOS Setlist 2026",
                    "description": "",
                    "collaborative": false,
                    "images": { "items": [{ "sources": [
                        { "url": "https://image-cdn-ak.spotifycdn.com/image/x", "width": 640, "height": 640 }
                    ] }] },
                    "ownerV2": { "data": {
                        "__typename": "User",
                        "name": "The Sound Of: Artists",
                        "uri": "spotify:user:31dniyid5qio7qkpuhjimmeadv2q",
                        "username": "31dniyid5qio7qkpuhjimmeadv2q"
                    } },
                    "content": {
                        "__typename": "PlaylistItemsPage",
                        "totalCount": 26,
                        "pagingInfo": { "limit": 1, "offset": 0 },
                        "items": [{
                            "uid": "a",
                            "itemV2": {
                                "__typename": "TrackResponseWrapper",
                                "data": {
                                    "__typename": "Track",
                                    "uri": "spotify:track:3sK8wGT43QFpWrvNQsrQya",
                                    "name": "NOT OK",
                                    "trackDuration": { "totalMilliseconds": 201000 },
                                    "albumOfTrack": {
                                        "uri": "spotify:album:2up3OPMp9Tb4dAKM2erWXQ",
                                        "name": "Album",
                                        "coverArt": { "sources": [] }
                                    },
                                    "artists": { "items": [{
                                        "uri": "spotify:artist:5Rl15oVamLq7FbSb0NNBNy",
                                        "profile": { "name": "5 Seconds of Summer" }
                                    }] },
                                    "discNumber": 1,
                                    "trackNumber": 3,
                                    "playability": { "playable": true },
                                    "contentRating": { "label": "EXPLICIT" }
                                }
                            }
                        }, {
                            "uid": "b",
                            "itemV2": { "__typename": "EpisodeResponseWrapper", "data": {} }
                        }]
                    }
                }
            }
        })
    }

    #[test]
    fn fetch_playlist_reads_name_owner_and_count() {
        let response: FetchPlaylistResponse =
            serde_json::from_value(fetch_playlist_sample()).unwrap();
        let playlist = response.data.playlist_v2.to_playlist();
        assert_eq!(playlist.id.as_ref(), "0RVsYPVZ7UoJvmNdh7bq7q");
        assert_eq!(playlist.name.as_ref(), "5SOS Setlist 2026");
        assert_eq!(
            playlist.owner.display_name.as_ref(),
            "The Sound Of: Artists"
        );
        assert_eq!(playlist.owner.id.as_ref(), "31dniyid5qio7qkpuhjimmeadv2q");
        assert_eq!(playlist.track_count, Some(26));
    }

    #[test]
    fn fetch_playlist_reads_tracks_and_skips_other_items() {
        let response: FetchPlaylistResponse =
            serde_json::from_value(fetch_playlist_sample()).unwrap();
        let tracks: Vec<Track> = response
            .data
            .playlist_v2
            .content
            .items
            .iter()
            .filter_map(|item| match &item.item_v2 {
                Some(PartnerItem::Track { data }) => data.to_track(0),
                _ => None,
            })
            .collect();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].name.as_ref(), "NOT OK");
        assert_eq!(tracks[0].duration, Duration::from_millis(201000));
        assert!(tracks[0].explicit);
        assert_eq!(tracks[0].artists[0].name.as_ref(), "5 Seconds of Summer");
    }

    #[test]
    fn iso8601_reads_utc_timestamps() {
        assert_eq!(parse_iso8601("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso8601("2000-03-01T00:00:00Z"), Some(951_868_800));
        assert_eq!(
            parse_iso8601("2026-12-05T10:11:12.345Z"),
            Some(1_796_465_472)
        );
        assert_eq!(parse_iso8601("not a date"), None);
        assert_eq!(parse_iso8601("2026-13-05T10:11:12Z"), None);
    }

    #[test]
    fn user_id_reads_web_api_and_pathfinder_shapes() {
        let web_api = json!({ "id": "someone", "uri": "spotify:user:someone", "type": "user" });
        assert_eq!(user_id_of(&web_api).as_deref(), Some("someone"));
        let pathfinder = json!({ "data": { "__typename": "User", "uri": "spotify:user:abc", "username": "abc" } });
        assert_eq!(user_id_of(&pathfinder).as_deref(), Some("abc"));
        let only_uri = json!({ "uri": "spotify:user:xyz" });
        assert_eq!(user_id_of(&only_uri).as_deref(), Some("xyz"));
        assert_eq!(user_id_of(&json!({})), None);
    }

    #[test]
    fn fetch_playlist_reads_added_at_and_added_by() {
        let mut sample = fetch_playlist_sample();
        let item = &mut sample["data"]["playlistV2"]["content"]["items"][0];
        item["addedAt"] = json!({ "isoString": "2026-12-05T10:11:12Z" });
        item["addedBy"] = json!({ "data": { "__typename": "User", "username": "abc" } });
        let response: FetchPlaylistResponse = serde_json::from_value(sample).unwrap();
        let items = &response.data.playlist_v2.content.items;
        assert_eq!(items[0].added_at(), Some(1_796_465_472));
        assert_eq!(items[0].added_by().as_deref(), Some("abc"));
        // The other item has neither.
        assert_eq!(items[1].added_at(), None);
        assert_eq!(items[1].added_by(), None);
    }

    #[test]
    fn library_contains_sends_uris_comma_separated() {
        let request = RequestBuilder::new("v1/me/library/contains", Method::Get, None)
            .query("uris", ["spotify:track:a", "spotify:track:b"].join(","));
        assert_eq!(
            request.build(),
            "https://api.spotify.com/v1/me/library/contains?uris=spotify:track:a,spotify:track:b"
        );
    }

    #[test]
    fn fetch_playlist_without_total_has_unknown_count() {
        let mut sample = fetch_playlist_sample();
        sample["data"]["playlistV2"]["content"]
            .as_object_mut()
            .unwrap()
            .remove("totalCount");
        let response: FetchPlaylistResponse = serde_json::from_value(sample).unwrap();
        assert_eq!(response.data.playlist_v2.to_playlist().track_count, None);
    }

    #[test]
    fn the_track_radio_is_the_first_playlist_of_the_mix() {
        let mix: RadioMix = serde_json::from_str(
            r#"{"mediaItems":[{"uri":"spotify:playlist:37i9dQZEVXbMDoHDwVN2tF"}]}"#,
        )
        .unwrap();
        assert_eq!(
            mix.playlist_uri().as_deref(),
            Some("spotify:playlist:37i9dQZEVXbMDoHDwVN2tF")
        );

        // Other items are skipped, extra fields are ignored.
        let mix: RadioMix = serde_json::from_str(
            r#"{"mediaItems":[{"uri":"spotify:album:1","name":"x"},
                {"uri":"spotify:playlist:a"},{"uri":"spotify:playlist:b"}],"other":1}"#,
        )
        .unwrap();
        assert_eq!(mix.playlist_uri().as_deref(), Some("spotify:playlist:a"));

        // No playlist, no items, or none of the key at all: no radio.
        for json in [
            r#"{"mediaItems":[{"uri":"spotify:album:1"}]}"#,
            r#"{"mediaItems":[]}"#,
            r#"{}"#,
        ] {
            let mix: RadioMix = serde_json::from_str(json).unwrap();
            assert_eq!(mix.playlist_uri(), None, "{json}");
        }
    }
}
