//! The Windows shell: a WebView2 panel hosted in a plain Tauri window.
//!
//! The window carries no Tauri webview, so the panel never receives Tauri
//! IPC, scripts or tokens. The panel reaches the shell only through the
//! numeric window bridge ([`entropy_desktop::window_bridge`]). WebView2 has
//! no script worlds, so the native side enforces the origin and the fixed
//! code table instead of world isolation. Per Microsoft docs, the
//! webview-level `WebMessageReceived` event fires only for the top-level
//! document; a child-frame post goes to `CoreWebView2Frame.WebMessageReceived`,
//! which the shell never registers, so frame posts are dropped. The handler
//! checks the sender URI (`args.Source`) and the current top URI, and both
//! must be the controller origin.
//!
//! Parity notes against the Linux shell:
//! - The OS title bar stays on until the panel registers its own.
//! - Navigation off the controller origin is reverted once; only
//!   user-initiated web links reach the system browser. A frame navigation
//!   that cannot be cancelled fails closed and reverts the panel.
//! - The bundled controller gets a private WebView2 profile with no proxy.
//! - WebView2 applies no CSP to remote pages; the origin checks and the
//!   bridge are the enforcement.
//! - The mute form exists like on Linux, as a Tauri-IPC window; the
//!   controller startup warning reaches the user through the notification
//!   channel, because the panel window has no native area for a banner.

use crate::local::Local;
use entropy_desktop::{
    window_bridge::{self, Edge, Load, Message, TitleBar, WindowCommand},
    Config, NotificationBackoff,
};
use std::{
    cell::RefCell,
    collections::HashSet,
    error::Error,
    fs, io,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem},
    tray::TrayIconBuilder,
    Manager, WindowEvent,
};
use tauri_plugin_notification::NotificationExt;
use url::Url;
use webview2_com::{
    take_pwstr, AddScriptToExecuteOnDocumentCreatedCompletedHandler,
    CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, DownloadStartingEventHandler,
    GetCookiesCompletedHandler, Microsoft::Web::WebView2::Win32::*,
    NavigationCompletedEventHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, PermissionRequestedEventHandler, ProcessFailedEventHandler,
    SourceChangedEventHandler, WebMessageReceivedEventHandler, WebResourceRequestedEventHandler,
};
use windows::{
    core::{Interface, BOOL, HSTRING, PCWSTR, PWSTR},
    Win32::{
        Foundation::{E_POINTER, RECT},
        UI::Shell::ShellExecuteW,
        UI::WindowsAndMessaging::SW_SHOWNORMAL,
    },
};

enum Choice {
    Local,
    Remote(Config),
}

/// What a close request does. Windows always provides a tray; only the
/// local choice exits, because the bundled controller dies with the shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseMode {
    HideToTray,
    Quit,
}

fn close_mode(local: bool) -> CloseMode {
    if local {
        CloseMode::Quit
    } else {
        CloseMode::HideToTray
    }
}

/// The note the hide-to-tray close shows once per run. The Linux shell
/// carries the same text verbatim; `tests/desktop_chrome.rs` checks both
/// copies. The local exit carries no note: it needs no tray explanation.
const TRAY_CLOSE_NOTE: &str =
    "Entropy keeps running in the tray. Open it from the tray icon, or choose Quit from its menu.";

/// The choice the setup form saved before it closed.
#[derive(Default)]
struct Pending(Mutex<Option<Choice>>);

/// The bundled controller while it runs.
struct LocalController(Mutex<Option<Local>>);

pub fn run() -> Result<(), Box<dyn Error>> {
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
        .invoke_handler(tauri::generate_handler![
            crate::ssh_setup::ssh_request,
            setup_connect,
            setup_local,
            setup_cancel,
            setup_state,
            startup_error,
            startup_retry,
            startup_remote,
            startup_cancel,
            mutes_load,
            mutes_save,
            mutes_close
        ])
        .setup(move |app| {
            app.manage(Pending::default());
            app.manage(StartupFailure::default());
            app.manage(StartupCancel::default());
            app.manage(SetupGeneration::default());
            let path = app.path().app_config_dir()?.join("controller-url");
            let choice = match supplied {
                Some(choice) => Some(choice),
                None => match fs::read_to_string(&path) {
                    Ok(value) if value.trim() == "local" => Some(Choice::Local),
                    Ok(value) => Some(Choice::Remote(Config::parse(&value)?)),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => None,
                    Err(err) => return Err(err.into()),
                },
            };
            match choice {
                Some(Choice::Local) => start_local_async(app.handle())?,
                Some(choice) => {
                    let failed = failed_choice(&choice);
                    let cancel = Arc::new(AtomicBool::new(false));
                    if let Err(error) = start_panel(app.handle().clone(), choice, &cancel) {
                        // A failed startup keeps a persistent, actionable
                        // window instead of only stderr.
                        open_startup_error(app.handle(), failed, error.to_string())?;
                    }
                }
                None => setup_window(app)?,
            }
            Ok(())
        })
        .build(tauri::generate_context!())?
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                if let Some(local) = app.try_state::<LocalController>() {
                    local.0.lock().expect("local controller lock").take();
                }
            }
        });
    Ok(())
}

/// First run without a saved choice: the form window decides, and the panel
/// starts on the main thread when that window is destroyed.
fn setup_window(app: &tauri::App) -> tauri::Result<()> {
    open_setup_window(app.handle(), "Set up Entropy")
}

/// Opens the choice form. The same form serves the first run and the tray
/// action that replaces a working choice; only the title differs.
fn open_setup_window(app: &tauri::AppHandle, title: &str) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window("setup") {
        let _ = window.set_focus();
        return Ok(());
    }
    let window = tauri::webview::WebviewWindowBuilder::new(
        app,
        "setup",
        tauri::WebviewUrl::App("setup.html".into()),
    )
    .title(title)
    .inner_size(480.0, 340.0)
    .resizable(false)
    .center()
    .build()?;
    // Every freshly built form starts a new generation: submissions bound to
    // an older generation are stale once this window exists.
    app.state::<SetupGeneration>().next();
    let app = app.clone();
    window.on_window_event(move |event| {
        if !matches!(event, WindowEvent::Destroyed) {
            return;
        }
        let choice = app
            .try_state::<Pending>()
            .and_then(|pending| pending.0.lock().expect("pending choice lock").take());
        match choice {
            Some(Choice::Local) => {
                // The bundled start runs off the main thread behind the
                // progress window; failures open the error window there.
                if let Err(error) = start_local_async(&app) {
                    eprintln!("Entropy desktop: {error}");
                    app.exit(1);
                }
            }
            Some(choice) => {
                let failed = failed_choice(&choice);
                let cancel = Arc::new(AtomicBool::new(false));
                match start_panel(app.clone(), choice, &cancel) {
                    Ok(()) => {
                        if let Some(window) = app.get_webview_window("startup-error") {
                            let _ = window.close();
                        }
                    }
                    Err(error) => {
                        if let Err(error) = open_startup_error(&app, failed, error.to_string()) {
                            eprintln!("Entropy desktop: {error}");
                            app.exit(1);
                        }
                    }
                }
            }
            // A cancelled change or a cancelled remote pick returns to the
            // window that is still open. A cancelled first run exits. The
            // panel is a plain Window with a raw WebView2, not a Tauri
            // webview window, so it must be looked up as a window.
            None => {
                if app.get_window("panel").is_none()
                    && app.get_webview_window("startup-error").is_none()
                    && app.get_webview_window("startup-progress").is_none()
                {
                    app.exit(0);
                }
            }
        }
    });
    Ok(())
}

/// One generation per opened setup form. A submission is bound to the
/// generation it started in: after a cancel-and-reopen the late result of an
/// older probe must not save or restart, even though a form exists.
#[derive(Default)]
struct SetupGeneration(AtomicU64);

