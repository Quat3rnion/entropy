#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn main() {
    eprintln!("The native shell needs Linux (WebKitGTK) or Windows (WebView2).");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
mod foreground;
#[cfg(any(target_os = "linux", target_os = "windows"))]
mod foreground_guard;
#[cfg(any(target_os = "linux", target_os = "windows"))]
mod local;
#[cfg(any(target_os = "linux", target_os = "windows"))]
mod ssh_setup;

#[cfg(target_os = "windows")]
mod win;

#[cfg(target_os = "linux")]
fn main() {
    if let Err(error) = linux::run() {
        eprintln!("Entropy desktop: {error}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "windows")]
fn main() {
    if let Err(error) = win::run() {
        eprintln!("Entropy desktop: {error}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use crate::local::Local;
    use entropy_desktop::{
        window_bridge::{self, Edge, Load, Message, TitleBar, WindowCommand},
        Config,
    };
    use gtk::{gdk, prelude::*};
    use harness::platform::{PlatformCapabilities, WorkerSandbox};
    use javascriptcore::ValueExt;
    use std::{
        cell::{Cell, RefCell},
        error::Error,
        fs, io,
        os::unix::fs::DirBuilderExt,
        path::{Path, PathBuf},
        rc::Rc,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Mutex,
        },
        time::Duration,
    };
    use tauri::{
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
            .invoke_handler(tauri::generate_handler![crate::ssh_setup::ssh_request])
            .plugin(tauri_plugin_notification::init())
            .setup(move |app| {
                let path = app.path().app_config_dir()?.join("controller-url");
                let resources = app.path().resource_dir()?.join("controller");
                let server = desktop_launcher()?.with_file_name("entropy-server");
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
                        // A failed or timed-out start keeps a persistent,
                        // actionable dialog instead of only stderr.
                        loop {
                            match start_local_with_progress(&server, &resources, &state) {
                                Ok((config, controller, warning)) => {
                                    save_local(&path)?;
                                    app.manage(Mutex::new(Some(controller)));
                                    break (config, true, warning);
                                }
                                Err(err) => match local_startup_failure(&err, true) {
                                    StartupAction::Retry => continue,
                                    StartupAction::Remote(config) => {
                                        config.save(&path)?;
                                        break (config, false, None);
                                    }
                                    StartupAction::Quit => {
                                        app.handle().exit(0);
                                        return Ok(());
                                    }
                                },
                            }
                        }
                    }
                    Choice::Local => loop {
                        // No bundled controller: retrying cannot help here.
                        match local_startup_failure(
                            &io::Error::other(
                                "This desktop build has no bundled controller. Start with --controller URL.",
                            ),
                            false,
                        ) {
                            StartupAction::Remote(config) => {
                                config.save(&path)?;
                                break (config, false, None);
                            }
                            StartupAction::Quit => {
                                app.handle().exit(0);
                                return Ok(());
                            }
                            StartupAction::Retry => continue,
                        }
                    },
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
                // A local controller uses a temporary port that dies on restart.
                // Never prefill that address as a remote selection.
                let current = if local { String::new() } else { config.url().to_string() };
                // A panel that cannot load offers recovery in the window
                // itself. This also covers trayless (portal) installs, where
                // no tray menu exists.
                {
                    let (config1, path1, handle1) =
                        (current.clone(), path.clone(), app.handle().clone());
                    view.connect_load_failed(move |view, _, _, _| {
                        load_failure_dialog(view, config1.clone(), path1.clone(), handle1.clone());
                        false
                    });
                    let (config2, path2, handle2) =
                        (current.clone(), path.clone(), app.handle().clone());
                    view.connect_web_process_terminated(move |view, _| {
                        load_failure_dialog(view, config2.clone(), path2.clone(), handle2.clone());
                    });
                }
                // Tauri's default box has an expanding container for Tauri webviews.
                // Replace it so that unused container cannot take room from our panel.
                native_window.remove(&window.default_vbox()?);
                let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
                native_window.add(&content);
                // The panel keeps the top of the window: when it draws its
                // own title bar, that strip is the drag area. The native
                // chrome packs at the bottom and never covers it.
                content.pack_start(&view, true, true, 0);
                if portals {
                    let change = gtk::Button::with_label("Change controller…");
                    let (handle, saved, address) = (app.handle().clone(), path.clone(), current.clone());
                    change.connect_clicked(move |_| change_controller(handle.clone(), saved.clone(), address.clone()));
                    change.set_halign(gtk::Align::End);
                    content.pack_end(&change, false, false, 0);
                    change.show();
                }
                if let Some(warning) = warning {
                    let banner = gtk::Label::new(Some(&warning));
                    banner.set_line_wrap(true);
                    content.pack_end(&banner, false, false, 8);
                    banner.show();
                }
                if let Some(cookies) = context.cookie_manager() {
                    let ssh = crate::ssh_setup::button(app.handle(), config.clone(), cookies.clone(), local);
                    let controls = crate::foreground::controls(app.handle().clone(), config.clone(), cookies, local, portals);
                    controls.add(&ssh);
                    ssh.show();
                    content.pack_end(&controls, false, false, 0);
                }
                content.show();
                view.show();
                view.load_uri(config.url().as_str());
                let (hide, handle) = (window.clone(), app.handle().clone());
                // The hide note fires once per run; the exit modes have no
                // note, so a trayless install is never told about a tray.
                let explained = Arc::new(AtomicBool::new(false));
                window.on_window_event(move |event| {
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        match close_mode(local, portals) {
                            CloseMode::Quit => handle.exit(0),
                            CloseMode::HideToTray => {
                                let _ = hide.hide();
                                if !explained.swap(true, Ordering::Relaxed) {
                                    let _ = handle
                                        .notification()
                                        .builder()
                                        .title("Entropy")
                                        .body(TRAY_CLOSE_NOTE)
                                        .show();
                                }
                            }
                        }
                    }
                });
                if !portals {
                    let open = MenuItem::with_id(app, "open", "Open Entropy", true, None::<&str>)?;
                    let change = MenuItem::with_id(
                        app,
                        "change",
                        "Change controller…",
                        true,
                        None::<&str>,
                    )?;
                    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
                    let menu = Menu::with_items(app, &[&open, &change, &quit])?;
                    let change_path = path.clone();
                    TrayIconBuilder::with_id("entropy")
                        .icon(tauri::include_image!("icons/tray.png"))
                        .menu(&menu)
                        .tooltip("Entropy")
                        .on_menu_event(move |app, event| match event.id().as_ref() {
                            "open" => {
                                if let Some(window) = app.get_window("panel") {
                                    let _ = window.show();
                                    let _ = window.set_focus();
                                }
                            }
                            "change" => change_controller(app.clone(), change_path.clone(), current.clone()),
                            "quit" => app.exit(0),
                            _ => {}
                        })
                        .build(app)?;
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

    /// What a close request does. The shell keeps running only where a tray
    /// can show it again: a local choice exits because the bundled
    /// controller dies with it, and a trayless (portal) install exits
    /// because no tray exists. Everything else hides into the tray.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum CloseMode {
        HideToTray,
        Quit,
    }

    fn close_mode(local: bool, portals: bool) -> CloseMode {
        if local || portals {
            CloseMode::Quit
        } else {
            CloseMode::HideToTray
        }
    }

    /// The note the hide-to-tray close shows once per run. The Windows
    /// shell carries the same text verbatim; `tests/desktop_chrome.rs`
    /// checks both copies. The exit modes carry no note: an exit needs no
    /// tray explanation, and a trayless install never claims one.
    const TRAY_CLOSE_NOTE: &str = "Entropy keeps running in the tray. Open it from the tray icon, or choose Quit from its menu.";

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

    /// The address syntax every controller URL dialog states once.
    const SYNTAX: &str = "Use an http or https address, for example https://entropy.example. \
        Do not include a user name, password, query or fragment.";

    /// What the local startup failure dialog decided.
    enum StartupAction {
        Retry,
        Remote(Config),
        Quit,
    }

    /// Start the bundled controller while a progress dialog stays on screen.
    /// The wait runs on a worker thread; this loop only pumps the main
    /// context so the dialog keeps painting until the result arrives. Cancel
    /// stops the wait and kills the child, so nothing is left running.
    fn start_local_with_progress(
        server: &Path,
        resources: &Path,
        state: &Path,
    ) -> io::Result<(Config, Local, Option<String>)> {
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let (server, resources, state) = (
            server.to_path_buf(),
            resources.to_path_buf(),
            state.to_path_buf(),
        );
        std::thread::spawn(move || {
            let _ = tx.send(Local::start(&server, &resources, &state, &cancel));
        });
        let progress = gtk::Dialog::builder()
            .title("Entropy")
            .modal(true)
            .decorated(false)
            .build();
        let label = gtk::Label::new(Some("Starting the bundled controller…"));
        progress.content_area().add(&label);
        progress.add_button("Cancel", gtk::ResponseType::Cancel);
        progress.connect_response(move |_, response| {
            if response == gtk::ResponseType::Cancel {
                flag.store(true, Ordering::Relaxed);
            }
        });
        progress.show_all();
        let result = loop {
            match rx.try_recv() {
                Ok(result) => break result,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    break Err(io::Error::other("The startup check stopped unexpectedly."));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
            glib::MainContext::default().iteration(false);
            std::thread::sleep(Duration::from_millis(50));
        };
        unsafe { progress.destroy() };
        result
    }

    /// The persistent failure dialog: the reason, Retry (when retrying can
    /// help), a route to a remote controller, and Quit.
    fn local_startup_failure(error: &io::Error, retryable: bool) -> StartupAction {
        let dialog = gtk::Dialog::builder()
            .title("Entropy: controller failed to start")
            .modal(true)
            .default_width(480)
            .build();
        let form = dialog.content_area();
        form.set_spacing(8);
        form.set_border_width(14);
        let label = gtk::Label::new(Some(&format!(
            "The bundled controller did not start. {error}\n\n{SYNTAX}"
        )));
        label.set_line_wrap(true);
        label.set_xalign(0.0);
        form.pack_start(&label, false, false, 0);
        if retryable {
            dialog.add_button("Retry", gtk::ResponseType::Accept);
        }
        dialog.add_button("Quit", gtk::ResponseType::Cancel);
        dialog.add_button("Use a remote controller…", gtk::ResponseType::Other(1));
        dialog.show_all();
        let action = loop {
            match dialog.run() {
                gtk::ResponseType::Accept if retryable => break StartupAction::Retry,
                gtk::ResponseType::Other(1) => {
                    // Cancelling the remote choice returns to this dialog.
                    if let Some(Choice::Remote(config)) = choose(false, WorkerSandbox::Unsupported)
                    {
                        break StartupAction::Remote(config);
                    }
                }
                _ => break StartupAction::Quit,
            }
        };
        unsafe { dialog.destroy() };
        action
    }

    /// Builds the change-controller form. The entry starts at the current
    /// URL; the syntax note states the address rules once.
    fn build_change_dialog(current: &str) -> (gtk::Dialog, gtk::Entry, gtk::Label) {
        let dialog = gtk::Dialog::builder()
            .title("Change controller")
            .modal(true)
            .default_width(480)
            .build();
        let form = dialog.content_area();
        form.set_spacing(8);
        form.set_border_width(14);
        let label = gtk::Label::new(Some(SYNTAX));
        label.set_line_wrap(true);
        label.set_xalign(0.0);
        let url = gtk::Entry::new();
        url.set_text(current);
        url.set_activates_default(true);
        let error = gtk::Label::new(None);
        error.set_line_wrap(true);
        form.pack_start(&label, false, false, 0);
        form.pack_start(&url, false, false, 0);
        form.pack_start(&error, false, false, 0);
        dialog.add_button("Cancel", gtk::ResponseType::Cancel);
        dialog.add_button("Connect", gtk::ResponseType::Ok);
        dialog.set_default_response(gtk::ResponseType::Ok);
        dialog.show_all();
        (dialog, url, error)
    }

    /// Runs the change-controller loop: a candidate must parse and answer its
    /// auth-state endpoint before it is saved. Cancel keeps the old
    /// selection; a verified candidate is handed to `on_verified`. The probe
    /// runs on the shell's async runtime, which owns the HTTP reactor.
    fn run_change_dialog(
        dialog: gtk::Dialog,
        url: gtk::Entry,
        error: gtk::Label,
        path: PathBuf,
        on_verified: impl FnOnce(Config) + 'static,
    ) {
        // A response can arrive while the probe is in flight and run_future
        // is not listening. A cancelled candidate must never be saved.
        let cancelled = Rc::new(Cell::new(false));
        let flag = cancelled.clone();
        dialog.connect_response(move |dialog, response| {
            if response != gtk::ResponseType::Ok {
                flag.set(true);
                dialog.hide();
            }
        });
        glib::MainContext::default().spawn_local(async move {
            loop {
                if dialog.run_future().await != gtk::ResponseType::Ok {
                    // Cancel keeps the old selection.
                    unsafe { dialog.destroy() };
                    return;
                }
                let config = match Config::parse(&url.text()) {
                    Ok(config) => config,
                    Err(err) => {
                        error.set_text(&err.to_string());
                        continue;
                    }
                };
                let target = config.url().as_str().to_string();
                url.set_sensitive(false);
                dialog.set_response_sensitive(gtk::ResponseType::Ok, false);
                let probe = tauri::async_runtime::spawn(async move {
                    entropy_desktop::verify_controller(&target).await
                });
                let result = probe.await;
                if cancelled.get() {
                    unsafe { dialog.destroy() };
                    return;
                }
                url.set_sensitive(true);
                dialog.set_response_sensitive(gtk::ResponseType::Ok, true);
                match result {
                    Ok(Ok(())) => {
                        if let Err(err) = config.save(&path) {
                            error.set_text(&err.to_string());
                            continue;
                        }
                        unsafe { dialog.destroy() };
                        on_verified(config);
                        return;
                    }
                    Ok(Err(message)) => {
                        error.set_text(&message);
                        continue;
                    }
                    Err(_) => {
                        error.set_text(
                            "Could not verify the controller: the check was interrupted.",
                        );
                        continue;
                    }
                }
            }
        });
    }

    /// Replace the working choice from the tray: the candidate must parse and
    /// answer its auth-state endpoint before the saved file changes. Cancelling
    /// keeps the running selection. A verified switch restarts the shell.
    fn change_controller(app: tauri::AppHandle, path: PathBuf, current: String) {
        let (dialog, url, error) = build_change_dialog(&current);
        run_change_dialog(dialog, url, error, path, move |_| restart_self(&app));
    }

    // An explicitly invoked ELF loader owns /proc/self/exe. Locate the
    // launcher from that path, never from caller-controlled APPDIR or argv.
    fn desktop_launcher() -> io::Result<PathBuf> {
        let exe = std::env::current_exe()?;
        if exe.ends_with("usr/lib/ld-linux-x86-64.so.2") {
            let bin = exe.parent().unwrap().parent().unwrap().join("bin");
            if bin.join("entropy-desktop.real").is_file() {
                return Ok(bin.join("entropy-desktop"));
            }
        }
        Ok(exe)
    }

    /// Start a fresh shell on the saved choice, then exit this one. The exit
    /// path stops the bundled controller like every other close.
    fn restart_self(app: &tauri::AppHandle) {
        if let Ok(exe) = desktop_launcher() {
            let _ = std::process::Command::new(exe).spawn();
        }
        app.exit(0);
    }

    /// Recovery offered when the panel cannot load or its process terminated:
    /// retry the page or replace the saved controller. Works without a tray.
    fn load_failure_dialog(view: &WebView, current: String, path: PathBuf, app: tauri::AppHandle) {
        let dialog = gtk::Dialog::builder()
            .title("Entropy could not load the controller")
            .modal(true)
            .default_width(480)
            .build();
        let label = gtk::Label::new(Some(
            "The controller page did not load. The saved controller may be unreachable. \
             You can retry the page or choose another controller.",
        ));
        label.set_line_wrap(true);
        dialog.content_area().add(&label);
        dialog.add_button("Reload", gtk::ResponseType::Accept);
        dialog.add_button("Change controller…", gtk::ResponseType::Apply);
        dialog.add_button("Close", gtk::ResponseType::Cancel);
        let view2 = view.clone();
        let (app2, path2) = (app.clone(), path.clone());
        dialog.connect_response(move |d, response| {
            unsafe { d.destroy() };
            match response {
                gtk::ResponseType::Accept => view2.reload(),
                gtk::ResponseType::Apply => {
                    change_controller(app2.clone(), path2.clone(), current.clone());
                }
                _ => {}
            }
        });
        dialog.show_all();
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
        let syntax = gtk::Label::new(Some(SYNTAX));
        syntax.set_line_wrap(true);
        syntax.set_xalign(0.0);
        let error = gtk::Label::new(None);
        error.set_line_wrap(true);
        form.pack_start(&label, false, false, 0);
        form.pack_start(&url, false, false, 0);
        form.pack_start(&syntax, false, false, 0);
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

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::time::Duration;
        use tiny_http::{Header, Response, Server};

        // The close matrix: only a remote mode with a tray hides into it.
        // The local choice and the trayless (portal) install exit.
        #[test]
        fn close_mode_exits_without_a_tray_and_hides_only_with_one() {
            assert_eq!(close_mode(false, false), CloseMode::HideToTray);
            for (local, portals) in [(true, false), (false, true), (true, true)] {
                assert_eq!(
                    close_mode(local, portals),
                    CloseMode::Quit,
                    "local={local} portals={portals} must exit"
                );
            }
        }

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
                        .recv_timeout(std::time::Duration::from_secs(60))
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
            change_controller_dialog_rejects_invalid_and_cancel_keeps_selection();
            crate::foreground::tests::foreground_control_uses_webkit_session_and_only_scoped_counts(
            );
            crate::foreground::tests::foreground_transient_failure_degrades_and_failed_mute_keeps_choices(
            );
        }

        // The change-controller form is driven under Xvfb on the bridge
        // test's GTK thread: an invalid URL shows the syntax error and keeps
        // the dialog open; Cancel verifies and saves nothing, so the old
        // selection survives. GTK cannot be initialized independently on two
        // test worker threads in the same process.
        pub(crate) fn change_controller_dialog_rejects_invalid_and_cancel_keeps_selection() {
            let dir = std::env::temp_dir().join(format!("entropy-change-{}", std::process::id()));
            fs::create_dir_all(&dir).expect("create temp dir");
            let path = dir.join("controller-url");
            let (dialog, entry, error) = build_change_dialog("http://current.test");
            assert_eq!(
                entry.text(),
                "http://current.test",
                "the current URL is pre-filled"
            );
            let verified = Rc::new(Cell::new(false));
            let flag = verified.clone();
            let (dialog2, entry2, error2, path2) =
                (dialog.clone(), entry.clone(), error.clone(), path.clone());
            run_change_dialog(dialog2, entry2, error2, path2, move |_| flag.set(true));
            let runner = glib::MainLoop::new(None, false);
            let (press, typed) = (dialog.clone(), entry.clone());
            glib::timeout_add_local_once(Duration::from_millis(200), move || {
                typed.set_text("not a url");
                press.response(gtk::ResponseType::Ok);
            });
            let (cancel, shown, clock, seen) = (
                dialog.clone(),
                error.clone(),
                runner.clone(),
                Rc::new(Cell::new(false)),
            );
            let record = seen.clone();
            glib::timeout_add_local_once(Duration::from_millis(900), move || {
                record.set(!shown.text().is_empty());
                cancel.response(gtk::ResponseType::Cancel);
                clock.quit();
            });
            runner.run();
            assert!(
                seen.get(),
                "an invalid URL must show an error in the dialog"
            );
            assert!(!verified.get(), "cancel must not verify or save");
            assert!(!path.exists(), "cancel must not save a new controller URL");
            let _ = fs::remove_dir_all(dir);
        }
    }
}
