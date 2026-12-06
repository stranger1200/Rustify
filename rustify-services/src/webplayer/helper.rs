//! The web player helper process (`rustify --web-player`), started through
//! [`run_if_requested`].
//!
//! Hosts Spotify's Web Playback SDK (`player.html`) in an embedded web view
//! and bridges it to Rustify over the JSON-lines protocol in `protocol`:
//! stdin carries [`ToHelper`](super::protocol::ToHelper) lines, stdout carries
//! [`FromHelper`](super::protocol::FromHelper) lines and nothing else. Logs go
//! to stderr.
//!
//! The page is served from `http://127.0.0.1:<random port>/` because the
//! SDK's DRM (EME) needs a secure context. On macOS WebKit only plays audio
//! for a web view whose window is on screen, so the window is ordered front
//! but fully transparent, click-through and kept out of the Dock, the window
//! cycle and Mission Control.
//!
//! Only macOS (WKWebView) and Windows (WebView2) are supported. Elsewhere
//! [`run`] returns an error.

/// The page hosting the SDK. `__RUSTIFY_DEVICE_NAME__` is replaced with the
/// device name when it is served.
#[cfg_attr(
    not(all(
        feature = "web-player",
        any(target_os = "macos", target_os = "windows")
    )),
    allow(dead_code)
)]
const PLAYER_HTML: &str = include_str!("player.html");

/// Run the helper until Rustify sends `shutdown` or closes our stdin. Returns
/// only on failure to start; a normal shutdown exits the process.
#[cfg(all(
    feature = "web-player",
    any(target_os = "macos", target_os = "windows")
))]
pub fn run() -> Result<(), String> {
    imp::run()
}

#[cfg(not(all(
    feature = "web-player",
    any(target_os = "macos", target_os = "windows")
)))]
pub fn run() -> Result<(), String> {
    Err("web player helper is not supported on this platform".into())
}

/// Run as the web player helper if this process was started as one, that is
/// with [`HELPER_FLAG`](super::protocol::HELPER_FLAG) on the command line, and
/// return otherwise.
///
/// When the flag is there this never returns: the process exits with 0 when
/// the helper shuts down normally, or logs the error and exits with 1. The
/// web player backend starts the helper as the current executable with that
/// flag, so every app that uses the backend must call this first thing in
/// `main`, after setting up logging (to stderr) and before anything else: the
/// helper's stdout is the protocol channel, so nothing else may write to it.
pub fn run_if_requested() {
    if !std::env::args().any(|arg| arg == super::protocol::HELPER_FLAG) {
        return;
    }
    if let Err(err) = run() {
        log::error!("web player: {err}");
        std::process::exit(1);
    }
    std::process::exit(0);
}

#[cfg(all(
    feature = "web-player",
    any(target_os = "macos", target_os = "windows")
))]
mod imp {
    use std::{
        collections::VecDeque,
        io::{self, BufRead, BufReader, Read, Write},
        net::{TcpListener, TcpStream},
        thread,
        time::Duration,
    };