impl SetupGeneration {
    fn next(&self) -> u64 {
        self.0.fetch_add(1, Ordering::SeqCst) + 1
    }
    fn current(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
    fn stale(&self, generation: u64) -> bool {
        self.current() != generation
    }
}

#[tauri::command]
async fn setup_connect(app: tauri::AppHandle, url: String) -> Result<(), String> {
    let config = Config::parse(&url).map_err(|error| error.to_string())?;
    if app.get_window("panel").is_some() {
        // Replacing a working choice: verify the candidate before the write.
        let generation = app.state::<SetupGeneration>().current();
        entropy_desktop::verify_controller(config.url().as_str()).await?;
        // The form must still be the one this submission started in: a
        // cancel (or a newer form) during the verification makes this late
        // result stale, and it must not save or restart.
        let generations = app.state::<SetupGeneration>();
        if generations.stale(generation) || app.get_webview_window("setup").is_none() {
            return Ok(());
        }
        let path = app
            .path()
            .app_config_dir()
            .map_err(|error| error.to_string())?
            .join("controller-url");
        config.save(&path).map_err(|error| error.to_string())?;
        if let Some(window) = app.get_webview_window("setup") {
            let _ = window.close();
        }
        restart_self(&app);
        return Ok(());
    }
    store_choice(&app, Choice::Remote(config))
}

#[tauri::command]
async fn setup_local(app: tauri::AppHandle) -> Result<(), String> {
    let (server, resources) = controller_layout(&app).map_err(|error| error.to_string())?;
    if !(server.is_file() && resources.join("web/index.html").is_file()) {
        return Err(
            "This desktop build has no bundled controller. Start with --controller URL.".into(),
        );
    }
    if app.get_window("panel").is_some() {
        // The saved choice changes only once the fresh shell starts the
        // bundled controller successfully: a failed switch keeps the working
        // choice and starts no child process here.
        if let Some(window) = app.get_webview_window("setup") {
            let _ = window.close();
        }
        restart_self_with(&app, &["--local"]);
        return Ok(());
    }
    store_choice(&app, Choice::Local)
}

/// Closes the form without a choice; the shell exits like a dialog cancel.
#[tauri::command]
fn setup_cancel(app: tauri::AppHandle) {
    app.state::<SetupGeneration>().next();
    if let Some(window) = app.get_webview_window("setup") {
        let _ = window.close();
    }
}

/// The choice that failed to start, kept for the Retry action of the startup
/// error window. The remote URL stays a plain string; the retry re-parses it.
enum FailedChoice {
    Local,
    Remote(String),
}

fn failed_choice(choice: &Choice) -> FailedChoice {
    match choice {
        Choice::Local => FailedChoice::Local,
        Choice::Remote(config) => FailedChoice::Remote(config.url().as_str().to_string()),
    }
}

/// The recorded startup failure, read by the error window.
#[derive(Default)]
struct StartupFailure(Mutex<Option<(FailedChoice, String)>>);

/// The cancel flag of a start in flight, set by the startup_cancel command.
#[derive(Default)]
struct StartupCancel(Mutex<Option<Arc<AtomicBool>>>);

/// Stops a start in flight: the worker reaps the child and reports the
/// failure window, so nothing keeps running.
#[tauri::command]
fn startup_cancel(app: tauri::AppHandle) {
    if let Some(flag) = app
        .state::<StartupCancel>()
        .0
        .lock()
        .expect("cancel lock")
        .clone()
    {
        flag.store(true, Ordering::Relaxed);
    }
}

/// Gives the error window its reason.
#[tauri::command]
fn startup_error(app: tauri::AppHandle) -> Result<String, String> {
    let state = app.state::<StartupFailure>();
    let guard = state.0.lock().expect("startup failure lock");
    match guard.as_ref() {
        Some((_, reason)) => Ok(reason.clone()),
        None => Err("No startup failure recorded.".to_string()),
    }
}

/// Retries the failed start in place. A local start runs off the main
/// thread behind the progress window; a failed bundled start already stopped
/// its child process. The command is async: synchronous WebView2 window
/// creation on the main thread can deadlock the Windows shell.
#[tauri::command]
async fn startup_retry(app: tauri::AppHandle) -> Result<(), String> {
    {
        let state = app.state::<StartupCancel>();
        if state.0.lock().expect("cancel lock").is_some() {
            return Err("A start is already running.".into());
        }
    }
    let failed = app
        .state::<StartupFailure>()
        .0
        .lock()
        .expect("startup failure lock")
        .take()
        .map(|(failed, _)| failed)
        .ok_or_else(|| "No startup failure recorded.".to_string())?;
    match failed {
        FailedChoice::Local => start_local_async(&app).map_err(|error| error.to_string()),
        FailedChoice::Remote(url) => {
            let choice = Choice::Remote(Config::parse(&url).map_err(|error| error.to_string())?);
            // The retry record must survive the move into start_panel.
            let retry = failed_choice(&choice);
            let cancel = Arc::new(AtomicBool::new(false));
            // The raw WebView2 and its thread-local bridge belong to the UI
            // thread, not the async command executor.
            let handle = app.clone();
            app.run_on_main_thread(move || match start_panel(handle.clone(), choice, &cancel) {
                Ok(()) => {
                    if let Some(window) = handle.get_webview_window("startup-error") {
                        let _ = window.close();
                    }
                }
                Err(error) => {
                    if let Err(err) = open_startup_error(&handle, retry, error.to_string()) {
                        eprintln!("Entropy desktop: {err}");
                    }
                }
            })
            .map_err(|error| error.to_string())
        }
    }
}

/// Starts the bundled controller off the main thread so the progress window
/// keeps responding. Cancel stops the wait and the worker reaps the child;
/// the result returns to the main thread, which opens the panel or the
/// failure window.
fn start_local_async(app: &tauri::AppHandle) -> tauri::Result<()> {
    let cancel = Arc::new(AtomicBool::new(false));
    *app.state::<StartupCancel>().0.lock().expect("cancel lock") = Some(cancel.clone());
    if app.get_webview_window("startup-progress").is_none() {
        let progress = tauri::webview::WebviewWindowBuilder::new(
            app,
            "startup-progress",
            tauri::WebviewUrl::App("startup-progress.html".into()),
        )
        .title("Starting Entropy")
        .inner_size(420.0, 220.0)
        .resizable(false)
        .center()
        .build()?;
        let flag = cancel.clone();
        progress.on_window_event(move |event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                // Leave the window alive until the worker has reaped the child.
                // Programmatic destroy on successful startup is not a cancel.
                api.prevent_close();
                flag.store(true, Ordering::Relaxed);
            }
        });
    }
    let (server, resources) = controller_layout(app)?;
    let state = app.path().app_data_dir()?.join("controller");
    fs::create_dir_all(&state)?;
    let (worker, app2) = (app.clone(), app.clone());
    std::thread::spawn(move || {
        let result = Local::start(&server, &resources, &state, &cancel);
        let _ = worker.run_on_main_thread(move || {
            let result = if cancel.load(Ordering::Relaxed) {
                drop(result);
                Err(io::Error::other("Startup canceled."))
            } else {
                result
            };
            let outcome: Result<(), String> = match result {
                Ok((config, controller, warning)) => match app2.path().app_config_dir() {
                    Ok(dir) => {
                        let path = dir.join("controller-url");
                        // The child is retained only once the panel is up:
                        // a failure drops it with the window and frees the
                        // state lock for a retry.
                        let outcome = start_panel_window(app2.clone(), config, true, warning)
                            .map_err(|error| error.to_string())
                            .and_then(|()| {
                                save_local(&path).map_err(|error| error.to_string())?;
                                app2.manage(LocalController(Mutex::new(Some(controller))));
                                Ok(())
                            });
                        if outcome.is_err() {
                            rollback_panel(&app2);
                        }
                        outcome
                    }
                    Err(error) => Err(error.to_string()),
                },
                Err(error) => Err(error.to_string()),
            };
            match outcome {
                Ok(()) => {
                    if let Some(window) = app2.get_webview_window("startup-error") {
                        let _ = window.close();
                    }
                }
                Err(reason) => {
                    if let Err(error) = open_startup_error(&app2, FailedChoice::Local, reason) {
                        eprintln!("Entropy desktop: {error}");
                        app2.exit(1);
                    }
                }
            }
            *app2.state::<StartupCancel>().0.lock().expect("cancel lock") = None;
            // Install the successor window before destroying the last window.
            if let Some(window) = app2.get_webview_window("startup-progress") {
                let _ = window.destroy();
            }
        });
    });
    Ok(())
}

