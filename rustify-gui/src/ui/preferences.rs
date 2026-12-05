use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::{
    cmd,
    data::{
        AppState, AudioQuality, Authentication, Config, PlaybackEngine, Preferences,
        PreferencesTab, Promise, SliderScrollScale, Theme,
    },
    widget::{icons, Async, Border, Checkbox, MyWidgetExt},
};
use druid::{
    text::ParseFormatter,
    widget::{
        Button, Controller, CrossAxisAlignment, Flex, Label, LineBreaking, MainAxisAlignment,
        RadioGroup, SizedBox, Slider, TextBox, ViewSwitcher,
    },
    Color, Data, Env, Event, EventCtx, Insets, Lens, LensExt, LifeCycle, LifeCycleCtx, Selector,
    Widget, WidgetExt,
};
use rustify_core::{
    connection::Credentials,
    lastfm,
    oauth::{self, WebApiToken},
    session::SessionConfig,
};

use super::{icons::SvgIcon, theme};

const CLEAR_CACHE: Selector = Selector::new("app.preferences.clear-cache");

// Helper function for creating a labeled input row
fn make_input_row<L>(
    label_text: &'static str,
    placeholder_text: &'static str,
    lens: L,
) -> impl Widget<AppState>
where
    L: Lens<AppState, String> + 'static,
{
    Flex::row()
        .cross_axis_alignment(CrossAxisAlignment::Center)
        .with_child(
            SizedBox::new(Label::new(label_text))
                .width(theme::grid(12.0))
                .align_left(),
        )
        .with_flex_child(
            TextBox::new()
                .with_placeholder(placeholder_text)
                .lens(lens)
                .fix_width(theme::grid(30.0)),
            1.0,
        )
}

pub fn account_setup_widget() -> impl Widget<AppState> {
    Flex::column()
        .must_fill_main_axis(true)
        .cross_axis_alignment(CrossAxisAlignment::Start)
        .with_child(
            Label::dynamic(|data: &AppState, _| {
                if data.config.has_credentials() {
                    "Reconnect Rustify to the Spotify Web API".to_string()
                } else {
                    "Welcome to Rustify".to_string()
                }
            })
            .with_font(theme::UI_FONT_MEDIUM)
            .with_line_break_mode(LineBreaking::WordWrap),
        )
        .with_spacer(theme::grid(1.0))
        .with_child(
            Label::new(
                "You log in on Spotify's own pages in your browser. Rustify never sees your \
                 password, and talks only to Spotify's servers.",
            )
            .with_text_color(theme::PLACEHOLDER_COLOR)
            .with_line_break_mode(LineBreaking::WordWrap),
        )
        .with_spacer(theme::grid(3.0))
        .with_child(account_tab_widget(AccountTab::FirstSetup).expand_width())
        .padding(theme::grid(4.0))
        .scroll()
        .vertical()
        .content_must_fill(true)
        .padding(if cfg!(target_os = "macos") {
            // Accommodate the window controls on Mac.
            Insets::new(0.0, 24.0, 0.0, 0.0)
        } else {
            Insets::ZERO
        })
}

pub fn preferences_widget() -> impl Widget<AppState> {
    const PROPAGATE_FLAGS: Selector = Selector::new("app.preferences.propagate-flags");

    Flex::column()
        .must_fill_main_axis(true)
        .cross_axis_alignment(CrossAxisAlignment::Fill)
        .with_child(
            tabs_widget()
                .padding(theme::grid(2.0))
                .background(theme::BACKGROUND_LIGHT),
        )
        .with_child(
            ViewSwitcher::new(
                |state: &AppState, _| state.preferences.active,
                |active, _, _| match active {
                    PreferencesTab::General => general_tab_widget().boxed(),
                    PreferencesTab::Account => {
                        account_tab_widget(AccountTab::InPreferences).boxed()
                    }
                    PreferencesTab::Cache => cache_tab_widget().boxed(),
                    PreferencesTab::About => about_tab_widget().boxed(),
                },
            )
            .padding(theme::grid(4.0))
            .background(Border::Top.with_color(theme::GREY_500)),
        )
        .on_update(|ctx, old_data, data, _| {
            // Immediately save any changes in the config.
            if !old_data.config.same(&data.config) {
                data.config.save();
            }

            // Propagate some flags further to the state.
            if !old_data
                .config
                .show_track_cover
                .same(&data.config.show_track_cover)
            {
                ctx.submit_command(PROPAGATE_FLAGS);
            }
        })
        .on_command(PROPAGATE_FLAGS, |_, (), data| {
            data.common_ctx_mut().show_track_cover = data.config.show_track_cover;
        })
        .scroll()
        .vertical()
        .content_must_fill(true)
        .padding(if cfg!(target_os = "macos") {
            // Accommodate the window controls on Mac.
            Insets::new(0.0, 24.0, 0.0, 0.0)
        } else {
            Insets::ZERO
        })
}

