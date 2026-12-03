#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("The native shell needs Linux and WebKitGTK for its origin policy.");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
fn main() {
    if let Err(error) = linux::run() {
        eprintln!("Entropy desktop: {error}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use entropy_client::{Auth, Client};
    use entropy_desktop::{Config, NotificationBackoff};
    use gtk::prelude::*;
    use std::{
        collections::HashSet,
        error::Error,
        io,
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };
    use tauri::{
        image::Image,
        menu::{Menu, MenuItem},
        tray::TrayIconBuilder,
        window::WindowBuilder,
        Manager, WindowEvent,
    };
    use tauri_plugin_notification::NotificationExt;
    use url::Url;
    use webkit2gtk::{
        gio, glib, CookieManagerExt, CookiePersistentStorage, NavigationPolicyDecision,
        NavigationPolicyDecisionExt, NavigationType, PolicyDecisionExt, PolicyDecisionType,
        SettingsExt, URIRequestExt, WebContext, WebContextExt, WebView, WebViewExt,
        WebsiteDataManager,
    };

    struct Poll {
        running: bool,
        due: Instant,
        backoff: NotificationBackoff,
        cookie: Option<String>,
        initialized: bool,
        seen: HashSet<String>,
    }

    impl Poll {
        fn finish(&mut self, success: bool) {
            self.running = false;
            self.due = Instant::now() + self.backoff.after_result(success);
        }
    }

    fn panel_view(
        context: &WebContext,
        config: Arc<Config>,
        open_external: impl Fn(&Url) + 'static,
    ) -> WebView {
        // Construct the webview directly: Tauri's asset CSP does not apply
        // to remote pages. This view also has no Tauri IPC handlers/scripts.
        let view = WebView::builder()
            .web_context(context)
            .default_content_security_policy(config.csp())
            .build();
        if let Some(settings) = WebViewExt::settings(&view) {
            settings.set_enable_webrtc(false);
            settings.set_javascript_can_open_windows_automatically(false);
        }
        view.connect_decide_policy(move |view, decision, kind| {
            if !matches!(
                kind,
                PolicyDecisionType::NavigationAction | PolicyDecisionType::NewWindowAction
            ) {
                return false;
            }
            let action = decision
                .downcast_ref::<NavigationPolicyDecision>()
                .and_then(NavigationPolicyDecisionExt::navigation_action);
            let target = action
                .as_ref()
                .and_then(|action| action.request())
                .and_then(|request| request.uri())
                .and_then(|uri| Url::parse(&uri).ok());
            if let Some(target) = target {
                if config.allows(&target) {
                    if kind == PolicyDecisionType::NavigationAction {
                        return false;
                    }
                    decision.ignore();
                    view.load_uri(target.as_str());
                    return true;
                }
                // Redirects, scripted navigation and non-web schemes never
                // reach the system browser. Only a user-activated web link can.
                if matches!(target.scheme(), "http" | "https")
                    && target.username().is_empty()
                    && target.password().is_none()
                    && action.is_some_and(|a| {
                        a.is_user_gesture() && a.navigation_type() == NavigationType::LinkClicked
                    })
                {
                    open_external(&target);
                }
            }
            decision.ignore();
            true
        });
        view
    }

    pub fn run() -> Result<(), Box<dyn Error>> {
        let args = std::env::args().skip(1).collect::<Vec<_>>();
        let supplied = match args.as_slice() {
            [] => None,
            [flag, value] if flag == "--controller" => Some(Config::parse(value)?),
            _ => return Err(io::Error::other("Usage: entropy-desktop [--controller URL]").into()),
        };
        tauri::Builder::default()
            .plugin(tauri_plugin_notification::init())
            .setup(move |app| {
                let path = app.path().app_config_dir()?.join("controller-url");
                let config = if let Some(config) = supplied {
                    config.save(&path)?;
                    config
                } else {
                    Config::load(&path).map_err(|_| {
                        io::Error::other("Start with --controller URL to set the panel address.")
                    })?
                };
                let config = Arc::new(config);
                let window = WindowBuilder::new(app, "panel")
                    .title("Entropy")
                    .inner_size(1280.0, 800.0)
                    .build()?;
                let data = config.private_storage(&app.path().app_data_dir()?.join("panel"))?;
                let cache = config.private_storage(&app.path().app_cache_dir()?.join("panel"))?;
                let website = WebsiteDataManager::builder()
                    .base_data_directory(data.to_string_lossy().as_ref())
                    .base_cache_directory(cache.to_string_lossy().as_ref())
                    .build();
                let context = WebContext::with_website_data_manager(&website);
                if let Some(cookies) = context.cookie_manager() {
                    cookies.set_persistent_storage(
                        data.join("cookies.sqlite")
                            .to_str()
                            .ok_or_else(|| io::Error::other("Invalid cookie directory."))?,
                        CookiePersistentStorage::Sqlite,
                    );
                }
                let view = panel_view(&context, config.clone(), |target| {
                    let _ = gio::AppInfo::launch_default_for_uri(
                        target.as_str(),
                        None::<&gio::AppLaunchContext>,
                    );
                });
                window.default_vbox()?.pack_start(&view, true, true, 0);
                view.show();
                view.load_uri(config.url().as_str());
                let hide = window.clone();
                window.on_window_event(move |event| {
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = hide.hide();
                    }
                });
                let open = MenuItem::with_id(app, "open", "Open Entropy", true, None::<&str>)?;
                let count =
                    MenuItem::with_id(app, "unread", "Unread: unavailable", false, None::<&str>)?;
                let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
                let menu = Menu::with_items(app, &[&open, &count, &quit])?;
                let tray = TrayIconBuilder::with_id("entropy")
                    .icon(icon(false))
                    .menu(&menu)
                    .tooltip("Entropy")
                    .on_menu_event(|app, event| match event.id().as_ref() {
                        "open" => {
                            if let Some(window) = app.get_window("panel") {
                                let _ = window.show();
                                let _ = window.set_focus();
                            }
                        }
                        "quit" => app.exit(0),
                        _ => {}
                    })
                    .build(app)?;
                if let Some(cookies) = context.cookie_manager() {
                    let mut api_url = config.url().clone();
                    {
                        let mut segments = api_url
                            .path_segments_mut()
                            .map_err(|_| io::Error::other("Invalid panel URL."))?;
                        segments.pop_if_empty().push("api").push("notifications");
                    }
                    let app = app.handle().clone();
                    // Keep polling on the native side. No Tauri IPC is exposed
                    // to the remote panel and the cookie never reaches JS.
                    let state = Arc::new(Mutex::new(Poll {
                        running: false,
                        due: Instant::now(),
                        backoff: NotificationBackoff::default(),
                        cookie: None,
                        initialized: false,
                        seen: HashSet::new(),
                    }));
                    glib::timeout_add_local(Duration::from_secs(1), move || {
                        let state = state.clone();
                        {
                            let mut state = state.lock().expect("notification lock");
                            if state.running || state.due > Instant::now() {
                                return glib::ControlFlow::Continue;
                            }
                            state.running = true;
                        }
                        let (app, config, count, tray) =
                            (app.clone(), config.clone(), count.clone(), tray.clone());
                        cookies.cookies(
                            api_url.as_str(),
                            None::<&gio::Cancellable>,
                            move |result| {
                                let Ok(cookies) = result else {
                                    state.lock().expect("notification lock").finish(false);
                                    return;
                                };
                                let token = cookies.into_iter().find_map(|mut cookie| {
                                    if cookie.name().as_deref() == Some("entropy_session") {
                                        cookie.value().map(|value| value.to_string())
                                    } else {
                                        None
                                    }
                                });
                                tauri::async_runtime::spawn(async move {
                                    let auth =
                                        token.as_deref().map_or(Auth::None, Auth::SessionCookie);
                                    let notices = match Client::new(config.url().as_str(), auth) {
                                        Ok(client) => client.notifications().await.ok(),
                                        Err(_) => None,
                                    };
                                    let mut state = state.lock().expect("notification lock");
                                    state.finish(notices.is_some());
                                    if state.cookie != token {
                                        state.cookie = token;
                                        state.seen.clear();
                                        state.initialized = false;
                                    }
                                    let Some(notices) = notices else {
                                        drop(state);
                                        let _ = count.set_text("Unread: unavailable");
                                        let _ = tray.set_icon(Some(icon(false)));
                                        let _ = tray.set_title(None::<&str>);
                                        return;
                                    };
                                    let unread =
                                        notices.iter().filter(|notice| !notice.read).count();
                                    let baseline = !state.initialized;
                                    state.initialized = true;
                                    let new = notices
                                        .into_iter()
                                        .filter(|notice| {
                                            state.seen.insert(notice.id.clone())
                                                && !notice.read
                                                && !baseline
                                        })
                                        .collect::<Vec<_>>();
                                    drop(state);
                                    let _ = count.set_text(format!("Unread: {unread}"));
                                    let _ = tray.set_title(Some(unread.to_string()));
                                    let _ = tray
                                        .set_tooltip(Some(format!("Entropy · {unread} unread")));
                                    let _ = tray.set_icon(Some(icon(unread != 0)));
                                    for notice in new {
                                        let _ = app
                                            .notification()
                                            .builder()
                                            .title(notice.title)
                                            .body(notice.body)
                                            .show();
                                    }
                                });
                            },
                        );
                        glib::ControlFlow::Continue
                    });
                }
                Ok(())
            })
            .run(tauri::generate_context!())?;
        Ok(())
    }

    fn icon(unread: bool) -> Image<'static> {
        let mut rgba = vec![0; 24 * 24 * 4];
        for y in 0usize..24 {
            for x in 0usize..24 {
                let color = if unread && x >= 17 && y < 7 {
                    [245, 181, 68, 255]
                } else if (4..20).contains(&x) && (4..20).contains(&y) {
                    if x < 7 || y < 7 || y >= 17 || ((10..13).contains(&y) && x < 17) {
                        [182, 156, 255, 255]
                    } else {
                        [21, 17, 31, 255]
                    }
                } else {
                    continue;
                };
                rgba[(y * 24 + x) * 4..(y * 24 + x + 1) * 4].copy_from_slice(&color);
            }
        }
        Image::new_owned(rgba, 24, 24)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use tiny_http::{Header, Response, Server};

        #[test]
        fn remote_panel_has_no_ipc_and_refuses_cross_origin_access() {
            gtk::init().expect("Run this check under a desktop session or Xvfb.");
            let panel = Server::http("127.0.0.1:0").unwrap();
            let foreign = Server::http("127.0.0.1:0").unwrap();
            let origin = format!("http://{}", panel.server_addr());
            let outside = format!("http://{}", foreign.server_addr());
            let js_outside = outside.clone();
            std::thread::spawn(move || {
                for (expected, media, body) in [
                    ("/", "text/html", "<!doctype html><title>waiting</title><script src='/probe.js'></script>".into()),
                    ("/probe.js", "application/javascript", format!(
                        "const ipc = typeof window.__TAURI__ === 'undefined' && typeof window.__TAURI_INTERNALS__ === 'undefined' && typeof window.ipc === 'undefined' && !window.webkit?.messageHandlers?.ipc && !document.cookie.includes('entropy_session'); window.open('{js_outside}/popup'); fetch('{js_outside}/probe').then(() => document.title = 'escaped', () => document.title = ipc ? 'isolated' : 'ipc');"
                    )),
                ] {
                    let req = panel.recv_timeout(Duration::from_secs(15)).unwrap().unwrap();
                    assert_eq!(req.url(), expected);
                    let mut response = Response::from_string(body)
                        .with_header(Header::from_bytes("Content-Type", media).unwrap());
                    if expected == "/" {
                        response.add_header(Header::from_bytes("Set-Cookie", "entropy_session=fixture; Path=/; HttpOnly; SameSite=Strict").unwrap());
                    } else {
                        assert!(req.headers().iter().any(|header| header.field.equiv("Cookie") && header.value.as_str() == "entropy_session=fixture"));
                    }
                    req.respond(response).unwrap();
                }
            });
            let runner = glib::MainLoop::new(None, false);
            let window = gtk::Window::new(gtk::WindowType::Toplevel);
            let config = Arc::new(Config::parse(&origin).unwrap());
            let context = WebContext::new_ephemeral();
            let view = panel_view(&context, config, |_| {
                panic!("No user gesture opened a browser")
            });
            window.add(&view);
            window.show_all();
            let loaded = std::rc::Rc::new(std::cell::Cell::new(false));
            {
                let ready_view = view.clone();
                let loop_handle = runner.clone();
                let loaded = loaded.clone();
                view.connect_title_notify(move |view| {
                    if view.title().as_deref() == Some("isolated") {
                        ready_view.load_uri(&outside);
                        loaded.set(true);
                        let clock = loop_handle.clone();
                        glib::timeout_add_local_once(Duration::from_millis(300), move || {
                            clock.quit()
                        });
                    }
                });
            }
            let clock = runner.clone();
            let timeout =
                glib::timeout_add_local_once(Duration::from_secs(15), move || clock.quit());
            view.load_uri(&origin);
            runner.run();
            if loaded.get() {
                timeout.remove();
            }
            assert!(
                loaded.get(),
                "Probe did not report isolation: {:?}",
                view.title()
            );
            assert_eq!(view.title().as_deref(), Some("isolated"));
            assert!(
                foreign.try_recv().unwrap().is_none(),
                "Cross-origin request reached the other origin"
            );
        }
    }
}