/// Opens the choice form from the startup error window. Async for the same
/// WebView2 reason as [`startup_retry`].
#[tauri::command]
async fn startup_remote(app: tauri::AppHandle) -> Result<(), String> {
    open_setup_window(&app, "Change controller").map_err(|error| error.to_string())
}

/// Shows the persistent startup failure window. Closing it ends the shell;
/// any bundled child is already stopped by the exit path.
fn open_startup_error(
    app: &tauri::AppHandle,
    failed: FailedChoice,
    reason: String,
) -> tauri::Result<()> {
    *app.state::<StartupFailure>()
        .0
        .lock()
        .expect("startup failure lock") = Some((failed, reason.clone()));
    if let Some(window) = app.get_webview_window("startup-error") {
        let _ = window.set_focus();
        return Ok(());
    }
    let window = tauri::webview::WebviewWindowBuilder::new(
        app,
        "startup-error",
        tauri::WebviewUrl::App("startup-error.html".into()),
    )
    .title("Entropy could not start")
    .inner_size(480.0, 320.0)
    .resizable(false)
    .center()
    .build()?;
    let app = app.clone();
    window.on_window_event(move |event| {
        // A programmatic destroy after a successful recovery must not exit;
        // only a teardown with no panel and no progress window ends the
        // shell. The panel is a plain Window, not a Tauri webview window.
        if matches!(event, WindowEvent::Destroyed)
            && app.get_window("panel").is_none()
            && app.get_webview_window("startup-progress").is_none()
        {
            app.exit(1);
        }
    });
    Ok(())
}

/// Starts a fresh shell on the saved choice, then exits this one. The exit
/// path stops the bundled controller like every other close.
fn restart_self(app: &tauri::AppHandle) {
    restart_self_with(app, &[]);
}

fn restart_self_with(app: &tauri::AppHandle, args: &[&str]) {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).args(args).spawn();
    }
    app.exit(0);
}

/// Tells the form whether this build stages a bundled controller.
#[tauri::command]
fn setup_state(app: tauri::AppHandle) -> Result<bool, String> {
    let (server, resources) = controller_layout(&app).map_err(|error| error.to_string())?;
    Ok(server.is_file() && resources.join("web/index.html").is_file())
}

/// Opens the mute form. It is a Tauri-IPC window like the setup form; the
/// panel window never receives Tauri scripts.
fn open_mutes_window(app: &tauri::AppHandle) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window("mutes") {
        let _ = window.set_focus();
        return Ok(());
    }
    tauri::webview::WebviewWindowBuilder::new(
        app,
        "mutes",
        tauri::WebviewUrl::App("mutes.html".into()),
    )
    .title("Mute projects for this install")
    .inner_size(480.0, 420.0)
    .center()
    .build()?;
    Ok(())
}

fn close_mutes_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("mutes") {
        let _ = window.close();
    }
}

/// The state the mute form needs: project id and name only, never the
/// private paths, and the mutes of the current registration.
#[tauri::command]
async fn mutes_load(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    let (config, install, epoch) = {
        let fg = app.state::<Arc<Foreground>>();
        let install = fg
            .install
            .lock()
            .expect("install lock")
            .clone()
            .ok_or("Notifications are off.")?;
        (fg.config.clone(), install, fg.epoch.load(Ordering::SeqCst))
    };
    let projects = install
        .client
        .projects()
        .await
        .map_err(|_| "Could not load projects.")?;
    // Parity with the Linux dialog: the session must not change while the
    // list loads, and a newer generation owns the state.
    if read_session_cookie(&app, &config).as_ref() != Some(&install.cookie)
        || app.state::<Arc<Foreground>>().epoch.load(Ordering::SeqCst) != epoch
    {
        return Err("Session changed.".into());
    }
    let projects: Vec<serde_json::Value> = projects
        .into_iter()
        .map(|project| serde_json::json!({"id": project.id, "name": project.name}))
        .collect();
    Ok(serde_json::json!({
        "projects": projects,
        "muted": install.reg.muted_projects,
    }))
}

/// Saves the selected mutes for this installation. The form closes only
/// once the write persisted: a failed save keeps the form open with the
/// user's choices so one explicit retry can still save them. The previous
/// poll keeps running until the write succeeds; its response cannot update
/// the tray after the generation change on success.
#[tauri::command]
async fn mutes_save(app: tauri::AppHandle, projects: Vec<String>) -> Result<(), String> {
    let (install, epoch, stale) = {
        let fg = app.state::<Arc<Foreground>>();
        let install = fg
            .install
            .lock()
            .expect("install lock")
            .clone()
            .ok_or("Notifications are off.")?;
        (
            install,
            fg.epoch.load(Ordering::SeqCst),
            fg.mutes_stale.load(Ordering::SeqCst),
        )
    };
    let config = app.state::<Arc<Foreground>>().config.clone();
    if read_session_cookie(&app, &config).as_ref() != Some(&install.cookie)
        || app.state::<Arc<Foreground>>().epoch.load(Ordering::SeqCst) != epoch
    {
        return Err("Session changed.".into());
    }
    let mut prior = install.reg.muted_projects.clone();
    prior.sort();
    let mut ordered = projects.clone();
    ordered.sort();
    // The no-change skip is only sound while the local snapshot is known to
    // mirror the server: a PUT that committed with a lost response makes it
    // untrusted, so write anyway and let the reply re-anchor the snapshot.
    if !stale && prior == ordered {
        // Nothing changed: skip the write, like the Linux dialog.
        close_mutes_window(&app);
        return Ok(());
    }
    let updated = install
        .client
        .foreground_mutes(&install.reg.registration_id, &projects)
        .await;
    let fg = app.state::<Arc<Foreground>>();
    if fg.epoch.load(Ordering::SeqCst) != epoch {
        // A newer generation owns the state: the late write result must not
        // touch the tray, the form or the registration.
        return Ok(());
    }
    let reg = match updated {
        Ok(reg)
            if reg.controller_id == install.reg.controller_id
                && reg.registration_id == install.reg.registration_id =>
        {
            reg
        }
        Err(error) if authority_lost(&error) => {
            fg.stop("Session ended. Enable to resume.");
            return Err("Session ended. Enable to resume.".into());
        }
        // Transient failure: the form stays open with the kept choices and
        // delivery continues with the saved mutes. This PUT may have
        // committed with a lost response, so the snapshot is untrusted until
        // a write confirms server state.
        _ => {
            fg.mutes_stale.store(true, Ordering::SeqCst);
            return Err("Could not save muted projects.".into());
        }
    };
    // Commit the generation only while this save still owns it: a
    // concurrent toggle or stop owns a newer generation, and this late
    // success must not resume delivery.
    let next = epoch + 1;
    if fg
        .epoch
        .compare_exchange(epoch, next, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Ok(());
    }
    fg.mutes_stale.store(false, Ordering::SeqCst);
    (fg.tray)("Updating muted projects…", None);
    if let Some(stored) = fg.install.lock().expect("install lock").as_mut() {
        stored.reg = reg.clone();
    }
    let install = Install {
        client: install.client,
        cookie: install.cookie,
        reg,
    };
    let fg: Arc<Foreground> = {
        let fg = app.state::<Arc<Foreground>>();
        (*fg).clone()
    };
    tauri::async_runtime::spawn(async move { poll(fg, next, install).await });
    // The form closes only once the write persisted.
    close_mutes_window(&app);
    Ok(())
}