fn tabs_widget() -> impl Widget<AppState> {
    Flex::row()
        .must_fill_main_axis(true)
        .main_axis_alignment(MainAxisAlignment::Center)
        .with_child(tab_link_widget(
            "General",
            &icons::PREFERENCES,
            PreferencesTab::General,
        ))
        .with_default_spacer()
        .with_child(tab_link_widget(
            "Account",
            &icons::ACCOUNT,
            PreferencesTab::Account,
        ))
        .with_default_spacer()
        .with_child(tab_link_widget(
            "Cache",
            &icons::STORAGE,
            PreferencesTab::Cache,
        ))
        .with_default_spacer()
        .with_child(tab_link_widget(
            "About",
            &icons::HEART,
            PreferencesTab::About,
        ))
}

fn tab_link_widget(
    text: &'static str,
    icon: &SvgIcon,
    tab: PreferencesTab,
) -> impl Widget<AppState> {
    Flex::column()
        .with_child(icon.scale(theme::ICON_SIZE_LARGE))
        .with_default_spacer()
        .with_child(Label::new(text).with_font(theme::UI_FONT_MEDIUM))
        .padding(theme::grid(1.0))
        .link()
        .rounded(theme::BUTTON_BORDER_RADIUS)
        .active(move |state: &AppState, _| tab == state.preferences.active)
        .on_left_click(move |_, _, state: &mut AppState, _| {
            state.preferences.active = tab;
        })
        .env_scope(|env, _| {
            env.set(theme::LINK_ACTIVE_COLOR, env.get(theme::BACKGROUND_DARK));
        })
}

fn general_tab_widget() -> impl Widget<AppState> {
    let mut col = Flex::column()
        .cross_axis_alignment(CrossAxisAlignment::Start)
        .must_fill_main_axis(true);

    // Theme
    col = col
        .with_child(Label::new("Theme").with_font(theme::UI_FONT_MEDIUM))
        .with_spacer(theme::grid(2.0))
        .with_child(
            RadioGroup::column(vec![("Light", Theme::Light), ("Dark", Theme::Dark)])
                .lens(AppState::config.then(Config::theme)),
        );

    col = col.with_spacer(theme::grid(1.5));

    // Show track covers
    col = col.with_child(
        Checkbox::new("Show album covers for tracks")
            .lens(AppState::config.then(Config::show_track_cover)),
    );

    col = col.with_spacer(theme::grid(3.0));

    // Playback engine
    col = col
        .with_child(Label::new("Playback engine").with_font(theme::UI_FONT_MEDIUM))
        .with_spacer(theme::grid(1.0))
        .with_child(
            Label::new(
                "Spotify no longer gives the built-in player audio keys for many accounts. The \
                 web player plays through Spotify's own Web Playback SDK instead (not available \
                 on Linux, and no local files). Restart Rustify after changing this.",
            )
            .with_text_color(theme::PLACEHOLDER_COLOR)
            .with_line_break_mode(LineBreaking::WordWrap),
        )
        .with_spacer(theme::grid(1.0))
        .with_child(if PlaybackEngine::WEB_PLAYER_SUPPORTED {
            RadioGroup::column(vec![
                ("Web player (recommended)", PlaybackEngine::WebPlayer),
                ("Built-in", PlaybackEngine::BuiltIn),
            ])
            .lens(AppState::config.then(Config::playback_engine))
            .boxed()
        } else {
            Label::new("Built-in (the web player isn't available on this platform)").boxed()
        });

    col = col.with_spacer(theme::grid(3.0));

    // Audio quality
    col = col
        .with_child(Label::new("Audio quality").with_font(theme::UI_FONT_MEDIUM))
        .with_spacer(theme::grid(2.0))
        .with_child(
            RadioGroup::column(vec![
                ("Low (96kbit)", AudioQuality::Low),
                ("Normal (160kbit)", AudioQuality::Normal),
                ("High (320kbit)", AudioQuality::High),
            ])
            .lens(AppState::config.then(Config::audio_quality)),
        );

    col = col.with_spacer(theme::grid(3.0));

    // Sliders
    col = col
        .with_child(Label::new("Slider Scrolling").with_font(theme::UI_FONT_MEDIUM))
        .with_spacer(theme::grid(2.0))
        .with_child(
            Flex::row()
                .with_child(
                    SizedBox::new(Label::dynamic(|state: &AppState, _| {
                        format!("{:.1}", state.config.slider_scroll_scale.scale)
                    }))
                    .width(20.0),
                )
                .with_spacer(theme::grid(0.5))
                .with_child(
                    Slider::new().with_range(0.0, 7.0).lens(
                        AppState::config
                            .then(Config::slider_scroll_scale)
                            .then(SliderScrollScale::scale),
                    ),
                )
                .with_spacer(theme::grid(0.5))
                .with_child(Label::new("Sensitivity")),
        );

    col = col.with_spacer(theme::grid(3.0));

    col = col
        .with_child(Label::new("Seek Duration").with_font(theme::UI_FONT_MEDIUM))
        .with_spacer(theme::grid(2.0))
        .with_child(
            Flex::row()
                .with_child(
                    TextBox::new().with_formatter(ParseFormatter::with_format_fn(
                        |usize: &usize| usize.to_string(),
                    )),
                )
                .lens(AppState::config.then(Config::seek_duration)),
        );

    col = col.with_spacer(theme::grid(3.0));

    col = col
        .with_child(
            Label::new("Max Loaded Tracks (requires restart)").with_font(theme::UI_FONT_MEDIUM),
        )
        .with_spacer(theme::grid(2.0))
        .with_child(
            Flex::row()
                .with_child(
                    TextBox::new().with_formatter(ParseFormatter::with_format_fn(
                        |usize: &usize| usize.to_string(),
                    )),
                )
                .lens(AppState::config.then(Config::paginated_limit)),
        );

    col
}