    use winit::{
        application::ApplicationHandler,
        dpi::{LogicalPosition, LogicalSize},
        event::WindowEvent,
        event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy},
        window::{Window, WindowId, WindowLevel},
    };
    use wry::{PageLoadEvent, Rect, WebView, WebViewBuilder};

    use super::PLAYER_HTML;
    use crate::webplayer::protocol::{self, FromHelper, ToHelper, DEVICE_NAME};

    /// Size of the (invisible) window, in logical pixels.
    const WINDOW_SIZE: f64 = 2.0;
    /// How long the SDK gets to disconnect before the process exits.
    const DISCONNECT_GRACE: Duration = Duration::from_millis(700);
    /// Hard limit for exiting after shutdown, in case the event loop is stuck.
    const EXIT_DEADLINE: Duration = Duration::from_secs(2);

    #[cfg(target_os = "macos")]
    const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.0 Safari/605.1.15";

    #[derive(Debug)]
    enum UserEvent {
        /// A decoded line from stdin.
        Command(ToHelper),
        /// stdin reached EOF or failed: the parent is gone.
        StdinClosed,
        /// The page finished loading; scripts can now be evaluated.
        PageLoaded,
        /// The disconnect grace period is over.
        Exit,
        /// The app became the active app (macOS).
        #[cfg(target_os = "macos")]
        BecameActive,
    }

    pub fn run() -> Result<(), String> {
        let port = serve_page().map_err(|err| format!("failed to start page server: {err}"))?;

        #[cfg(target_os = "macos")]
        let _activity = macos::prevent_app_nap();

        let mut builder = EventLoop::<UserEvent>::with_user_event();
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
            builder
                .with_activation_policy(ActivationPolicy::Accessory)
                .with_activate_ignoring_other_apps(false)
                .with_default_menu(false);
        }
        let event_loop = builder
            .build()
            .map_err(|err| format!("failed to create event loop: {err}"))?;

        spawn_stdin_reader(event_loop.create_proxy());

        #[cfg(target_os = "macos")]
        let _observer = {
            let proxy = event_loop.create_proxy();
            macos::on_became_active(move || {
                let _ = proxy.send_event(UserEvent::BecameActive);
            })
        };

        let mut app = Helper {
            proxy: event_loop.create_proxy(),
            url: format!("http://127.0.0.1:{port}/"),
            window: None,
            webview: None,
            page_loaded: false,
            token: None,
            queue: VecDeque::new(),
            shutting_down: false,
            error: None,
            #[cfg(target_os = "macos")]
            previous_app: macos::frontmost_app(),
        };
        event_loop
            .run_app(&mut app)
            .map_err(|err| format!("event loop failed: {err}"))?;
        match app.error {
            Some(err) => Err(err),
            None => std::process::exit(0),
        }
    }

    struct Helper {
        proxy: EventLoopProxy<UserEvent>,
        url: String,
        window: Option<Window>,
        webview: Option<WebView>,
        page_loaded: bool,
        /// The latest token, delivered again if the page reloads.
        token: Option<ToHelper>,
        /// Commands other than tokens received before the page loaded.
        queue: VecDeque<ToHelper>,
        shutting_down: bool,
        error: Option<String>,
        /// The app to hand the focus back to.
        #[cfg(target_os = "macos")]
        previous_app: Option<objc2::rc::Retained<objc2_app_kit::NSRunningApplication>>,
    }

    impl Helper {
        fn create(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
            let attrs = Window::default_attributes()
                .with_title("Rustify web player")
                .with_decorations(false)
                .with_transparent(true)
                .with_resizable(false)
                .with_active(false)
                .with_visible(false)
                .with_window_level(WindowLevel::AlwaysOnTop)
                .with_inner_size(LogicalSize::new(WINDOW_SIZE, WINDOW_SIZE))
                .with_position(LogicalPosition::new(0.0, 0.0));
            #[cfg(target_os = "macos")]
            let attrs = {
                use winit::platform::macos::WindowAttributesExtMacOS;
                attrs.with_has_shadow(false)
            };
            #[cfg(target_os = "windows")]
            let attrs = {
                use winit::platform::windows::WindowAttributesExtWindows;
                attrs.with_skip_taskbar(true).with_undecorated_shadow(false)
            };
            let window = event_loop
                .create_window(attrs)
                .map_err(|err| format!("failed to create window: {err}"))?;
            if let Err(err) = window.set_cursor_hittest(false) {
                log::warn!("web player: cannot make the window click-through: {err}");
            }

            let proxy = self.proxy.clone();
            let builder = WebViewBuilder::new()
                .with_url(&self.url)
                .with_autoplay(true)
                .with_transparent(true)
                .with_bounds(Rect {
                    position: wry::dpi::LogicalPosition::new(0.0, 0.0).into(),
                    size: wry::dpi::LogicalSize::new(WINDOW_SIZE, WINDOW_SIZE).into(),
                })
                .with_devtools(cfg!(debug_assertions))
                .with_ipc_handler(|request| forward_to_rustify(request.body()))
                .with_on_page_load_handler(move |event, _url| {
                    if let PageLoadEvent::Finished = event {
                        let _ = proxy.send_event(UserEvent::PageLoaded);
                    }
                });
            #[cfg(target_os = "macos")]
            let builder = builder
                .with_user_agent(USER_AGENT)
                .with_background_throttling(wry::BackgroundThrottlingPolicy::Disabled);
            // As a child, so the web view doesn't replace winit's content
            // view, which winit relies on (e.g. when the window loses focus).
            let webview = builder
                .build_as_child(&window)
                .map_err(|err| format!("failed to create web view: {err}"))?;

            #[cfg(target_os = "macos")]
            macos::make_invisible_but_on_screen(&window)?;
            #[cfg(target_os = "macos")]
            macos::give_up_focus(self.previous_app.as_deref());
            #[cfg(target_os = "windows")]
            window.set_visible(true);

            self.window = Some(window);
            self.webview = Some(webview);
            log::info!("web player: helper started, loading {}", self.url);
            Ok(())
        }

        fn handle(&mut self, msg: ToHelper) {
            match msg {
                ToHelper::Shutdown => self.shut_down(),
                ToHelper::Token { .. } => {
                    if self.page_loaded {
                        self.deliver(&msg);
                    }
                    self.token = Some(msg);
                }
                _ if self.page_loaded => self.deliver(&msg),
                _ => self.queue.push_back(msg),
            }
        }

        fn deliver(&self, msg: &ToHelper) {
            let Some(webview) = &self.webview else {
                return;
            };
            // Never log the script or the message: a token carries a secret.
            log::debug!("web player: delivering {}", message_type(msg));
            let script = format!("window.rustify.receive({})", protocol::encode(msg));
            if let Err(err) = webview.evaluate_script(&script) {
                log::error!("web player: failed to deliver {}: {err}", message_type(msg));
            }
        }

        fn shut_down(&mut self) {
            if self.shutting_down {
                return;
            }
            self.shutting_down = true;
            log::info!("web player: shutting down");
            if let (Some(webview), true) = (&self.webview, self.page_loaded) {
                let script = format!(
                    "window.rustify.receive({})",
                    protocol::encode(&ToHelper::Shutdown)
                );
                if let Err(err) = webview.evaluate_script(&script) {
                    log::warn!("web player: failed to disconnect the SDK player: {err}");
                }
            }
            let proxy = self.proxy.clone();
            thread::spawn(move || {
                thread::sleep(DISCONNECT_GRACE);
                let _ = proxy.send_event(UserEvent::Exit);
                thread::sleep(EXIT_DEADLINE - DISCONNECT_GRACE);
                log::warn!("web player: event loop did not exit in time, exiting");
                std::process::exit(0);
            });
        }
    }

    impl ApplicationHandler<UserEvent> for Helper {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            if self.window.is_some() {
                return;
            }
            if let Err(err) = self.create(event_loop) {
                self.error = Some(err);
                event_loop.exit();
            }
        }

        fn window_event(
            &mut self,
            _event_loop: &ActiveEventLoop,
            _id: WindowId,
            event: WindowEvent,
        ) {
            if let WindowEvent::CloseRequested = event {
                self.shut_down();
            }
        }

        fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: UserEvent) {
            match event {
                UserEvent::Command(msg) => self.handle(msg),
                UserEvent::StdinClosed => {
                    log::info!("web player: stdin closed");
                    self.shut_down();
                }
                UserEvent::PageLoaded => {
                    if self.page_loaded {
                        log::warn!("web player: page reloaded");
                    } else {
                        log::info!("web player: page loaded");
                    }
                    self.page_loaded = true;
                    if let Some(token) = &self.token {
                        self.deliver(token);
                    }
                    while let Some(msg) = self.queue.pop_front() {
                        self.deliver(&msg);
                    }
                }
                #[cfg(target_os = "macos")]
                UserEvent::BecameActive => {
                    // Not while the window is being set up: AppKit would send
                    // focus changes to winit's half-initialised view.
                    if self.webview.is_some() {
                        macos::give_up_focus(self.previous_app.as_deref());
                    }
                }
                UserEvent::Exit => {
                    // Exit right away; `run_app` does not reliably return on macOS.
                    std::process::exit(0);
                }
            }
        }
    }

    fn message_type(msg: &ToHelper) -> &'static str {
        match msg {
            ToHelper::Token { .. } => "token",
            ToHelper::Pause => "pause",
            ToHelper::Resume => "resume",
            ToHelper::NextTrack => "next_track",
            ToHelper::Seek { .. } => "seek",
            ToHelper::Volume { .. } => "volume",
            ToHelper::Shutdown => "shutdown",
        }
    }

    /// Validate a message from the page and pass it on to Rustify on stdout.
    fn forward_to_rustify(line: &str) {
        if let Err(err) = protocol::decode::<FromHelper>(line) {
            log::error!("web player: dropping invalid message from the page: {err}");
            return;
        }
        let mut stdout = io::stdout().lock();
        let written = stdout
            .write_all(line.trim().as_bytes())
            .and_then(|()| stdout.write_all(b"\n"))
            .and_then(|()| stdout.flush());
        if let Err(err) = written {
            // Rustify is gone; there is no one left to play for.
            log::error!("web player: cannot write to stdout: {err}");
            std::process::exit(1);
        }
    }

    fn spawn_stdin_reader(proxy: EventLoopProxy<UserEvent>) {
        thread::Builder::new()
            .name("web-player-stdin".into())
            .spawn(move || {
                for line in io::stdin().lock().lines() {
                    let line = match line {
                        Ok(line) => line,
                        Err(err) => {
                            log::error!("web player: failed to read stdin: {err}");
                            break;
                        }
                    };
                    if line.trim().is_empty() {
                        continue;
                    }
                    match protocol::decode::<ToHelper>(&line) {
                        Ok(msg) => {
                            if proxy.send_event(UserEvent::Command(msg)).is_err() {
                                return;
                            }
                        }
                        // The error may quote the line; don't log it.
                        Err(_) => log::error!("web player: dropping invalid command"),
                    }
                }
                let _ = proxy.send_event(UserEvent::StdinClosed);
            })
            .expect("failed to spawn stdin thread");
    }

    /// Serve the player page on a random local port. Returns the port.
    fn serve_page() -> io::Result<u16> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let page = PLAYER_HTML.replace(
            "\"__RUSTIFY_DEVICE_NAME__\"",
            &serde_json::to_string(DEVICE_NAME).expect("string always serializes"),
        );
        thread::Builder::new()
            .name("web-player-http".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    match stream {
                        Ok(stream) => {
                            if let Err(err) = respond(stream, &page) {
                                log::debug!("web player: http request failed: {err}");
                            }
                        }
                        Err(err) => log::warn!("web player: http accept failed: {err}"),
                    }
                }
            })?;
        Ok(port)
    }

    fn respond(stream: TcpStream, page: &str) -> io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut reader = BufReader::new(stream.try_clone()?.take(16 * 1024));
        let mut request_line = String::new();
        reader.read_line(&mut request_line)?;
        // Drain the headers.
        let mut header = String::new();
        loop {
            header.clear();
            if reader.read_line(&mut header)? == 0 || header == "\r\n" || header == "\n" {
                break;
            }
        }
        let mut parts = request_line.split_whitespace();
        let (method, path) = (parts.next(), parts.next());
        let (status, content_type, body) = match (method, path) {
            (Some("GET"), Some("/")) => ("200 OK", "text/html; charset=utf-8", page),
            _ => ("404 Not Found", "text/plain; charset=utf-8", "not found"),
        };
        let mut stream = stream;
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )?;
        stream.flush()
    }

    #[cfg(target_os = "macos")]
    mod macos {
        use block2::RcBlock;
        use objc2::{rc::Retained, runtime::ProtocolObject, MainThreadMarker};
        use objc2_app_kit::NSApplicationDidBecomeActiveNotification;
        use objc2_app_kit::{
            NSApplication, NSApplicationActivationOptions, NSRunningApplication, NSView,
            NSWindowCollectionBehavior, NSWorkspace,
        };

        use objc2_foundation::{
            NSActivityOptions, NSNotificationCenter, NSObjectProtocol, NSOperationQueue,
            NSProcessInfo, NSString,
        };
        use winit::{
            raw_window_handle::{HasWindowHandle, RawWindowHandle},
            window::Window,
        };

        /// Keep App Nap from throttling playback. The activity lasts as long
        /// as the returned token is alive.
        pub fn prevent_app_nap() -> Retained<ProtocolObject<dyn NSObjectProtocol>> {
            let reason = NSString::from_str("Playing audio");
            NSProcessInfo::processInfo().beginActivityWithOptions_reason(
                NSActivityOptions::UserInitiated | NSActivityOptions::IdleSystemSleepDisabled,
                &reason,
            )
        }

        /// Call `f` whenever the app becomes the active app. winit activates
        /// the app when it launches, which takes the focus from the app the
        /// user is in (usually Rustify itself); see [`give_up_focus`]. The
        /// observer lasts as long as the returned token is alive.
        pub fn on_became_active(
            f: impl Fn() + Send + 'static,
        ) -> Retained<ProtocolObject<dyn NSObjectProtocol>> {
            let block = RcBlock::new(move |_| f());
            // SAFETY: the block is `Send`, and runs on the main queue.
            unsafe {
                NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                    Some(NSApplicationDidBecomeActiveNotification),
                    None,
                    Some(&NSOperationQueue::mainQueue()),
                    &block,
                )
            }
        }

        /// The app that was in front when the helper started (usually
        /// Rustify itself), to hand the focus back to.
        pub fn frontmost_app() -> Option<Retained<NSRunningApplication>> {
            let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
            (app.processIdentifier() as u32 != std::process::id()).then_some(app)
        }

        /// Hand the focus back if we have it; the helper has nothing for the
        /// user to interact with.
        pub fn give_up_focus(previous: Option<&NSRunningApplication>) {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            let app = NSApplication::sharedApplication(mtm);
            if !app.isActive() {
                return;
            }
            log::debug!("web player: handing the focus back");
            match previous {
                Some(previous) => {
                    previous.activateWithOptions(NSApplicationActivationOptions::empty());
                }
                None => app.deactivate(),
            }
        }

        /// WebKit doesn't play media in a window that was never shown, so put
        /// the window on screen, but fully transparent and out of the way.
        pub fn make_invisible_but_on_screen(window: &Window) -> Result<(), String> {
            let _mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
            let handle = window
                .window_handle()
                .map_err(|err| format!("no window handle: {err}"))?;
            let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
                return Err("unexpected window handle".into());
            };
            // SAFETY: winit guarantees `ns_view` is a valid `NSView` for as
            // long as the window lives, and we are on the main thread.
            let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
            let ns_window = view.window().ok_or("view has no window")?;
            ns_window.setAlphaValue(0.0);
            ns_window.setHasShadow(false);
            ns_window.setIgnoresMouseEvents(true);
            ns_window.setCollectionBehavior(
                NSWindowCollectionBehavior::CanJoinAllSpaces
                    | NSWindowCollectionBehavior::Stationary
                    | NSWindowCollectionBehavior::IgnoresCycle,
            );
            ns_window.orderFrontRegardless();
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PLAYER_HTML;

    #[test]
    fn page_loads_sdk_and_sends_every_message_type() {
        assert!(PLAYER_HTML.contains("https://sdk.scdn.co/spotify-player.js"));
        assert!(PLAYER_HTML.contains("\"__RUSTIFY_DEVICE_NAME__\""));
        for ty in ["need_token", "ready", "not_ready", "state", "error"] {
            assert!(
                PLAYER_HTML.contains(&format!("type: \"{ty}\"")),
                "player.html never sends {ty}"
            );
        }
        for field in [
            "track_uri",
            "linked_from_uri",
            "position_ms",
            "duration_ms",
            "paused",
            "device_id",
            "kind",
            "message",
        ] {
            assert!(
                PLAYER_HTML.contains(&format!("{field}:")),
                "player.html never sets {field}"
            );
        }
    }
}