/// Closes the mute form without a write.
#[tauri::command]
fn mutes_close(app: tauri::AppHandle) {
    close_mutes_window(&app);
}

fn store_choice(app: &tauri::AppHandle, choice: Choice) -> Result<(), String> {
    let pending = app
        .try_state::<Pending>()
        .ok_or("The setup window is gone.")?;
    *pending.0.lock().expect("pending choice lock") = Some(choice);
    if let Some(window) = app.get_webview_window("setup") {
        let _ = window.close();
    }
    Ok(())
}

fn start_panel(
    app: tauri::AppHandle,
    choice: Choice,
    cancel: &Arc<AtomicBool>,
) -> Result<(), Box<dyn Error>> {
    let path = app.path().app_config_dir()?.join("controller-url");
    let (server, resources) = controller_layout(&app)?;
    let bundled = server.is_file() && resources.join("web/index.html").is_file();
    match choice {
        Choice::Remote(config) => {
            config.save(&path)?;
            let result = start_panel_window(app.clone(), config, false, None);
            if result.is_err() {
                rollback_panel(&app);
            }
            result
        }
        Choice::Local if bundled => {
            let state = app.path().app_data_dir()?.join("controller");
            fs::create_dir_all(&state)?;
            let (config, controller, warning) = Local::start(&server, &resources, &state, cancel)?;
            // The child is retained only once the panel is up: a failed
            // panel destroys its half-built window and drops the child, so
            // the label and the state lock are free for a retry.
            match start_panel_window(app.clone(), config, true, warning) {
                Ok(()) => {
                    if let Err(error) = save_local(&path) {
                        drop(controller);
                        rollback_panel(&app);
                        return Err(error.into());
                    }
                    app.manage(LocalController(Mutex::new(Some(controller))));
                    Ok(())
                }
                Err(error) => {
                    drop(controller);
                    rollback_panel(&app);
                    Err(error)
                }
            }
        }
        Choice::Local => Err(io::Error::other(
            "This desktop build has no bundled controller. Start with --controller URL.",
        )
        .into()),
    }
}

/// Releases a half-built panel: destroys its window so the label is free
/// for a retry. The caller drops any retained child.
fn rollback_panel(app: &tauri::AppHandle) {
    if let Some(window) = app.get_window("panel") {
        let _ = window.destroy();
    }
}