struct CacheController {
    thread: Option<JoinHandle<()>>,
}

impl CacheController {
    const RESULT: Selector<Option<u64>> = Selector::new("app.preferences.measure-cache-size");

    fn new() -> Self {
        Self { thread: None }
    }

    fn start_measuring(&mut self, sink: druid::ExtEventSink, widget_id: druid::WidgetId) {
        if self.thread.is_some() {
            return;
        }
        let handle = thread::spawn(move || {
            let size = Preferences::measure_cache_usage();
            sink.submit_command(Self::RESULT, size, widget_id).unwrap();
        });
        self.thread.replace(handle);
    }
}

impl<W: Widget<Preferences>> Controller<Preferences, W> for CacheController {
    fn event(
        &mut self,
        child: &mut W,
        ctx: &mut EventCtx,
        event: &Event,
        data: &mut Preferences,
        env: &Env,
    ) {
        match &event {
            Event::Command(cmd) if cmd.is(CLEAR_CACHE) => {
                if let Some(cache) = &data.cache {
                    if let Err(err) = cache.clear() {
                        log::error!("Failed to clear cache: {err}");
                    } else {
                        // After clearing, re-measure the cache size.
                        self.start_measuring(ctx.get_external_handle(), ctx.widget_id());
                    }
                }
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(Self::RESULT) => {
                let result = cmd.get_unchecked(Self::RESULT).to_owned();
                data.cache_size.resolve_or_reject((), result.ok_or(()));
                self.thread.take();
                ctx.set_handled();
            }
            _ => {
                child.event(ctx, event, data, env);
            }
        }
    }

    fn lifecycle(
        &mut self,
        child: &mut W,
        ctx: &mut LifeCycleCtx,
        event: &LifeCycle,
        data: &Preferences,
        env: &Env,
    ) {
        if let LifeCycle::WidgetAdded = &event {
            self.start_measuring(ctx.get_external_handle(), ctx.widget_id());
        }
        child.lifecycle(ctx, event, data, env);
    }
}

#[derive(Copy, Clone)]
enum AccountTab {
    FirstSetup,
    InPreferences,
}

fn account_tab_widget(tab: AccountTab) -> impl Widget<AppState> {
    let mut col = Flex::column().cross_axis_alignment(match tab {
        AccountTab::FirstSetup => CrossAxisAlignment::Center,
        AccountTab::InPreferences => CrossAxisAlignment::Start,
    });

    if matches!(tab, AccountTab::InPreferences) {
        col = col
            .with_child(Label::new("Spotify Account").with_font(theme::UI_FONT_MEDIUM))
            .with_spacer(theme::grid(2.0));
    }

    col = col
        .with_child(client_id_setup_widget())
        .with_spacer(theme::grid(3.0))
        .with_child(login_buttons_widget(tab))
        .with_spacer(theme::grid(1.0))
        .with_child(login_status_widget());

    if matches!(tab, AccountTab::InPreferences) {
        col = col
            .with_spacer(theme::grid(2.0))
            .with_child(Label::new("Last.fm Account").with_font(theme::UI_FONT_MEDIUM))
            .with_spacer(theme::grid(1.0))
            .with_child(
                Label::new("Connect your Last.fm account to scrobble tracks you listen to.")
                    .with_text_color(theme::PLACEHOLDER_COLOR)
                    .with_line_break_mode(LineBreaking::WordWrap),
            )
            .with_spacer(theme::grid(2.0))
            .with_child(ViewSwitcher::new(
                |data: &AppState, _| data.config.lastfm_session_key.is_some(),
                |connected, _, _| {
                    if *connected {
                        // --- Connected View ---
                        lastfm_connected_view().boxed()
                    } else {
                        // --- Disconnected View ---
                        lastfm_disconnected_view().boxed()
                    }
                },
            ));
    }
    col.controller(Authenticate::new(tab))
}

fn lastfm_connected_view() -> impl Widget<AppState> {
    Flex::column()
        .cross_axis_alignment(CrossAxisAlignment::Start)
        .with_child(
            Flex::row()
                .with_child(
                    Checkbox::new("Toggle scrobbling")
                        .lens(AppState::config.then(Config::lastfm_enable))
                        .padding((0.0, 0.0, theme::grid(1.0), 0.0)),
                )
                .with_child(
                    Button::new("Disconnect").on_click(|_ctx, data: &mut AppState, _| {
                        data.config.lastfm_session_key = None;
                        data.config.lastfm_api_key = None;
                        data.config.lastfm_api_secret = None;
                        data.config.save();
                        data.preferences.lastfm_auth_result = None;
                        data.preferences.auth.lastfm_api_key_input.clear();
                        data.preferences.auth.lastfm_api_secret_input.clear();
                    }),
                ),
        )
}

fn lastfm_disconnected_view() -> impl Widget<AppState> {
    Flex::column()
        .cross_axis_alignment(CrossAxisAlignment::Start)
        .with_child(make_input_row(
            "API Key:",
            "Enter your Last.fm API Key",
            AppState::preferences
                .then(Preferences::auth)
                .then(Authentication::lastfm_api_key_input),
        ))
        .with_default_spacer()
        .with_child(make_input_row(
            "API Secret:",
            "Enter your Last.fm API Secret",
            AppState::preferences
                .then(Preferences::auth)
                .then(Authentication::lastfm_api_secret_input),
        ))
        .with_spacer(theme::grid(2.0))
        .with_child(
            Flex::row() // Put buttons in a row
                .with_child(Button::new("Connect Last.fm Account").on_click(
                    |ctx, data: &mut AppState, _| {
                        // Check temporary input fields before proceeding
                        let key_input = &data.preferences.auth.lastfm_api_key_input;
                        let secret_input = &data.preferences.auth.lastfm_api_secret_input;

                        if key_input.is_empty() || secret_input.is_empty() {
                            data.preferences.lastfm_auth_result =
                                Some("API Key and Secret required.".to_string());
                        } else {
                            ctx.submit_command(Authenticate::LASTFM_REQUEST);
                        }
                    },
                ))
                .with_spacer(theme::grid(1.0))
                .with_child(Button::new("Request API Key").on_click(|_, _, _| {
                    open::that("https://www.last.fm/api/account/create").ok();
                })),
        )
        .with_spacer(theme::grid(1.0))
        // Last.fm Status label
        .with_child(ViewSwitcher::new(
            |data: &AppState, _| {
                data.preferences
                    .lastfm_auth_result
                    .clone()
                    .unwrap_or_default()
            },
            |msg: &String, _, _| {
                // Only show label if there's an error or connecting message
                if msg.is_empty() || msg.starts_with("Success") {
                    SizedBox::empty().boxed()
                } else {
                    Label::new(msg.clone())
                        .with_text_color(if msg.starts_with("Connect") {
                            druid::Color::GRAY
                        } else {
                            druid::Color::RED
                        })
                        .boxed()
                }
            },
        ))
}

/// Shortened Client ID for display, e.g. `1a2b…9f0e`.
fn masked_client_id(id: &str) -> String {
    if id.len() > 8 {
        format!("{}…{}", &id[..4], &id[id.len() - 4..])
    } else {
        id.to_string()
    }
}

/// Explains the Spotify Developer app requirement, shows the redirect URI
/// and takes the user's Client ID.
fn client_id_setup_widget() -> impl Widget<AppState> {
    let client_id_input = AppState::preferences
        .then(Preferences::auth)
        .then(Authentication::client_id_input);

    let redirect_uri_row = Flex::row()
        .cross_axis_alignment(CrossAxisAlignment::Center)
        .with_child(
            Label::new(oauth::REDIRECT_URI)
                .with_font(theme::UI_FONT_MONO)
                .padding(theme::grid(1.0))
                .background(theme::BACKGROUND_DARK)
                .rounded(theme::BUTTON_BORDER_RADIUS),
        )
        .with_spacer(theme::grid(1.0))
        .with_child(
            Button::dynamic(|data: &AppState, _| {
                if data.preferences.auth.uri_copied {
                    "Copied".to_string()
                } else {
                    "Copy".to_string()
                }
            })
            .on_click(|ctx, data: &mut AppState, _| {
                ctx.submit_command(cmd::COPY.with(oauth::REDIRECT_URI.to_string()));
                data.preferences.auth.uri_copied = true;
            }),
        );

    Flex::column()
        .cross_axis_alignment(CrossAxisAlignment::Start)
        .with_child(Label::new("Your Spotify Developer app").with_font(theme::UI_FONT_MEDIUM))
        .with_spacer(theme::grid(1.0))
        .with_child(
            Label::new(
                "Rustify needs Spotify Premium and your own free Spotify Developer app. \
                 Search, library and playlists go through your app's Client ID, so you get \
                 your own rate limits instead of sharing one with everyone.",
            )
            .with_text_color(theme::PLACEHOLDER_COLOR)
            .with_line_break_mode(LineBreaking::WordWrap),
        )
        .with_spacer(theme::grid(1.5))
        .with_child(
            Label::new(
                "1. Open the Developer Dashboard and click \u{201c}Create app\u{201d}.\n\
                 2. Add the redirect URI below, exactly as shown.\n\
                 3. Under the APIs used, tick \u{201c}Web API\u{201d}, then save.\n\
                 4. Copy the Client ID from the app's Settings and paste it here.",
            )
            .with_line_break_mode(LineBreaking::WordWrap),
        )
        .with_spacer(theme::grid(1.0))
        .with_child(
            Label::new(
                "Anyone else who uses your app must be added under User Management in the \
                 dashboard.",
            )
            .with_text_color(theme::PLACEHOLDER_COLOR)
            .with_line_break_mode(LineBreaking::WordWrap),
        )
        .with_spacer(theme::grid(1.5))
        .with_child(
            Button::new("Open Developer Dashboard").on_click(|ctx, _, _| {
                ctx.submit_command(cmd::GO_TO_URL.with(oauth::DEVELOPER_DASHBOARD_URL.to_string()));
            }),
        )
        .with_spacer(theme::grid(2.0))
        .with_child(Label::new("Redirect URI"))
        .with_spacer(theme::grid(0.5))
        .with_child(redirect_uri_row)
        .with_spacer(theme::grid(2.0))
        .with_child(Label::new("Client ID"))
        .with_spacer(theme::grid(0.5))
        .with_child(
            TextBox::new()
                .with_placeholder("Paste your Client ID here")
                .with_font(theme::UI_FONT_MONO)
                .fix_width(theme::grid(40.0))
                .lens(client_id_input),
        )
        .with_spacer(theme::grid(0.5))
        .with_child(ViewSwitcher::new(
            |data: &AppState, _| {
                let input = data.preferences.auth.client_id_input.trim().to_string();
                (input, data.config.webapi_client_id.clone())
            },
            |(input, saved), _, _| {
                let (text, color) = if input.is_empty() {
                    (
                        "The Client ID is 32 letters and numbers.".to_string(),
                        theme::PLACEHOLDER_COLOR,
                    )
                } else if !oauth::is_valid_client_id(input) {
                    (
                        "That doesn't look like a Client ID (expected 32 letters and numbers)."
                            .to_string(),
                        theme::RED,
                    )
                } else if saved.as_deref() == Some(input.as_str()) {
                    (
                        format!("Saved Client ID {}.", masked_client_id(input)),
                        theme::PLACEHOLDER_COLOR,
                    )
                } else {
                    (
                        "Looks right. Spotify checks it when you log in.".to_string(),
                        theme::PLACEHOLDER_COLOR,
                    )
                };
                Label::new(text)
                    .with_text_size(theme::TEXT_SIZE_SMALL)
                    .with_text_color(color)
                    .with_line_break_mode(LineBreaking::WordWrap)
                    .boxed()
            },
        ))
}

fn client_id_input_is_valid(data: &AppState) -> bool {
    oauth::is_valid_client_id(data.preferences.auth.client_id_input.trim())
}

fn login_buttons_widget(tab: AccountTab) -> impl Widget<AppState> {
    ViewSwitcher::new(
        |data: &AppState, _| data.config.has_credentials(),
        move |is_logged_in, _, _| {
            if !*is_logged_in {
                return Button::new("Log in with Spotify")
                    .on_click(|ctx, _, _| ctx.submit_command(Authenticate::SPOTIFY_REQUEST))
                    .disabled_if(|data: &AppState, _| !client_id_input_is_valid(data))
                    .boxed();
            }
            let reauthorize = match tab {
                AccountTab::FirstSetup => "Re-authorize Web API",
                AccountTab::InPreferences => "Save & Re-authorize",
            };
            Flex::row()
                .with_child(
                    Button::new(reauthorize)
                        .on_click(|ctx, _, _| ctx.submit_command(Authenticate::WEBAPI_REQUEST))
                        .disabled_if(|data: &AppState, _| !client_id_input_is_valid(data)),
                )
                .with_spacer(theme::grid(1.0))
                .with_child(
                    Button::new("Log Out")
                        .on_left_click(|ctx, _, _, _| ctx.submit_command(cmd::LOG_OUT)),
                )
                .boxed()
        },
    )
}

fn login_status_widget() -> impl Widget<AppState> {
    Async::new(
        || {
            Flex::row()
                .cross_axis_alignment(CrossAxisAlignment::Center)
                .with_flex_child(
                    Label::new("Waiting for Spotify in your browser\u{2026}")
                        .with_text_size(theme::TEXT_SIZE_SMALL)
                        .with_line_break_mode(LineBreaking::WordWrap),
                    1.0,
                )
                .with_spacer(theme::grid(1.0))
                .with_child(
                    Button::new("Cancel")
                        .on_click(|ctx, _, _| ctx.submit_command(Authenticate::CANCEL_REQUEST)),
                )
        },
        || {
            Label::dynamic(|msg: &String, _| msg.to_owned())
                .with_text_size(theme::TEXT_SIZE_SMALL)
                .with_line_break_mode(LineBreaking::WordWrap)
        },
        || {
            Label::dynamic(|err: &String, _| err.to_owned())
                .with_text_size(theme::TEXT_SIZE_SMALL)
                .with_text_color(theme::RED)
                .with_line_break_mode(LineBreaking::WordWrap)
        },
    )
    .lens(
        AppState::preferences
            .then(Preferences::auth)
            .then(Authentication::result),
    )
}

pub struct Authenticate {
    tab: AccountTab,
    spotify_thread: Option<JoinHandle<()>>,
    lastfm_thread: Option<JoinHandle<()>>,
}

impl Authenticate {
    fn new(tab: AccountTab) -> Self {
        Self {
            tab,
            spotify_thread: None,
            lastfm_thread: None,
        }
    }

