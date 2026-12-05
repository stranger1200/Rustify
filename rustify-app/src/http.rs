//! HTTP client for GPUI's image loader.
//!
//! GPUI starts with a null client, so `img("https://...")` fails until one is
//! installed with `Application::with_http_client`. This wraps Zed's reqwest
//! client and counts requests, so the self-test can tell whether images are
//! fetched again after scrolling away and back.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use futures::future::BoxFuture;
use gpui::http_client::{AsyncBody, HttpClient, Request, Response, Url, http::HeaderValue};

/// Request counters shared with the self-test.
#[derive(Default)]
pub struct HttpStats {
    /// Requests sent.
    pub sent: AtomicUsize,
    /// Responses whose headers arrived (the body is read after this).
    pub responded: AtomicUsize,
}

/// Delegates to the wrapped client and counts every request it sends.
pub struct CountingHttpClient {
    inner: Arc<dyn HttpClient>,
    stats: Arc<HttpStats>,
    log: bool,
}

impl CountingHttpClient {
    pub fn new(inner: Arc<dyn HttpClient>, log: bool) -> (Self, Arc<HttpStats>) {
        let stats = Arc::new(HttpStats::default());
        let client = Self {
            inner,
            stats: stats.clone(),
            log,
        };
        (client, stats)
    }
}

/// Downloads the home page covers once one at a time, then all at once, and
/// prints how long each took (headers and full body).
pub fn probe(client: &CountingHttpClient) {
    use futures::{AsyncReadExt as _, executor::block_on, future::join_all};
    let urls: Vec<String> = (0..crate::covers::CARD_COUNT)
        .map(|i| {
            let (hash, ..) = crate::covers::ALBUMS[i % crate::covers::ALBUMS.len()];
            crate::covers::cover_url(crate::covers::COVER_300, hash)
        })
        .collect();
    let fetch = |url: String| {
        let response = client.get(&url, AsyncBody::empty(), true);
        async move {
            let start = std::time::Instant::now();
            let mut response = response.await.expect("request");
            let headers = start.elapsed().as_millis();
            let mut body = Vec::new();
            response
                .body_mut()
                .read_to_end(&mut body)
                .await
                .expect("body");
            (headers, start.elapsed().as_millis(), body.len())
        }
    };
    let start = std::time::Instant::now();
    for url in urls.iter().take(3) {
        let (h, t, n) = block_on(fetch(url.clone()));
        eprintln!("probe sequential: headers {h} ms, total {t} ms, {n} bytes");
    }
    eprintln!("probe: 3 sequential in {} ms", start.elapsed().as_millis());
    let start = std::time::Instant::now();
    let results = block_on(join_all(urls.into_iter().map(fetch)));
    let mut totals: Vec<u128> = results.iter().map(|r| r.1).collect();
    totals.sort();
    eprintln!(
        "probe: {} concurrent in {} ms (per request median {} ms, max {} ms)",
        totals.len(),
        start.elapsed().as_millis(),
        totals[totals.len() / 2],
        totals[totals.len() - 1]
    );
}

/// The concurrent half of [`probe`], as a future for GPUI's executor.
pub async fn probe_async(client: Arc<dyn HttpClient>) {
    use futures::{AsyncReadExt as _, future::join_all};
    let start = std::time::Instant::now();
    let fetches = (0..crate::covers::CARD_COUNT).map(|i| {
        let (hash, ..) = crate::covers::ALBUMS[i % crate::covers::ALBUMS.len()];
        let url = crate::covers::cover_url(crate::covers::COVER_640, hash);
        let response = client.get(&url, AsyncBody::empty(), true);
        async move {
            let mut response = response.await.expect("request");
            let mut body = Vec::new();
            response
                .body_mut()
                .read_to_end(&mut body)
                .await
                .expect("body");
            start.elapsed().as_millis()
        }
    });
    let mut totals = join_all(fetches).await;
    totals.sort();
    eprintln!(
        "probe (gpui background executor): {} concurrent 640px in {} ms (median done at {} ms)",
        totals.len(),
        start.elapsed().as_millis(),
        totals[totals.len() / 2]
    );
}

impl HttpClient for CountingHttpClient {
    fn user_agent(&self) -> Option<&HeaderValue> {
        self.inner.user_agent()
    }

    fn proxy(&self) -> Option<&Url> {
        self.inner.proxy()
    }

    fn send(
        &self,
        req: Request<AsyncBody>,
    ) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
        let n = self.stats.sent.fetch_add(1, Ordering::Relaxed) + 1;
        if self.log {
            eprintln!("http #{n}: GET {}", req.uri());
        }
        let response = self.inner.send(req);
        let stats = self.stats.clone();
        let log = self.log;
        let sent_at = std::time::Instant::now();
        Box::pin(async move {
            let response = response.await;
            let done = stats.responded.fetch_add(1, Ordering::Relaxed) + 1;
            if log {
                eprintln!(
                    "http #{n}: response after {} ms ({done} responded so far)",
                    sent_at.elapsed().as_millis()
                );
            }
            response
        })
    }
}