/// Builds the panel window for an already decided controller. It runs on the
/// main thread; the bundled controller itself may have been started on a
/// worker thread (see [`start_local_async`]).
fn start_panel_window(
    app: tauri::AppHandle,
    config: Config,
    local: bool,
    warning: Option<String>,
) -> Result<(), Box<dyn Error>> {
    // Smoke-test diagnostics on stderr; never changes behavior.
    let smoke = std::env::var_os("ENTROPY_DESKTOP_SMOKE").is_some();
    if let Some(ref warning) = warning {
        eprintln!("{warning}");
    }
    let config = Arc::new(config);
    let window = tauri::window::WindowBuilder::new(&app, "panel")
        .title("Entropy")
        .inner_size(1280.0, 800.0)
        .visible(false)
        .build()?;
    // A bundled launch opens a new ephemeral port. Give it a private
    // WebView2 profile that is never used for remote mode.
    let (profile, profile_name) = if local {
        (Config::parse("http://127.0.0.1/")?, "local-panel")
    } else {
        (Config::parse(config.url().as_str())?, "panel")
    };
    let data = profile.private_storage(&app.path().app_data_dir()?.join(profile_name))?;
    let environment = create_environment(&data, local)?;
    let controller = create_controller(&environment, window.hwnd()?)?;
    let webview = unsafe { controller.CoreWebView2()? };
    unsafe {
        let settings = webview.Settings()?;
        settings.SetAreDefaultContextMenusEnabled(false)?;
        settings.SetIsStatusBarEnabled(false)?;
        settings.SetAreDevToolsEnabled(false)?;
        settings.SetIsWebMessageEnabled(true)?;
    }
    // Navigation cancellation alone can race Chromium's network requests.
    // Intercept document loads, including iframe requests, before navigation.
    unsafe {
        let policy = config.clone();
        let denied = environment.CreateWebResourceResponse(
            None,
            403,
            windows::core::w!("Forbidden"),
            windows::core::w!("Cache-Control: no-store"),
        )?;
        webview
            .cast::<ICoreWebView2_22>()?
            .AddWebResourceRequestedFilterWithRequestSourceKinds(
                windows::core::w!("*"),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            )?;
        webview.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |sender, args| {
                let Some(args) = args else {
                    if let Some(view) = sender {
                        view.Stop()?;
                    }
                    return Ok(());
                };
                let mut uri = PWSTR::null();
                let allowed = args.Request().and_then(|req| req.Uri(&mut uri)).is_ok()
                    && window_bridge::navigation_allowed(&policy, &take_pwstr(uri));
                if !allowed {
                    if let Err(err) = args.SetResponse(&denied) {
                        if let Some(view) = sender {
                            view.Stop()?;
                        }
                        return Err(err);
                    }
                }
                Ok(())
            })),
            std::ptr::null_mut(),
        )?;
    }
    // The panel script carries the bridge on WebView2: there are no script
    // worlds, so the native origin and code checks are the enforcement.
    let script = HSTRING::from(window_bridge::page_script(
        &config,
        &app.package_info().version.to_string(),
    ));
    let script_webview = webview.clone();
    unsafe {
        AddScriptToExecuteOnDocumentCreatedCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| {
                script_webview
                    .AddScriptToExecuteOnDocumentCreated(&script, &handler)
                    .map_err(Into::into)
            }),
            Box::new(|error, _| error),
        )?;
    }
    let bar = Rc::new(RefCell::new(TitleBar::default()));
    // Apply a title bar change: the OS decorations first, then tell the page.
    let apply = {
        let (webview, window, controller, bar) = (
            webview.clone(),
            window.clone(),
            controller.clone(),
            bar.clone(),
        );
        Rc::new(move |before: bool| {
            let (decorated, active) = {
                let bar = bar.borrow();
                (bar.decorated(), bar.active())
            };
            if decorated != before {
                let _ = window.set_decorations(decorated);
                update_bounds(&window, &controller);
            }
            send_state(&webview, window.is_maximized().unwrap_or(false), active);
        })
    };
    {
        let (webview, config, bar, window, apply, smoke) = (
            webview.clone(),
            config.clone(),
            bar.clone(),
            window.clone(),
            apply.clone(),
            smoke,
        );
        let sink = webview.clone();
        unsafe {
            webview.add_WebMessageReceived(
                &WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else {
                        return Ok(());
                    };
                    // Sender and current-document checks. Per Microsoft
                    // docs, this webview-level event only fires for the
                    // top-level document; args.Source is the URI of the
                    // document that sent the message. A child-frame post goes
                    // to CoreWebView2Frame.WebMessageReceived, which the
                    // shell never registers, so it is dropped. Both URIs must
                    // be the controller origin; an empty Source fails closed.
                    let mut sender = PWSTR::null();
                    args.Source(&mut sender)?;
                    let sender_uri = take_pwstr(sender);
                    let top_uri = current_source(&sink);
                    if !window_bridge::accepts_sender(&config, Some(&sender_uri))
                        || !window_bridge::accepts_sender(&config, top_uri.as_deref())
                    {
                        if smoke {
                            eprintln!("entropy-smoke: bridge rejected origin");
                        }
                        return Ok(());
                    }
                    // Only a number from the fixed table is read. A string or
                    // object from the page is dropped by type, before any
                    // conversion or copy.
                    let mut json = PWSTR::null();
                    args.WebMessageAsJson(&mut json)?;
                    let text = take_pwstr(json);
                    if text.len() > 8 {
                        if smoke {
                            eprintln!("entropy-smoke: bridge rejected payload");
                        }
                        return Ok(());
                    }
                    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
                        if smoke {
                            eprintln!("entropy-smoke: bridge rejected payload");
                        }
                        return Ok(());
                    };
                    let Some(code) = value.as_f64() else {
                        if smoke {
                            eprintln!("entropy-smoke: bridge rejected payload");
                        }
                        return Ok(());
                    };
                    let Some(message) = Message::from_code(code) else {
                        if smoke {
                            eprintln!("entropy-smoke: bridge rejected code");
                        }
                        return Ok(());
                    };
                    if smoke {
                        eprintln!("entropy-smoke: bridge accepted {code}");
                    }
                    let before = bar.borrow().decorated();
                    // Drop the mutable borrow before callbacks read the bar.
                    let command = bar.borrow_mut().on_message(message);
                    match command {
                        Some(command) => {
                            if smoke {
                                eprintln!("entropy-smoke: bridge command {command:?}");
                            }
                            dispatch_command(&window, command);
                        }
                        None => apply(before),
                    }
                    Ok(())
                })),
                std::ptr::null_mut(),
            )?;
        };
    }
    {
        let (webview, config, bar, apply, smoke) = (
            webview.clone(),
            config.clone(),
            bar.clone(),
            apply.clone(),
            smoke,
        );
        let stopper = webview.clone();
        unsafe {
            webview.add_NavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else {
                        return Ok(());
                    };
                    let mut uri = PWSTR::null();
                    args.Uri(&mut uri)?;
                    let uri = take_pwstr(uri);
                    // Only the controller origin's http(s) URL may navigate at
                    // the top level: an unparseable URL and every other
                    // scheme are refused too, before the document loads. The
                    // trusted document stays as it is, so the title-bar state
                    // does not change.
                    let allowed = window_bridge::navigation_allowed(&config, &uri);
                    if !allowed {
                        match args.SetCancel(true) {
                            Ok(()) => {
                                if smoke {
                                    eprintln!("entropy-smoke: navigation cancelled {uri}");
                                }
                            }
                            Err(error) => {
                                // Fail closed: abort best effort and keep
                                // the completion revert as the last resort.
                                if smoke {
                                    eprintln!(
                                        "entropy-smoke: navigation cancel unsupported {uri}: {error}"
                                    );
                                }
                                let _ = stopper.Stop();
                            }
                        }
                        return Ok(());
                    }
                    let before = bar.borrow().decorated();
                    bar.borrow_mut().on_load(Load::Started);
                    apply(before);
                    Ok(())
                })),
                std::ptr::null_mut(),
            )?;
        };
    }
    {
        let (webview, config, smoke) = (webview.clone(), config.clone(), smoke);
        let stopper = webview.clone();
        unsafe {
            webview.add_FrameNavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else {
                        return Ok(());
                    };
                    // A child frame document only loads for the controller
                    // origin's http(s) URLs; unparseable URLs and every other
                    // scheme are refused before the frame loads.
                    let mut uri = PWSTR::null();
                    args.Uri(&mut uri)?;
                    let uri = take_pwstr(uri);
                    let allowed = window_bridge::navigation_allowed(&config, &uri);
                    if !allowed {
                        match args.SetCancel(true) {
                            Ok(()) => {
                                if smoke {
                                    eprintln!(
                                        "entropy-smoke: frame navigation cancelled {uri}"
                                    );
                                }
                            }
                            Err(error) => {
                                if smoke {
                                    eprintln!(
                                        "entropy-smoke: frame navigation cancel unsupported {uri}: {error}; reverting"
                                    );
                                }
                                // Fail closed: a child frame cannot be
                                // stopped individually once its navigation
                                // started, so the whole panel returns to the
                                // controller origin, like an off-origin
                                // top-level commit. The sender check keeps
                                // the bridge closed either way.
                                let _ = stopper.Stop();
                                let url = HSTRING::from(config.url().as_str());
                                stopper.Navigate(&url)?;
                            }
                        }
                    }
                    Ok(())
                })),
                std::ptr::null_mut(),
            )?;
        };
    }
    {
        let (webview, config, bar, apply) =
            (webview.clone(), config.clone(), bar.clone(), apply.clone());
        let source = webview.clone();
        unsafe {
            webview.add_SourceChanged(
                &SourceChangedEventHandler::create(Box::new(move |_, _| {
                    // An unreadable source fails closed: the document is
                    // treated as untrusted.
                    let trusted =
                        window_bridge::accepts_sender(&config, current_source(&source).as_deref());
                    let before = bar.borrow().decorated();
                    bar.borrow_mut().on_load(Load::Committed { trusted });
                    apply(before);
                    Ok(())
                })),
                std::ptr::null_mut(),
            )?;
        };
    }
    {
        let (webview, config, bar, apply, smoke) = (
            webview.clone(),
            config.clone(),
            bar.clone(),
            apply.clone(),
            smoke,
        );
        let guard = webview.clone();
        let last_trusted = Rc::new(std::cell::Cell::new(false));
        unsafe {
            webview.add_NavigationCompleted(
                &NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else {
                        return Ok(());
                    };
                    let mut success = BOOL::from(false);
                    args.IsSuccess(&mut success)?;
                    if !success.as_bool() {
                        let before = bar.borrow().decorated();
                        bar.borrow_mut().on_load(Load::Failed);
                        apply(before);
                    }
                    // A commit outside the controller origin returns to it
                    // once. The flag clears first, so a redirect chain cannot
                    // loop between the two origins. An unreadable source
                    // fails closed: the commit is treated as untrusted.
                    let trusted =
                        window_bridge::accepts_sender(&config, current_source(&guard).as_deref());
                    if trusted {
                        last_trusted.set(true);
                    } else if last_trusted.replace(false) {
                        if smoke {
                            eprintln!("entropy-smoke: navigation reverted");
                        }
                        let url = HSTRING::from(config.url().as_str());
                        guard.Navigate(&url)?;
                    }
                    Ok(())
                })),
                std::ptr::null_mut(),
            )?;
        };
    }
    {
        let (webview, config) = (webview.clone(), config.clone());
        let opener = webview.clone();
        unsafe {
            webview.add_NewWindowRequested(
                &NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else {
                        return Ok(());
                    };
                    let mut uri = PWSTR::null();
                    args.Uri(&mut uri)?;
                    let target = Url::parse(&take_pwstr(uri)).ok();
                    args.SetHandled(true)?;
                    let Some(target) = target else {
                        return Ok(());
                    };
                    if config.allows(&target) {
                        let url = HSTRING::from(target.as_str());
                        opener.Navigate(&url)?;
                        return Ok(());
                    }
                    // Redirects, scripted navigation and non-web schemes never
                    // reach the system browser. Only a user-activated web link
                    // can.
                    let mut user = BOOL::from(false);
                    args.IsUserInitiated(&mut user)?;
                    if user.as_bool()
                        && matches!(target.scheme(), "http" | "https")
                        && target.username().is_empty()
                        && target.password().is_none()
                    {
                        let open: Vec<u16> =
                            "open".encode_utf16().chain(std::iter::once(0)).collect();
                        let encoded: Vec<u16> = target
                            .as_str()
                            .encode_utf16()
                            .chain(std::iter::once(0))
                            .collect();
                        ShellExecuteW(
                            None,
                            PCWSTR::from_raw(open.as_ptr()),
                            PCWSTR::from_raw(encoded.as_ptr()),
                            None,
                            None,
                            SW_SHOWNORMAL,
                        );
                    }
                    Ok(())
                })),
                std::ptr::null_mut(),
            )?;
        };
    }
    {
        let (bar, apply) = (bar.clone(), apply);
        unsafe {
            webview.add_ProcessFailed(
                &ProcessFailedEventHandler::create(Box::new(move |_, _| {
                    let before = bar.borrow().decorated();
                    bar.borrow_mut().on_load(Load::Terminated);
                    apply(before);
                    Ok(())
                })),
                std::ptr::null_mut(),
            )?;
        };
    }
    {
        let webview = webview.clone();
        unsafe {
            // The panel needs no device permission; every request is denied.
            webview.add_PermissionRequested(
                &PermissionRequestedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else {
                        return Ok(());
                    };
                    args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                    Ok(())
                })),
                std::ptr::null_mut(),
            )?;
            // Downloads never start; the page cannot push files to disk. The
            // event lives on ICoreWebView2_4 in this SDK version; newer
            // runtimes may also raise a FileDownloadStarting event that this
            // SDK does not expose.
            let downloads = webview.cast::<ICoreWebView2_4>()?;
            downloads.add_DownloadStarting(
                &DownloadStartingEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else {
                        return Ok(());
                    };
                    args.SetCancel(true)?;
                    args.SetHandled(true)?;
                    Ok(())
                })),
                std::ptr::null_mut(),
            )?;
        };
    }
    {
        let (controller, app, local) = (SendController(controller.clone()), app.clone(), local);
        let sink = window.clone();
        // The hide note fires once per run; the local exit carries none.
        let explained = Arc::new(AtomicBool::new(false));
        window.on_window_event(move |event| match event {
            WindowEvent::Resized(_) => {
                if let Ok(size) = sink.inner_size() {
                    let bounds = RECT {
                        left: 0,
                        top: 0,
                        right: size.width as i32,
                        bottom: size.height as i32,
                    };
                    controller.set_bounds(bounds);
                }
            }
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                match close_mode(local) {
                    CloseMode::Quit => app.exit(0),
                    CloseMode::HideToTray => {
                        let _ = sink.hide();
                        if !explained.swap(true, Ordering::Relaxed) {
                            let _ = app
                                .notification()
                                .builder()
                                .title("Entropy")
                                .body(TRAY_CLOSE_NOTE)
                                .show();
                        }
                    }
                }
            }
            _ => {}
        });
    }
    // Tray and foreground notifications. Windows has no portal layer; the
    // tray carries the status and the notification plugin raises toasts.
    let open = MenuItem::with_id(&app, "open", "Open Entropy", true, None::<&str>)?;
    let change_item = MenuItem::with_id(&app, "change", "Change controller…", true, None::<&str>)?;
    // Parity with the Linux panel: the mute form belongs to an active
    // registration only, so it starts disabled and register() enables it.
    let mutes_item = MenuItem::with_id(&app, "mutes", "Mute projects…", false, None::<&str>)?;
    let ssh = MenuItem::with_id(&app, "ssh", "SSH connections…", true, None::<&str>)?;
    let notify_item = CheckMenuItem::with_id(
        &app,
        "notify",
        "Notify while running",
        true,
        false,
        None::<&str>,
    )?;
    let quit = MenuItem::with_id(&app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(
        &app,
        &[&open, &change_item, &ssh, &mutes_item, &notify_item, &quit],
    )?;
    let tray_app = app.clone();
    let tray: Arc<dyn Fn(&str, Option<usize>) + Send + Sync> = Arc::new(move |text, count| {
        if let Some(tray) = tray_app.tray_by_id("entropy") {
            let _ = tray.set_tooltip(Some(format!("Entropy · {text}")));
            let _ = tray.set_title(count.map(|n| n.to_string()));
        }
    });
    let notify_app = app.clone();
    let notify: Arc<dyn Fn(usize) + Send + Sync> = Arc::new(move |fresh| {
        let body = format!("New items needing attention: {fresh}");
        let _ = notify_app
            .notification()
            .builder()
            .title("Entropy")
            .body(body)
            .show();
    });
    let foreground = Arc::new(Foreground {
        app: app.clone(),
        config: config.clone(),
        local,
        tray,
        notify,
        toggle: UiToggle(notify_item),
        mutes: UiMutes(mutes_item),
        epoch: AtomicU64::new(0),
        install: Mutex::new(None),
        seen: Mutex::new(HashSet::new()),
        mutes_stale: AtomicBool::new(false),
    });
    let foreground_state = foreground.clone();
    app.manage(foreground);
    app.manage(crate::ssh_setup::Controller::new(config.clone(), local));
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
            "change" => {
                if let Err(error) = open_setup_window(app, "Change controller") {
                    eprintln!("Entropy desktop: {error}");
                }
            }
            "ssh" => crate::ssh_setup::open(app),
            "mutes" => {
                if let Err(error) = open_mutes_window(app) {
                    eprintln!("Entropy desktop: {error}");
                }
            }
            "quit" => app.exit(0),
            "notify" => foreground_state.clone().on_toggle(),
            _ => {}
        })
        .build(&app)?;
    if let Some(warning) = warning.as_ref() {
        // Parity with the Linux banner: the panel window has no native area,
        // so the warning reaches the user through the notification channel.
        let _ = app
            .clone()
            .notification()
            .builder()
            .title("Entropy")
            .body(warning.clone())
            .show();
    }
    update_bounds(&window, &controller);
    unsafe { controller.SetIsVisible(true)? };
    window.show()?;
    let url = HSTRING::from(config.url().as_str());
    PANEL_VIEW.with(|slot| *slot.borrow_mut() = Some(webview.clone()));
    unsafe { webview.Navigate(&url)? };
    Ok(())
}