    // Helper function to spawn authentication threads
    fn spawn_auth_thread<T: Send + 'static>(
        ctx: &mut EventCtx,
        auth_logic: impl FnOnce() -> Result<T, String> + Send + 'static,
        response_selector: Selector<Result<T, String>>,
        existing_handle: Option<JoinHandle<()>>,
    ) -> Option<JoinHandle<()>> {
        // Clean up previous thread if any
        if let Some(_handle) = existing_handle {
            // Consider if joining is necessary/desirable
        }

        let window_id = ctx.window_id();
        let event_sink = ctx.get_external_handle();

        let thread = thread::spawn(move || {
            let result = auth_logic();
            event_sink
                .submit_command(response_selector, result, window_id)
                .unwrap();
        });
        Some(thread)
    }

    /// Log in with Spotify. With `full_login`, this runs two OAuth flows in
    /// the browser:
    /// 1. Web API (the user's own Client ID), verified with a test call, so
    ///    a wrong Client ID or app setting fails before anything is saved.
    /// 2. Playback session (Spotify's desktop client ID).
    ///
    /// Without `full_login` only step 1 runs, to re-authorize the Web API or
    /// switch to another Client ID while staying logged in.
    fn start_spotify_auth(&mut self, ctx: &mut EventCtx, data: &mut AppState, full_login: bool) {
        if data.preferences.auth.result.is_deferred(&()) {
            return; // A login is already waiting for the browser.
        }
        let client_id = data.preferences.auth.client_id_input.trim().to_string();
        if !oauth::is_valid_client_id(&client_id) {
            data.preferences.auth.result.reject(
                (),
                "Enter your Spotify Developer Client ID first (32 letters and numbers)."
                    .to_string(),
            );
            return;
        }

        data.preferences.auth.result.defer_default();
        let config = data.preferences.auth.session_config();

        self.spotify_thread = Authenticate::spawn_auth_thread(
            ctx,
            move || {
                // Step 1: Web API OAuth with the user's Client ID.
                let (webapi_auth_url, webapi_pkce_verifier) =
                    oauth::generate_webapi_auth_url(&client_id);
                open::that(&webapi_auth_url)
                    .map_err(|e| format!("Failed to open the browser: {e}"))?;
                let webapi_token =
                    oauth::get_authcode_listener(oauth::redirect_socket_addr(), LOGIN_TIMEOUT)
                        .and_then(|code| {
                            oauth::exchange_webapi_code_for_token(
                                &client_id,
                                code,
                                webapi_pkce_verifier,
                            )
                        })
                        .map_err(|e| e.to_string())?;
                let profile = crate::webapi::WebApi::global()
                    .verify_access_token(&webapi_token.access_token)
                    .map_err(|e| e.to_string())?;
                log::info!("Web API Client ID verified");

                if !full_login {
                    return Ok(AuthOutcome {
                        credentials: None,
                        webapi_token,
                        client_id,
                        display_name: profile.display_name.to_string(),
                    });
                }

                // Step 2: playback session OAuth with Spotify's client ID.
                let (auth_url, pkce_verifier) = oauth::generate_session_auth_url();
                open::that(&auth_url).map_err(|e| format!("Failed to open the browser: {e}"))?;
                let code =
                    oauth::get_authcode_listener(oauth::redirect_socket_addr(), LOGIN_TIMEOUT)
                        .map_err(|e| e.to_string())?;
                let token = oauth::exchange_session_code_for_token(code, pkce_verifier)
                    .map_err(|e| e.to_string())?;

                let mut retries = 3;
                let credentials = loop {
                    match Authentication::authenticate_and_get_credentials(SessionConfig {
                        login_creds: Credentials::from_access_token(token.clone()),
                        ..config.clone()
                    }) {
                        Ok(creds) => break creds,
                        Err(e) if retries > 1 => {
                            log::warn!("authentication failed, retrying: {e:?}");
                            retries -= 1;
                        }
                        Err(e) => return Err(format!("Playback login failed: {e}")),
                    }
                };

                Ok(AuthOutcome {
                    credentials: Some(credentials),
                    webapi_token,
                    client_id,
                    display_name: profile.display_name.to_string(),
                })
            },
            Self::SPOTIFY_RESPONSE,
            self.spotify_thread.take(),
        );
    }
}

