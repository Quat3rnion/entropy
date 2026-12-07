#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("The native shell needs Linux and WebKitGTK for its origin policy.");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
mod local;

#[cfg(target_os = "linux")]
fn main() {
    if let Err(error) = linux::run() {
        eprintln!("Entropy desktop: {error}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use crate::local::Local;
    use entropy_client::{Auth, Client};
    use entropy_desktop::{
        window_bridge::{self, Edge, Load, Message, TitleBar, WindowCommand},
        Config, NotificationBackoff,
    };
    use gtk::{gdk, prelude::*};
    use harness::platform::{PlatformCapabilities, WorkerSandbox};
    use javascriptcore::ValueExt;
    use std::{
        cell::{Cell, RefCell},
        collections::HashSet,
        error::Error,
        fs, io,
        os::unix::fs::DirBuilderExt,
        path::Path,
        rc::Rc,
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
    use webkit2gtk::LoadEvent;
    use webkit2gtk::{
        gio, glib, CookieManagerExt, CookiePersistentStorage, NavigationPolicyDecision,
        NavigationPolicyDecisionExt, NavigationType, NetworkProxyMode, PolicyDecisionExt,
        PolicyDecisionType, SettingsExt, URIRequestExt, UserContentInjectedFrames,
        UserContentManager, UserContentManagerExt, UserScript, UserScriptInjectionTime, WebContext,
        WebContextExt, WebView, WebViewExt, WebsiteDataManager, WebsiteDataManagerExt,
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

    /// What the window bridge may do to the native window.
    trait WindowHost {
        fn command(&self, command: WindowCommand);
        fn set_decorated(&self, decorated: bool);
        fn maximized(&self) -> bool;
    }

    type Bar = Rc<RefCell<TitleBar>>;

    fn panel_view(
        context: &WebContext,
        config: Arc<Config>,
        version: &str,
        open_external: impl Fn(&Url) + 'static,
        host: impl WindowHost + 'static,
    ) -> (WebView, Bar) {
        // The panel can draw the title bar. Its only native access is the
        // window bridge (see window_bridge.rs): the handler lives in a private
        // script world, and only the top frame of the controller origin gets
        // the script that posts to it. Page scripts and subframes cannot.
        let content = UserContentManager::new();
        content
            .register_script_message_handler_in_world(window_bridge::HANDLER, window_bridge::WORLD);
        content.add_script(&UserScript::for_world(
            &window_bridge::world_script(&config),
            UserContentInjectedFrames::TopFrame,
            UserScriptInjectionTime::Start,
            window_bridge::WORLD,
            &[],
            &[],
        ));
        content.add_script(&UserScript::new(
            &window_bridge::page_script(&config, version),
            UserContentInjectedFrames::TopFrame,
            UserScriptInjectionTime::Start,
            &[],
            &[],
        ));
        // Construct the webview directly: Tauri's asset CSP does not apply
        // to remote pages. This view also has no Tauri IPC handlers/scripts.
        let view = WebView::builder()
            .web_context(context)
            .user_content_manager(&content)
            .default_content_security_policy(config.csp())
            .build();
        let host = Rc::new(host);
        let bar: Bar = Rc::new(RefCell::new(TitleBar::default()));
        // Apply a title bar change: the OS decorations first, then tell the page.
        let apply = {
            let (host, bar) = (host.clone(), bar.clone());
            move |view: &WebView, before: bool| {
                let (decorated, active) = {
                    let bar = bar.borrow();
                    (bar.decorated(), bar.active())
                };
                if decorated != before {
                    host.set_decorated(decorated);
                }
                send_state(view, host.maximized(), active);
            }
        };
        {
            let (sender, config, bar, host, apply) = (
                view.downgrade(),
                config.clone(),
                bar.clone(),
                host.clone(),
                apply.clone(),
            );
            content.connect_script_message_received(
                Some(window_bridge::HANDLER),
                move |_, message| {
                    let Some(view) = sender.upgrade() else {
                        return;
                    };
                    if !window_bridge::accepts_sender(&config, view.uri().as_deref()) {
                        return;
                    }
                    // Only a number is read. A string or object from the page is
                    // dropped by type, before any conversion or copy.
                    let Some(message) = message
                        .js_value()
                        .filter(|value| value.is_number())
                        .and_then(|value| Message::from_code(value.to_double()))
                    else {
                        return;
                    };
                    let before = bar.borrow().decorated();
                    let command = bar.borrow_mut().on_message(message);
                    match command {
                        Some(command) => host.command(command),
                        None => apply(&view, before),
                    }
                },
            );
        }
        {
            let (bar, config, apply) = (bar.clone(), config.clone(), apply.clone());
            view.connect_load_changed(move |view, event| {
                let load = match event {
                    LoadEvent::Started => Load::Started,
                    LoadEvent::Committed => Load::Committed {
                        trusted: window_bridge::accepts_sender(&config, view.uri().as_deref()),
                    },
                    LoadEvent::Finished => {
                        apply(view, bar.borrow().decorated());
                        return;
                    }
                    _ => return,
                };
                let before = bar.borrow().decorated();
                bar.borrow_mut().on_load(load);
                apply(view, before);
            });
        }
        {
            let (bar, apply) = (bar.clone(), apply.clone());
            view.connect_load_failed(move |view, _, _, _| {
                let before = bar.borrow().decorated();
                bar.borrow_mut().on_load(Load::Failed);
                apply(view, before);
                false
            });
        }
        {
            let (bar, apply) = (bar.clone(), apply);
            view.connect_web_process_terminated(move |view, _| {
                let before = bar.borrow().decorated();
                bar.borrow_mut().on_load(Load::Terminated);
                apply(view, before);
            });
        }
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
        (view, bar)
    }

    pub fn run() -> Result<(), Box<dyn Error>> {
        let platform = PlatformCapabilities::detect();
        let portals = platform.desktop_portals();
        let args = std::env::args().skip(1).collect::<Vec<_>>();
        let supplied = match args.as_slice() {
            [] => None,
            [flag] if flag == "--local" => Some(Choice::Local),
            [flag, value] if flag == "--controller" => Some(Choice::Remote(Config::parse(value)?)),
            _ => {
                return Err(
                    io::Error::other("Usage: entropy-desktop [--local | --controller URL]").into(),
                )
            }
        };
        tauri::Builder::default()
            .plugin(tauri_plugin_notification::init())
            .setup(move |app| {
                let path = app.path().app_config_dir()?.join("controller-url");
                let resources = app.path().resource_dir()?.join("controller");
                let server = std::env::current_exe()?.with_file_name("entropy-server");
                let bundled = server.is_file() && resources.join("web/index.html").is_file();
                let choice = if let Some(choice) = supplied {
                    Some(choice)
                } else {
                    match fs::read_to_string(&path) {
                        Ok(value) if value.trim() == "local" => Some(Choice::Local),
                        Ok(value) => Some(Choice::Remote(Config::parse(&value)?)),
                        Err(err) if err.kind() == io::ErrorKind::NotFound => choose(bundled, platform.worker_sandbox()),
                        Err(err) => return Err(err.into()),
                    }
                };
                let Some(choice) = choice else {
                    app.handle().exit(0);
                    return Ok(());
                };
                let (config, local, warning) = match choice {
                    Choice::Remote(config) => {
                        config.save(&path)?;
                        (config, false, None)
                    }
                    Choice::Local if bundled => {
                        let state = app.path().app_data_dir()?.join("controller");
                        fs::DirBuilder::new().mode(0o700).recursive(true).create(&state)?;
                        let (config, controller, warning) = Local::start(&server, &resources, &state)?;
                        save_local(&path)?;
                        app.manage(Mutex::new(Some(controller)));
                        (config, true, warning)
                    }
                    Choice::Local => return Err(io::Error::other("This desktop build has no bundled controller. Start with --controller URL.").into()),
                };
                let config = Arc::new(config);
                let window = WindowBuilder::new(app, "panel")
                    .title("Entropy")
                    .inner_size(1280.0, 800.0)
                    .build()?;
                // A bundled launch opens a new ephemeral port. Give it a
                // private WebKit profile that is never used for remote mode.
                let (profile, profile_name) = if local {
                    (Config::parse("http://127.0.0.1/")?, "local-panel")
                } else {
                    (Config::parse(config.url().as_str())?, "panel")
                };
                let data = profile.private_storage(&app.path().app_data_dir()?.join(profile_name))?;
                let cache = profile.private_storage(&app.path().app_cache_dir()?.join(profile_name))?;
                let website = WebsiteDataManager::builder()
                    .base_data_directory(data.to_string_lossy().as_ref())
                    .base_cache_directory(cache.to_string_lossy().as_ref())
                    .build();
                if local {
                    website.set_network_proxy_settings(NetworkProxyMode::NoProxy, None);
                }
                let context = WebContext::with_website_data_manager(&website);
                if let Some(cookies) = context.cookie_manager() {
                    cookies.set_persistent_storage(
                        data.join("cookies.sqlite")
                            .to_str()
                            .ok_or_else(|| io::Error::other("Invalid cookie directory."))?,
                        CookiePersistentStorage::Sqlite,
                    );
                }
                let native_window = window.gtk_window()?;
                // The last button press in the panel. A move or resize starts
                // from it, so the window manager gets a real pointer event.
                let press = Rc::new(Cell::new(None::<Press>));
                // The OS title bar stays on until the loaded panel registers
                // its own title bar through the bridge.
                let (view, bar) = panel_view(
                    &context,
                    config.clone(),
                    &app.package_info().version.to_string(),
                    |target| {
                        let _ = gio::AppInfo::launch_default_for_uri(
                            target.as_str(),
                            None::<&gio::AppLaunchContext>,
                        );
                    },
                    Native { native: native_window.clone(), window: window.clone(), press: press.clone() },
                );
                {
                    let held = press.clone();
                    view.connect_button_press_event(move |_, event| {
                        if event.event_type() == gdk::EventType::ButtonPress {
                            let (x, y) = event.root();
                            held.set(Some(Press { button: event.button(), x, y, time: event.time() }));
                        }
                        glib::Propagation::Proceed
                    });
                    view.connect_button_release_event(move |_, _| {
                        press.set(None);
                        glib::Propagation::Proceed
                    });
                    let state = view.downgrade();
                    native_window.connect_window_state_event(move |_, event| {
                        if event.changed_mask().contains(gdk::WindowState::MAXIMIZED) {
                            if let Some(view) = state.upgrade() {
                                send_state(&view, event.new_window_state().contains(gdk::WindowState::MAXIMIZED), bar.borrow().active());
                            }
                        }
                        glib::Propagation::Proceed
                    });
                }
                // Tauri's default box has an expanding container for Tauri webviews.
                // Replace it so that unused container cannot take room from our panel.
                native_window.remove(&window.default_vbox()?);
                let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
                native_window.add(&content);
                if let Some(warning) = warning {
                    let banner = gtk::Label::new(Some(&warning));
                    banner.set_line_wrap(true);
                    content.pack_start(&banner, false, false, 8);
                    banner.show();
                }
                content.pack_start(&view, true, true, 0);
                content.show();
                view.show();
                view.load_uri(config.url().as_str());
                let (hide, handle) = (window.clone(), app.handle().clone());
                window.on_window_event(move |event| {
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        if local || portals {
                            handle.exit(0);
                        } else {
                            let _ = hide.hide();
                        }
                    }
                });
                let tray = if portals {
                    None
                } else {
                    let open = MenuItem::with_id(app, "open", "Open Entropy", true, None::<&str>)?;
                    let count = MenuItem::with_id(app, "unread", "Unread: unavailable", false, None::<&str>)?;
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
                    Some((count, tray))
                };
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
                        let (app, config, tray) = (app.clone(), config.clone(), tray.clone());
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
                                    let client = if local {
                                        Client::loopback(config.url().as_str(), auth)
                                    } else {
                                        Client::new(config.url().as_str(), auth)
                                    };
                                    let notices = match client {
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
                                        if let Some((count, tray)) = tray {
                                            let _ = count.set_text("Unread: unavailable");
                                            let _ = tray.set_icon(Some(icon(false)));
                                            let _ = tray.set_title(None::<&str>);
                                        }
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
                                    if let Some((count, tray)) = tray {
                                        let _ = count.set_text(format!("Unread: {unread}"));
                                        let _ = tray.set_title(Some(unread.to_string()));
                                        let _ = tray.set_tooltip(Some(format!("Entropy · {unread} unread")));
                                        let _ = tray.set_icon(Some(icon(unread != 0)));
                                    }
                                    for notice in new {
                                        if portals {
                                            portal_notification(&notice);
                                        } else {
                                            let _ = app.notification().builder()
                                                .title(notice.title).body(notice.body).show();
                                        }
                                    }
                                });
                            },
                        );
                        glib::ControlFlow::Continue
                    });
                }
                Ok(())
            })
            .build(tauri::generate_context!())?
            .run(|app, event| {
                if matches!(event, tauri::RunEvent::Exit) {
                    if let Some(local) = app.try_state::<Mutex<Option<Local>>>() {
                        local.lock().expect("local controller lock").take();
                    }
                }
            });
        Ok(())
    }

    enum Choice {
        Local,
        Remote(Config),
    }

    #[derive(Clone, Copy)]
    struct Press {
        button: u32,
        x: f64,
        y: f64,
        time: u32,
    }

    struct Native {
        native: gtk::ApplicationWindow,
        window: tauri::Window,
        press: Rc<Cell<Option<Press>>>,
    }

    impl WindowHost for Native {
        fn set_decorated(&self, decorated: bool) {
            self.native.set_decorated(decorated);
        }

        fn maximized(&self) -> bool {
            self.native.is_maximized()
        }

        fn command(&self, command: WindowCommand) {
            let (native, window, press) = (&self.native, &self.window, self.press.get());
            match command {
                WindowCommand::Drag => {
                    if let Some(p) = press {
                        native.begin_move_drag(p.button as i32, p.x as i32, p.y as i32, p.time);
                    }
                }
                WindowCommand::Resize(edge) => {
                    if let Some(p) = press {
                        let edge = match edge {
                            Edge::North => gdk::WindowEdge::North,
                            Edge::South => gdk::WindowEdge::South,
                            Edge::East => gdk::WindowEdge::East,
                            Edge::West => gdk::WindowEdge::West,
                            Edge::NorthEast => gdk::WindowEdge::NorthEast,
                            Edge::NorthWest => gdk::WindowEdge::NorthWest,
                            Edge::SouthEast => gdk::WindowEdge::SouthEast,
                            Edge::SouthWest => gdk::WindowEdge::SouthWest,
                        };
                        native.begin_resize_drag(
                            edge,
                            p.button as i32,
                            p.x as i32,
                            p.y as i32,
                            p.time,
                        );
                    }
                }
                WindowCommand::Minimize => native.iconify(),
                WindowCommand::ToggleMaximize => {
                    if native.is_maximized() {
                        native.unmaximize();
                    } else {
                        native.maximize();
                    }
                }
                // The same path as a close request from the window manager:
                // hide to the tray, or exit in local or portal mode.
                WindowCommand::Close => {
                    let _ = window.close();
                }
            }
        }
    }

    fn send_state(view: &WebView, maximized: bool, title_bar: bool) {
        view.evaluate_javascript(
            &window_bridge::state_script(maximized, title_bar),
            None,
            None,
            None::<&gio::Cancellable>,
            |_| {},
        );
    }

    fn save_local(path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let staging = path.with_extension(format!("new.{}", std::process::id()));
        fs::write(&staging, "local\n")?;
        let result = fs::rename(&staging, path);
        if result.is_err() {
            let _ = fs::remove_file(staging);
        }
        result
    }

    fn portal_notification(notice: &entropy_client::Notification) {
        let Ok(connection) = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>)
        else {
            return;
        };
        let fields = glib::VariantDict::new(None);
        fields.insert("title", notice.title.as_str());
        fields.insert("body", notice.body.as_str());
        let args = glib::Variant::tuple_from_iter([notice.id.to_variant(), fields.end()]);
        let _ = connection.call_sync(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Notification",
            "AddNotification",
            Some(&args),
            None,
            gio::DBusCallFlags::NONE,
            3000,
            None::<&gio::Cancellable>,
        );
    }

    fn choose(bundled: bool, sandbox: WorkerSandbox) -> Option<Choice> {
        let dialog = gtk::Dialog::builder()
            .title("Set up Entropy")
            .modal(true)
            .default_width(480)
            .build();
        let form = dialog.content_area();
        form.set_spacing(8);
        form.set_border_width(14);
        let label = gtk::Label::new(Some("Connect to a controller URL"));
        label.set_xalign(0.0);
        let url = gtk::Entry::new();
        url.set_placeholder_text(Some("https://entropy.example"));
        url.set_activates_default(true);
        let error = gtk::Label::new(None);
        error.set_line_wrap(true);
        form.pack_start(&label, false, false, 0);
        form.pack_start(&url, false, false, 0);
        if sandbox == WorkerSandbox::RemoteController {
            let note = gtk::Label::new(Some("Use a remote controller for agent runs. The Flatpak cannot start a worker sandbox."));
            note.set_line_wrap(true);
            note.set_xalign(0.0);
            form.pack_start(&note, false, false, 0);
        }
        form.pack_start(&error, false, false, 0);
        dialog.add_button("Cancel", gtk::ResponseType::Cancel);
        if bundled {
            dialog.add_button("Use this computer", gtk::ResponseType::Accept);
        }
        dialog.add_button("Connect", gtk::ResponseType::Ok);
        dialog.set_default_response(gtk::ResponseType::Ok);
        dialog.show_all();
        let choice = loop {
            match dialog.run() {
                gtk::ResponseType::Accept if bundled => break Some(Choice::Local),
                gtk::ResponseType::Ok => match Config::parse(url.text().as_str()) {
                    Ok(config) => break Some(Choice::Remote(config)),
                    Err(err) => error.set_text(&err.to_string()),
                },
                _ => break None,
            }
        };
        dialog.close();
        choice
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

        // The page tries every way around the bridge: replacing it, posting
        // to the handler from the page and from a script-enabled subframe,
        // posting huge strings, and dispatching bridge events from the
        // subframe. A command before registration is ignored. After the
        // title bar is registered only the two valid bridge calls arrive.
        const PROBE: &str = r#"
const ipc = typeof window.__TAURI__ === 'undefined' && typeof window.__TAURI_INTERNALS__ === 'undefined' && typeof window.ipc === 'undefined' && !window.webkit?.messageHandlers?.ipc && !document.cookie.includes('entropy_session');
const bridge = window.entropyDesktop;
const narrow = bridge?.desktop === true && Object.isFrozen(bridge) && bridge.version === '9.8.7' && bridge.maximized === false && bridge.titleBar === false && typeof bridge.open === 'undefined';
const hidden = typeof window.webkit?.messageHandlers?.entropyWindow === 'undefined';
try { window.entropyDesktop = {desktop: false}; } catch (e) {}
bridge.close();
for (const m of ['{"cmd":"close"}', 4, {cmd: 'close'}, 'x'.repeat(1 << 20)]) { try { window.webkit.messageHandlers.entropyWindow.postMessage(m); } catch (e) {} }
window.addEventListener('entropy-desktop-state', e => {
  if (e.detail.titleBar !== true || window.registered) return;
  window.registered = true;
  const frame = document.createElement('iframe');
  frame.sandbox = 'allow-scripts';
  // A sandboxed child with an opaque origin and scripts on, like the panel's
  // agent and plugin frames. Its document and script come from the
  // controller origin, because the desktop CSP allows nothing else.
  frame.src = location.origin + '/child.html';
  // Go on only after the child confirms that its script ran, so its ignored
  // bridge attempts are real, not blocked before they started.
  window.addEventListener('message', m => {
    if (m.source !== frame.contentWindow || typeof m.data !== 'string' || !m.data.startsWith('child-ran:')) return;
    const childHidden = m.data === 'child-ran:undefined';
    bridge.minimize(); bridge.resize('se'); bridge.resize('../x');
    window.open('__OUTSIDE__/popup');
    setTimeout(() => fetch('__OUTSIDE__/probe').then(() => document.title = 'escaped', () => document.title = ipc && narrow && hidden && childHidden && bridge.titleBar && window.entropyDesktop === bridge ? 'isolated' : 'ipc'), 500);
  });
  document.documentElement.append(frame);
});
setTimeout(() => bridge.setTitleBar(true), 100);
"#;
        // The script of the sandboxed (opaque-origin) child frame.
        const CHILD: &str = r#"
for (const m of ['{"cmd":"close"}', 3, 4, 'x'.repeat(1 << 20)]) { try { window.webkit.messageHandlers.entropyWindow.postMessage(m); } catch (e) {} }
try { parent.document.dispatchEvent(new Event('entropy-window:close')); } catch (e) {}
try { parent.entropyDesktop.close(); } catch (e) {}
try { top.entropyDesktop.toggleMaximize(); } catch (e) {}
parent.postMessage('child-ran:' + typeof window.webkit?.messageHandlers?.entropyWindow, '*');
"#;
        // A same-origin page that does not register a title bar.
        const PLAIN: &str = "entropyDesktop.close(); entropyDesktop.minimize(); setTimeout(() => document.title = 'plain', 300);";

        #[derive(Clone, Default)]
        struct Recorder {
            log: Rc<RefCell<Vec<String>>>,
        }

        impl WindowHost for Recorder {
            fn command(&self, command: WindowCommand) {
                self.log.borrow_mut().push(format!("{command:?}"));
            }
            fn set_decorated(&self, decorated: bool) {
                self.log.borrow_mut().push(format!("decorated={decorated}"));
            }
            fn maximized(&self) -> bool {
                false
            }
        }

        #[test]
        fn remote_panel_has_no_ipc_and_refuses_cross_origin_access() {
            gtk::init().expect("Run this check under a desktop session or Xvfb.");
            let panel = Server::http("127.0.0.1:0").unwrap();
            let foreign = Server::http("127.0.0.1:0").unwrap();
            let origin = format!("http://{}", panel.server_addr());
            let outside = format!("http://{}", foreign.server_addr());
            let js_outside = outside.clone();
            let server = std::thread::spawn(move || {
                for (expected, media, body) in [
                    (
                        "/",
                        "text/html",
                        "<!doctype html><title>waiting</title><script src='/probe.js'></script>"
                            .to_string(),
                    ),
                    (
                        "/probe.js",
                        "application/javascript",
                        PROBE.replace("__OUTSIDE__", &js_outside),
                    ),
                    (
                        "/child.html",
                        "text/html",
                        "<!doctype html><script src='/child.js'></script>".to_string(),
                    ),
                    ("/child.js", "application/javascript", CHILD.to_string()),
                    (
                        "/plain",
                        "text/html",
                        "<!doctype html><title>plain page</title><script src='/plain.js'></script>"
                            .to_string(),
                    ),
                    ("/plain.js", "application/javascript", PLAIN.to_string()),
                ] {
                    let req = panel
                        .recv_timeout(Duration::from_secs(15))
                        .unwrap()
                        .unwrap();
                    assert_eq!(req.method(), &tiny_http::Method::Get);
                    assert_eq!(req.url(), expected);
                    let response = Response::from_string(body)
                        .with_header(Header::from_bytes("Content-Type", media).unwrap());
                    req.respond(response).unwrap();
                }
            });
            let runner = glib::MainLoop::new(None, false);
            let window = gtk::Window::new(gtk::WindowType::Toplevel);
            let config = Arc::new(Config::parse(&origin).unwrap());
            let context = WebContext::new_ephemeral();
            let host = Recorder::default();
            let log = host.log.clone();
            let (view, bar) = panel_view(
                &context,
                config,
                "9.8.7",
                |_| panic!("No user gesture opened a browser"),
                host,
            );
            window.add(&view);
            window.show_all();
            let run_until = |title: &'static str| {
                let done = Rc::new(Cell::new(false));
                let (clock, flag) = (runner.clone(), done.clone());
                let handler = view.connect_title_notify(move |view| {
                    if view.title().as_deref() == Some(title) {
                        flag.set(true);
                        let clock = clock.clone();
                        glib::timeout_add_local_once(Duration::from_millis(300), move || {
                            clock.quit()
                        });
                    }
                });
                let clock = runner.clone();
                let timeout =
                    glib::timeout_add_local_once(Duration::from_secs(15), move || clock.quit());
                runner.run();
                view.disconnect(handler);
                if done.get() {
                    timeout.remove();
                }
                assert!(
                    done.get(),
                    "Page did not report {title}: {:?}",
                    view.title()
                );
            };
            view.load_uri(&origin);
            run_until("isolated");
            view.load_uri(&outside);
            glib::MainContext::default().block_on(glib::timeout_future(Duration::from_millis(300)));
            assert!(
                foreign.try_recv().unwrap().is_none(),
                "Cross-origin request reached the other origin"
            );
            // The early close, the page-level and subframe posts, the huge
            // strings and the bad edge are ignored. The OS title bar went
            // off only after the panel registered its own.
            assert_eq!(
                log.borrow().as_slice(),
                ["decorated=false", "Minimize", "Resize(SouthEast)"]
            );
            assert!(bar.borrow().active());
            // A same-origin page that never registers gets the OS title bar
            // back, and its commands are ignored.
            view.load_uri(&format!("{origin}/plain"));
            run_until("plain");
            assert_eq!(
                log.borrow().as_slice(),
                [
                    "decorated=false",
                    "Minimize",
                    "Resize(SouthEast)",
                    "decorated=true"
                ]
            );
            assert!(!bar.borrow().active());
            server.join().unwrap();
        }
    }
}