thread_local! {
    // Only the controller panel (never a setup or mute window) supplies cookies.
    static PANEL_VIEW: RefCell<Option<ICoreWebView2>> = const { RefCell::new(None) };
}

/// The controller handle rides along in the window-event closure, which must
/// be Send. The callback itself runs on the main thread. The method keeps the
/// closure capture on the wrapper, not on the raw COM field.
struct SendController(ICoreWebView2Controller);
unsafe impl Send for SendController {}
unsafe impl Sync for SendController {}

impl SendController {
    fn set_bounds(&self, bounds: RECT) {
        unsafe {
            let _ = self.0.SetBounds(bounds);
        }
    }
}

/// muda dispatches item calls to the main thread; the wrapper only carries
/// the handle across the poll task boundary.
struct UiToggle(CheckMenuItem<tauri::Wry>);
unsafe impl Send for UiToggle {}
unsafe impl Sync for UiToggle {}

/// The mute form item; same wrapper rule as [`UiToggle`].
struct UiMutes(MenuItem<tauri::Wry>);
unsafe impl Send for UiMutes {}
unsafe impl Sync for UiMutes {}

struct Foreground {
    app: tauri::AppHandle,
    config: Arc<Config>,
    local: bool,
    tray: Arc<dyn Fn(&str, Option<usize>) + Send + Sync>,
    notify: Arc<dyn Fn(usize) + Send + Sync>,
    toggle: UiToggle,
    mutes: UiMutes,
    epoch: AtomicU64,
    install: Mutex<Option<Install>>,
    /// Notice ids already delivered for the current registration. It survives
    /// a mute-save poll restart so the same ids are never delivered twice, and
    /// is cleared only when a fresh registration starts.
    seen: Mutex<HashSet<String>>,
    /// True while a PUT may have committed with a lost response: the local
    /// registration snapshot is untrusted and the no-change skip must not
    /// fire until a write confirms server state.
    mutes_stale: AtomicBool,
}

/// Maps a client error to the authority question: only an HTTP rejection or
/// a vanished registration ends the install; everything else is a transient
/// failure the poll may retry.
fn authority_lost(error: &entropy_client::Error) -> bool {
    matches!(
        error,
        entropy_client::Error::Http(status) if crate::foreground_guard::authority_status(*status)
    )
}

#[derive(Clone)]
struct Install {
    client: entropy_client::Client,
    cookie: String,
    reg: entropy_client::ForegroundRegistration,
}