/// How long to wait for the browser to redirect back after each login step.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(180);

/// Result of a successful login.
#[derive(Clone)]
pub struct AuthOutcome {
    /// Playback session credentials; `None` when only the Web API was
    /// re-authorized.
    credentials: Option<Credentials>,
    webapi_token: WebApiToken,
    client_id: String,
    display_name: String,
}

impl Authenticate {
    /// Full login: Web API, then playback session.
    pub const SPOTIFY_REQUEST: Selector =
        Selector::new("app.preferences.spotify.authenticate-request");
    /// Re-authorize the Web API only, e.g. after changing the Client ID.
    pub const WEBAPI_REQUEST: Selector =
        Selector::new("app.preferences.spotify.webapi-authenticate-request");
    /// Stop waiting for the browser.
    pub const CANCEL_REQUEST: Selector =
        Selector::new("app.preferences.spotify.authenticate-cancel");
    pub const SPOTIFY_RESPONSE: Selector<Result<AuthOutcome, String>> =
        Selector::new("app.preferences.spotify.authenticate-response");

    // Selector for initializing fields
    pub const INITIALIZE_FIELDS: Selector = Selector::new("app.preferences.initialize-fields");

    // Last.fm selectors
    pub const LASTFM_REQUEST: Selector =
        Selector::new("app.preferences.lastfm.authenticate-request");
    pub const LASTFM_RESPONSE: Selector<Result<String, String>> =
        Selector::new("app.preferences.lastfm.authenticate-response");
}