impl Foreground {
    fn label(&self, text: &str, count: Option<usize>) {
        (self.tray)(text, count);
    }

    /// The mute form belongs to an active registration only (parity with
    /// the Linux panel: the button disables on toggle-off and on failure,
    /// and an open form closes immediately).
    fn mute_ui_off(&self) {
        let _ = self.mutes.0.set_enabled(false);
        if let Some(window) = self.app.get_webview_window("mutes") {
            let _ = window.close();
        }
    }

    fn stop(&self, text: &str) {
        // A stopped install owns no generation: invalidate it and drop the
        // registration so a late in-flight response (poll or save) cannot
        // resume delivery while the toggle is unchecked.
        self.epoch.fetch_add(1, Ordering::SeqCst);
        let prior = self.install.lock().expect("install lock").take();
        if let Some(install) = prior {
            revoke(install.client, install.reg.registration_id);
        }
        self.mutes_stale.store(false, Ordering::SeqCst);
        let _ = self.toggle.0.set_checked(false);
        self.mute_ui_off();
        self.label(text, None);
    }

    /// One generation per toggle. A late response from an older generation
    /// cannot touch the tray or issue a notice.
    fn on_toggle(self: Arc<Self>) {
        let epoch = self.epoch.fetch_add(1, Ordering::SeqCst) + 1;
        let prior = self.install.lock().expect("install lock").take();
        if let Some(install) = prior {
            revoke(install.client, install.reg.registration_id);
        }
        if self.toggle.0.is_checked().unwrap_or(false) {
            self.label("Connecting…", None);
            tauri::async_runtime::spawn(async move { register(self, epoch).await });
        } else {
            self.mute_ui_off();
            self.label("Off", None);
        }
    }
}

async fn register(fg: Arc<Foreground>, epoch: u64) {
    let Some(cookie) = read_session_cookie(&fg.app, &fg.config) else {
        return fg.stop("Sign in to enable notifications.");
    };
    if fg.epoch.load(Ordering::SeqCst) != epoch {
        return;
    }
    let auth = entropy_client::Auth::SessionCookie(&cookie);
    let url = fg.config.url().as_str();
    let client = if fg.local {
        entropy_client::Client::loopback(url, auth)
    } else {
        entropy_client::Client::new(url, auth)
    };
    let Ok(client) = client else {
        return fg.stop("Controller unavailable.");
    };
    let Ok(reg) = client.clone().enable_foreground().await else {
        if fg.epoch.load(Ordering::SeqCst) == epoch {
            fg.stop("Could not enable foreground notifications.");
        }
        return;
    };
    let unchanged = read_session_cookie(&fg.app, &fg.config).as_ref() == Some(&cookie);
    if !unchanged || fg.epoch.load(Ordering::SeqCst) != epoch {
        revoke(client, reg.registration_id);
        if fg.epoch.load(Ordering::SeqCst) == epoch {
            fg.stop("Session changed.");
        }
        return;
    }
    let install = Install {
        client,
        cookie,
        reg,
    };
    *fg.install.lock().expect("install lock") = Some(install.clone());
    // A fresh registration starts a fresh delivery memory and snapshot.
    fg.seen.lock().expect("seen lock").clear();
    fg.mutes_stale.store(false, Ordering::SeqCst);
    // Parity with the Linux panel: the mute form unlocks once the
    // registration is stored.
    let _ = fg.mutes.0.set_enabled(true);
    poll(fg, epoch, install).await;
}

async fn poll(fg: Arc<Foreground>, epoch: u64, install: Install) {
    let mut backoff = NotificationBackoff::default();
    while fg.epoch.load(Ordering::SeqCst) == epoch {
        let (client, id) = (install.client.clone(), install.reg.registration_id.clone());
        let response = client.foreground_inbox(&id).await;
        let token = read_session_cookie(&fg.app, &fg.config);
        if fg.epoch.load(Ordering::SeqCst) != epoch {
            return;
        }
        // A failed read is an authority loss or a transient failure: only
        // the authority ends the install. A transient failure degrades the
        // tray and retries with backoff — but never with stale credentials:
        // a changed or missing session, or an expired registration, ends
        // the install even through an outage.
        let inbox = match response {
            Ok(inbox) => {
                let _ = backoff.after_result(true);
                inbox
            }
            Err(error) if authority_lost(&error) => {
                return fg.stop("Session ended. Enable to resume.");
            }
            Err(_) => {
                if !crate::foreground_guard::session_holds(
                    token.as_deref(),
                    &install.cookie,
                    install.reg.expires_at,
                    now(),
                ) {
                    return fg.stop("Session changed. Enable to resume.");
                }
                let wait = backoff.after_result(false);
                fg.label("Inbox unavailable. Retrying…", None);
                tokio::time::sleep(wait).await;
                continue;
            }
        };
        let reg = inbox.registration;
        let prior = &install.reg;
        if !crate::foreground_guard::current(
            (
                epoch,
                &install.cookie,
                &prior.controller_id,
                &prior.registration_id,
            ),
            (
                fg.epoch.load(Ordering::SeqCst),
                token.as_deref().unwrap_or(""),
                &reg.controller_id,
                &reg.registration_id,
            ),
            reg.expires_at.min(prior.expires_at),
            now(),
        ) {
            return fg.stop("Session or registration changed.");
        }
        if let Some(stored) = fg.install.lock().expect("install lock").as_mut() {
            stored.reg = reg.clone();
        }
        let unread: HashSet<String> = inbox
            .notifications
            .iter()
            .filter(|n| !n.read)
            .map(|n| n.id.clone())
            .collect();
        // The delivered-id memory survives a mute-save poll restart; the
        // lock never crosses an await, and a late response from a dead
        // generation cannot write it.
        let fresh = {
            let seen = fg.seen.lock().expect("seen lock");
            unread.difference(&seen).count()
        };
        fg.label(
            &format!("Eligible unread: {}", unread.len()),
            Some(unread.len()),
        );
        // Do not place private card text or paths on the lock screen.
        if fresh > 0 {
            (fg.notify)(fresh);
        }
        *fg.seen.lock().expect("seen lock") = unread;
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

fn revoke(client: entropy_client::Client, id: String) {
    tauri::async_runtime::spawn(async move {
        let _ = client.disable_foreground(&id).await;
    });
}

/// Reads the HttpOnly session cookie from the WebView2 cookie manager. The
/// native call sees what page scripts cannot. Exactly one matching cookie is
/// accepted, like the Linux shell.
///
/// WebView2 objects and their completion handlers live in the main thread's
/// apartment: a Tokio thread has no message pump, so a read issued there
/// never receives its callback. The read is therefore issued on the main
/// thread through [`tauri::AppHandle::run_on_main_thread`], which queues the
/// async call and returns at once; the main thread's event loop dispatches
/// the completion handler. Only the collected result crosses back to the
/// caller, no COM call or destruction happens on the worker, and the main
/// thread is never blocked.
pub(crate) fn read_session_cookie(app: &tauri::AppHandle, config: &Config) -> Option<String> {
    let mut url = config.url().clone();
    url.path_segments_mut()
        .ok()?
        .pop_if_empty()
        .extend(["api", "foreground", "registrations"]);
    let host = url.host_str()?.to_string();
    let smoke = std::env::var_os("ENTROPY_DESKTOP_SMOKE").is_some();
    let (tx, rx) = mpsc::channel();
    let dispatched = app
        .run_on_main_thread(move || {
            let manager = PANEL_VIEW.with(|slot| {
                let view = slot.borrow().as_ref()?.clone();
                unsafe { view.cast::<ICoreWebView2_2>().ok()?.CookieManager().ok() }
            });
            let Some(manager) = manager else {
                // Fail fast instead of holding the caller for the full timeout.
                let _ = tx.send(Err(windows::core::Error::from(E_POINTER)));
                return;
            };
            let uri = HSTRING::from(url.as_str());
            let handler_tx = tx.clone();
            if let Err(error) = unsafe {
                manager.GetCookies(
                    PCWSTR::from_raw(uri.as_ptr()),
                    &GetCookiesCompletedHandler::create(Box::new(move |error_code, cookies| {
                        let result = (|| -> windows::core::Result<Vec<String>> {
                            error_code?;
                            let mut found = Vec::new();
                            if let Some(cookies) = cookies {
                                let mut count = 0;
                                cookies.Count(&mut count)?;
                                for idx in 0..count {
                                    let cookie = cookies.GetValueAtIndex(idx)?;
                                    let mut name = PWSTR::null();
                                    cookie.Name(&mut name)?;
                                    if take_pwstr(name) != "entropy_session" {
                                        continue;
                                    }
                                    let mut value = PWSTR::null();
                                    cookie.Value(&mut value)?;
                                    let value = take_pwstr(value);
                                    let mut domain = PWSTR::null();
                                    cookie.Domain(&mut domain)?;
                                    let domain = take_pwstr(domain);
                                    let mut path = PWSTR::null();
                                    cookie.Path(&mut path)?;
                                    let path = take_pwstr(path);
                                    let mut http_only = BOOL::from(false);
                                    cookie.IsHttpOnly(&mut http_only)?;
                                    if http_only.as_bool()
                                        && domain == host
                                        && path == "/"
                                        && !value.is_empty()
                                    {
                                        found.push(value);
                                    }
                                }
                            }
                            Ok(found)
                        })();
                        let _ = handler_tx.send(result);
                        Ok(())
                    })),
                )
            } {
                // The call failed before the handler could run: report it so
                // the caller does not wait for the full timeout.
                let _ = tx.send(Err(error));
            }
        })
        .is_ok();
    let found = if dispatched {
        rx.recv_timeout(Duration::from_secs(10)).ok()
    } else {
        None
    };
    // Smoke diagnostics name the failure mode only; never the cookie value.
    match found {
        Some(Ok(found)) if found.len() == 1 => {
            if smoke {
                eprintln!("entropy-smoke: session cookie read");
            }
            found.into_iter().next()
        }
        Some(Ok(found)) => {
            if smoke {
                eprintln!("entropy-smoke: session cookie ambiguous: {}", found.len());
            }
            None
        }
        Some(Err(error)) => {
            if smoke {
                eprintln!("entropy-smoke: session cookie read failed: {error}");
            }
            None
        }
        None => {
            if smoke {
                eprintln!("entropy-smoke: session cookie read timed out");
            }
            None
        }
    }
}

fn create_environment(
    user_data: &Path,
    no_proxy: bool,
) -> webview2_com::Result<ICoreWebView2Environment> {
    let (tx, rx) = mpsc::channel();
    let options = CoreWebView2EnvironmentOptions::default();
    if no_proxy {
        // Parity with the Linux local profile: no proxy for the bundled
        // controller.
        unsafe { options.set_additional_browser_arguments("--no-proxy-server".into()) };
    }
    let data = HSTRING::from(user_data.to_string_lossy().as_ref());
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            PCWSTR::from_raw(data.as_ptr()),
            &ICoreWebView2EnvironmentOptions::from(options),
            &CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
                move |error_code, environment| {
                    let result = (|| -> windows::core::Result<ICoreWebView2Environment> {
                        error_code?;
                        environment.ok_or_else(|| windows::core::Error::from(E_POINTER))
                    })();
                    let _ = tx.send(result);
                    Ok(())
                },
            )),
        )?
    };
    webview2_com::wait_with_pump(rx)
        .and_then(|result| result.map_err(webview2_com::Error::WindowsError))
}

fn create_controller(
    environment: &ICoreWebView2Environment,
    parent: windows::Win32::Foundation::HWND,
) -> webview2_com::Result<ICoreWebView2Controller> {
    let (tx, rx) = mpsc::channel();
    let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
        move |error_code, controller| {
            let result = (|| -> windows::core::Result<ICoreWebView2Controller> {
                error_code?;
                controller.ok_or_else(|| windows::core::Error::from(E_POINTER))
            })();
            let _ = tx.send(result);
            Ok(())
        },
    ));
    unsafe { environment.CreateCoreWebView2Controller(parent, &handler)? };
    webview2_com::wait_with_pump(rx)
        .and_then(|result| result.map_err(webview2_com::Error::WindowsError))
}

fn current_source(webview: &ICoreWebView2) -> Option<String> {
    let mut uri = PWSTR::null();
    unsafe { webview.Source(&mut uri).ok()? };
    let uri = take_pwstr(uri);
    (!uri.is_empty()).then_some(uri)
}

fn update_bounds(window: &tauri::Window, controller: &ICoreWebView2Controller) {
    if let Ok(size) = window.inner_size() {
        let bounds = RECT {
            left: 0,
            top: 0,
            right: size.width as i32,
            bottom: size.height as i32,
        };
        unsafe {
            let _ = controller.SetBounds(bounds);
        }
    }
}

fn send_state(webview: &ICoreWebView2, maximized: bool, title_bar: bool) {
    let script = HSTRING::from(window_bridge::state_script(maximized, title_bar));
    unsafe {
        let _ = webview.ExecuteScript(&script, None::<&ICoreWebView2ExecuteScriptCompletedHandler>);
    }
}

fn dispatch_command(window: &tauri::Window, command: WindowCommand) {
    match command {
        WindowCommand::Drag => {
            let _ = window.start_dragging();
        }
        WindowCommand::Minimize => {
            let _ = window.minimize();
        }
        WindowCommand::ToggleMaximize => {
            if window.is_maximized().unwrap_or(false) {
                let _ = window.unmaximize();
            } else {
                let _ = window.maximize();
            }
        }
        // The same path as a close request from the window manager: hide to
        // the tray, or exit in local mode.
        WindowCommand::Close => {
            let _ = window.close();
        }
        WindowCommand::Resize(edge) => {
            let _ = window.start_resize_dragging(match edge {
                Edge::North => tauri_runtime::ResizeDirection::North,
                Edge::South => tauri_runtime::ResizeDirection::South,
                Edge::East => tauri_runtime::ResizeDirection::East,
                Edge::West => tauri_runtime::ResizeDirection::West,
                Edge::NorthEast => tauri_runtime::ResizeDirection::NorthEast,
                Edge::NorthWest => tauri_runtime::ResizeDirection::NorthWest,
                Edge::SouthEast => tauri_runtime::ResizeDirection::SouthEast,
                Edge::SouthWest => tauri_runtime::ResizeDirection::SouthWest,
            });
        }
    }
}

/// The staged controller layout next to the executable.
fn controller_layout(app: &tauri::AppHandle) -> tauri::Result<(PathBuf, PathBuf)> {
    let resources = app.path().resource_dir()?.join("controller");
    let server = std::env::current_exe()?.with_file_name("entropy-server.exe");
    Ok((server, resources))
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

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(i64::MAX, |t| t.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows always has a tray: only the local choice exits.
    #[test]
    fn close_mode_exits_only_for_the_local_choice() {
        assert_eq!(close_mode(true), CloseMode::Quit);
        assert_eq!(close_mode(false), CloseMode::HideToTray);
    }

    /// Existence is not identity: a submission bound to an older setup
    /// generation is rejected even while a newer form is open, so a late
    /// probe result from a cancelled form cannot save or restart.
    #[test]
    fn stale_setup_generation_is_rejected() {
        let generations = SetupGeneration::default();
        let first = generations.next();
        assert!(!generations.stale(first), "a fresh generation is current");
        // The form is cancelled and reopened: a newer generation exists.
        let second = generations.next();
        assert!(
            generations.stale(first),
            "an older generation is stale even while a newer form exists"
        );
        assert!(
            !generations.stale(second),
            "the current generation is fresh"
        );
    }
}