impl<W: Widget<AppState>> Controller<AppState, W> for Authenticate {
    fn event(
        &mut self,
        child: &mut W,
        ctx: &mut EventCtx,
        event: &Event,
        data: &mut AppState,
        env: &Env,
    ) {
        match event {
            Event::Command(cmd) if cmd.is(Self::SPOTIFY_REQUEST) => {
                self.start_spotify_auth(ctx, data, true);
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(Self::WEBAPI_REQUEST) => {
                self.start_spotify_auth(ctx, data, false);
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(Self::CANCEL_REQUEST) => {
                // The auth thread then fails with `OAuthCancelled`.
                oauth::cancel_callback_listener();
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(Self::INITIALIZE_FIELDS) => {
                data.preferences.auth.client_id_input =
                    data.config.webapi_client_id.clone().unwrap_or_default();
                data.preferences.auth.lastfm_api_key_input =
                    data.config.lastfm_api_key.clone().unwrap_or_default();
                data.preferences.auth.lastfm_api_secret_input =
                    data.config.lastfm_api_secret.clone().unwrap_or_default();
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::LOG_OUT) => {
                data.config.clear_credentials();
                data.config.clear_webapi_token();
                crate::webapi::WebApi::global().set_webapi_credentials(None, None);
                data.config.save();
                data.session.shutdown();
                ctx.submit_command(cmd::CLOSE_ALL_WINDOWS);
                ctx.submit_command(cmd::SHOW_ACCOUNT_SETUP);
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(Self::LASTFM_REQUEST) => {
                // Use the temporary input fields from preferences state.
                let api_key = data.preferences.auth.lastfm_api_key_input.clone();
                let api_secret = data.preferences.auth.lastfm_api_secret_input.clone();

                if api_key.is_empty() || api_secret.is_empty() {
                    data.preferences.lastfm_auth_result =
                        Some("API Key and Secret required.".to_string());
                    ctx.set_handled();
                    return;
                }

                data.preferences.lastfm_auth_result = Some("Connecting...".to_string());
                let port = 8889;
                let callback_url = format!("http://127.0.0.1:{port}/lastfm_callback");
                let socket_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), port);

                match lastfm::generate_lastfm_auth_url(&api_key, &callback_url) {
                    Ok(auth_url) => {
                        self.lastfm_thread = Authenticate::spawn_auth_thread(
                            ctx,
                            move || {
                                let token = lastfm::get_lastfm_token_listener(
                                    socket_addr,
                                    Duration::from_secs(300),
                                )
                                .map_err(|e| e.to_string())?;
                                log::info!("received Last.fm token, exchanging...");
                                lastfm::exchange_token_for_session(&api_key, &api_secret, &token)
                                    .map_err(|e| format!("Token exchange failed: {e}"))
                            },
                            Self::LASTFM_RESPONSE,
                            self.lastfm_thread.take(),
                        );

                        if open::that(&auth_url).is_err() {
                            data.preferences.lastfm_auth_result =
                                Some("Failed to open browser.".to_string());
                            // No promise to reject here, just update the status message
                        }
                    }
                    Err(e) => {
                        data.preferences.lastfm_auth_result =
                            Some(format!("Failed to create auth URL: {e}"));
                    }
                }
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(Self::SPOTIFY_RESPONSE) => {
                let result = cmd.get_unchecked(Self::SPOTIFY_RESPONSE);
                match result {
                    Ok(outcome) => {
                        if let Some(credentials) = &outcome.credentials {
                            data.session.update_config(SessionConfig {
                                login_creds: credentials.clone(),
                                proxy_url: Config::proxy(),
                            });
                            data.config.store_credentials(credentials.clone());
                        }
                        // Only now, after Spotify accepted it, save the
                        // Client ID together with its token.
                        data.config.webapi_client_id = Some(outcome.client_id.clone());
                        data.config.store_webapi_token(outcome.webapi_token.clone());
                        crate::webapi::WebApi::global().set_webapi_credentials(
                            Some(outcome.client_id.clone()),
                            Some(outcome.webapi_token.clone()),
                        );
                        data.config.save();
                        data.preferences.auth.result.resolve(
                            (),
                            format!(
                                "Connected as {} with Client ID {}.",
                                outcome.display_name,
                                masked_client_id(&outcome.client_id)
                            ),
                        );
                        if matches!(self.tab, AccountTab::FirstSetup)
                            && data.config.has_credentials()
                        {
                            ctx.submit_command(cmd::CLOSE_ALL_WINDOWS);
                            ctx.submit_command(cmd::SHOW_MAIN);
                        }
                    }
                    Err(err) => {
                        data.preferences.auth.result.reject((), err.clone());
                    }
                }
                self.spotify_thread.take();
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(Self::LASTFM_RESPONSE) => {
                let result = cmd.get_unchecked(Self::LASTFM_RESPONSE);
                match result {
                    Ok(session_key) => {
                        // On success, store the validated key/secret in config and save.
                        data.config.lastfm_api_key =
                            Some(data.preferences.auth.lastfm_api_key_input.clone());
                        data.config.lastfm_api_secret =
                            Some(data.preferences.auth.lastfm_api_secret_input.clone());
                        data.config.lastfm_session_key = Some(session_key.clone());
                        data.config.save();

                        log::info!("Last.fm session key stored successfully.");

                        data.preferences.lastfm_auth_result =
                            Some("Success! Last.fm connected.".to_string());
                    }
                    Err(err) => {
                        data.preferences.lastfm_auth_result = Some(err.clone());
                    }
                }
                self.lastfm_thread.take();
                ctx.set_handled();
            }
            _ => {
                child.event(ctx, event, data, env);
            }
        }
    }

    fn lifecycle(
        &mut self,
        child: &mut W,
        ctx: &mut LifeCycleCtx,
        event: &LifeCycle,
        data: &AppState,
        env: &Env,
    ) {
        if let LifeCycle::WidgetAdded = event {
            ctx.submit_command(Self::INITIALIZE_FIELDS);
        }
        child.lifecycle(ctx, event, data, env);
    }
}

fn cache_tab_widget() -> impl Widget<AppState> {
    let mut col = Flex::column().cross_axis_alignment(CrossAxisAlignment::Start);

    col = col
        .with_child(Label::new("Location").with_font(theme::UI_FONT_MEDIUM))
        .with_spacer(theme::grid(2.0))
        .with_child(
            Label::dynamic(|_, _| {
                Config::cache_dir()
                    .map(|path| path.to_string_lossy().to_string())
                    .unwrap_or_else(|| "None".to_string())
            })
            .with_line_break_mode(LineBreaking::WordWrap),
        );

    col = col.with_spacer(theme::grid(3.0));

    col = col
        .with_child(Label::new("Size").with_font(theme::UI_FONT_MEDIUM))
        .with_spacer(theme::grid(2.0))
        .with_child(Label::dynamic(
            |preferences: &Preferences, _| match preferences.cache_size {
                Promise::Empty | Promise::Rejected { .. } => "Unknown".to_string(),
                Promise::Deferred { .. } => "Computing...".to_string(),
                Promise::Resolved { val: 0, .. } => "Empty".to_string(),
                Promise::Resolved { val, .. } => {
                    format!("{:.2} MB", val as f64 / 1e6_f64)
                }
            },
        ));

    // Clear cache button
    col = col
        .with_spacer(theme::grid(2.0))
        .with_child(Button::new("Clear Cache").on_left_click(|ctx, _, _, _| {
            ctx.submit_command(CLEAR_CACHE);
        }));

    col.controller(CacheController::new())
        .lens(AppState::preferences)
}

const RUSTIFY_URL: &str = "https://github.com/stranger1200/Rustify";
const PSST_URL: &str = "https://github.com/jpochyla/psst";
const LINK_COLOR: Color = Color::rgb8(138, 180, 248);

fn about_tab_widget() -> impl Widget<AppState> {
    // Project Info
    let project_url = Flex::row()
        .with_child(Label::new("Project:   "))
        .with_child(
            Label::new(RUSTIFY_URL)
                .with_text_color(LINK_COLOR)
                .on_left_click(|_, _, _, _| {
                    open::that(RUSTIFY_URL).ok();
                }),
        );

    let based_on = Flex::column()
        .cross_axis_alignment(CrossAxisAlignment::Start)
        .with_child(Label::new(
            "Based on Psst by Jan Pochyla and contributors (MIT)",
        ))
        .with_child(
            Label::new(PSST_URL)
                .with_text_color(LINK_COLOR)
                .on_left_click(|_, _, _, _| {
                    open::that(PSST_URL).ok();
                }),
        );

    // Build Info
    let commit_hash = Flex::row()
        .with_child(Label::new("Commit Hash:   "))
        .with_child(
            Label::new(rustify_core::GIT_VERSION).with_text_color(theme::DISABLED_TEXT_COLOR),
        );

    let build_time = Flex::row()
        .with_child(Label::new("Build time:   "))
        .with_child(
            Label::new(rustify_core::BUILD_TIME).with_text_color(theme::DISABLED_TEXT_COLOR),
        );

    let remote_url = Flex::row().with_child(Label::new("Source:   ")).with_child(
        Label::new(rustify_core::REMOTE_URL)
            .with_text_color(LINK_COLOR)
            .on_left_click(|_, _, _, _| {
                open::that(rustify_core::REMOTE_URL).ok();
            }),
    );

    Flex::column()
        .cross_axis_alignment(CrossAxisAlignment::Start)
        .must_fill_main_axis(true)
        .with_child(Label::new("Rustify").with_font(theme::UI_FONT_MEDIUM))
        .with_spacer(theme::grid(2.0))
        .with_child(Label::new("Fast and native unofficial Spotify client."))
        .with_child(project_url)
        .with_spacer(theme::grid(1.0))
        .with_child(based_on)
        .with_spacer(theme::grid(3.0))
        .with_child(Label::new("Build Info").with_font(theme::UI_FONT_MEDIUM))
        .with_spacer(theme::grid(2.0))
        .with_child(commit_hash)
        .with_child(build_time)
        .with_child(remote_url)
}
