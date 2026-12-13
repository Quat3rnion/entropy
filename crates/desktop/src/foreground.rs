//! Native foreground polling only. Nothing from this module enters the page.
use crate::foreground_guard::{current, session_holds};
use entropy_client::{Auth, Client, ForegroundRegistration, Project};
use entropy_desktop::{Config, NotificationBackoff};
use gtk::prelude::*;
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tauri::AppHandle;
use tauri_plugin_notification::NotificationExt;
use webkit2gtk::{gio, glib, CookieManager, CookieManagerExt};

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(i64::MAX, |t| t.as_secs() as i64)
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
    client: Client,
    cookie: String,
    reg: ForegroundRegistration,
}

#[derive(Clone)]
struct Panel {
    config: Arc<Config>,
    cookies: CookieManager,
    local: bool,
    tray: Rc<dyn Fn(&str, Option<usize>)>,
    notify: Rc<dyn Fn(usize)>,
    toggle: gtk::ToggleButton,
    status: gtk::Label,
    mutes: gtk::Button,
    epoch: Rc<Cell<u64>>,
    install: Rc<RefCell<Option<Install>>>,
    /// Notice ids already delivered for the current registration. It survives
    /// a mute-save poll restart so the same ids are never delivered twice, and
    /// is cleared only when a fresh registration starts.
    seen: Rc<RefCell<HashSet<String>>>,
    /// False while the local registration snapshot may not mirror the server
    /// (a PUT committed with a lost response): the no-change skip must not
    /// fire against an untrusted snapshot.
    snapshot_trusted: Rc<Cell<bool>>,
}

impl Panel {
    async fn cookie(&self) -> Option<String> {
        let mut url = self.config.url().clone();
        url.path_segments_mut()
            .ok()?
            .pop_if_empty()
            .extend(["api", "foreground", "registrations"]);
        let jar = self.cookies.cookies_future(url.as_str()).await.ok()?;
        let mut matches = jar.into_iter().filter_map(|mut c| {
            if c.name().as_deref() != Some("entropy_session") {
                return None;
            }
            Some(
                (c.is_http_only()
                    && c.domain().as_deref() == url.host_str()
                    && c.path().as_deref() == Some("/"))
                .then(|| c.value().map(|v| v.to_string()))
                .flatten()
                .filter(|v| !v.is_empty()),
            )
        });
        let first = matches.next()??;
        matches.next().is_none().then_some(first)
    }

    fn label(&self, text: &str, count: Option<usize>) {
        self.status.set_text(text);
        (self.tray)(text, count);
    }

    fn stop(&self, text: &str) {
        self.toggle.set_active(false);
        self.label(text, None);
    }

    async fn run(&self, epoch: u64) {
        let cookie = self.cookie().await;
        if self.epoch.get() != epoch {
            return;
        }
        let Some(cookie) = cookie else {
            return self.stop("Sign in to enable notifications.");
        };
        let auth = Auth::SessionCookie(&cookie);
        let url = self.config.url().as_str();
        let client = if self.local {
            Client::loopback(url, auth)
        } else {
            Client::new(url, auth)
        };
        let Ok(client) = client else {
            return self.stop("Controller unavailable.");
        };
        let request = client.clone();
        let result =
            tauri::async_runtime::spawn(async move { request.enable_foreground().await }).await;
        let Ok(Ok(reg)) = result else {
            if self.epoch.get() == epoch {
                self.stop("Could not enable foreground notifications.");
            }
            return;
        };
        let unchanged = self.cookie().await.as_ref() == Some(&cookie);
        if !unchanged || self.epoch.get() != epoch {
            revoke(client, reg.registration_id);
            if self.epoch.get() == epoch {
                self.stop("Session changed.");
            }
            return;
        }
        let install = Install {
            client,
            cookie,
            reg,
        };
        *self.install.borrow_mut() = Some(install.clone());
        // A fresh registration starts a fresh delivery memory.
        self.seen.borrow_mut().clear();
        self.snapshot_trusted.set(true);
        self.mutes.set_sensitive(true);
        self.poll_existing(epoch, install).await;
    }

    async fn poll_existing(&self, epoch: u64, install: Install) {
        let Install {
            client,
            cookie,
            reg,
        } = install;
        let mut backoff = NotificationBackoff::default();
        while self.epoch.get() == epoch {
            let (request, id) = (client.clone(), reg.registration_id.clone());
            let response =
                tauri::async_runtime::spawn(async move { request.foreground_inbox(&id).await })
                    .await;
            let token = self.cookie().await;
            if self.epoch.get() != epoch {
                return;
            }
            // A failed read is an authority loss or a transient failure: only
            // the authority ends the install. A transient failure degrades
            // the tray and retries with backoff — but never with stale
            // credentials: a changed or missing session, or an expired
            // registration, ends the install even through an outage.
            let inbox = match response {
                Ok(Ok(inbox)) => {
                    let _ = backoff.after_result(true);
                    inbox
                }
                Ok(Err(error)) if authority_lost(&error) => {
                    return self.stop("Session ended. Enable to resume.");
                }
                _ => {
                    if !session_holds(token.as_deref(), &cookie, reg.expires_at, now()) {
                        return self.stop("Session changed. Enable to resume.");
                    }
                    let wait = backoff.after_result(false);
                    self.label("Inbox unavailable. Retrying…", None);
                    glib::timeout_future(wait).await;
                    continue;
                }
            };
            let r = inbox.registration;
            if !current(
                (epoch, &cookie, &reg.controller_id, &reg.registration_id),
                (
                    self.epoch.get(),
                    token.as_deref().unwrap_or(""),
                    &r.controller_id,
                    &r.registration_id,
                ),
                r.expires_at.min(reg.expires_at),
                now(),
            ) {
                return self.stop("Session or registration changed.");
            }
            if let Some(install) = self.install.borrow_mut().as_mut() {
                install.reg = r;
            }
            let unread: HashSet<_> = inbox
                .notifications
                .iter()
                .filter(|n| !n.read)
                .map(|n| n.id.clone())
                .collect();
            // The delivered-id memory survives a mute-save poll restart; a
            // late response from a dead generation cannot write it.
            let fresh = {
                let seen = self.seen.borrow();
                unread.difference(&seen).count()
            };
            self.label(
                &format!("Eligible unread: {}", unread.len()),
                Some(unread.len()),
            );
            // Do not place private card text or paths on the lock screen.
            if fresh > 0 {
                (self.notify)(fresh);
            }
            *self.seen.borrow_mut() = unread;
            glib::timeout_future(Duration::from_secs(5)).await;
        }
    }

    async fn preferences(&self) {
        let Some(install) = self.install.borrow().clone() else {
            return;
        };
        let epoch = self.epoch.get();
        let client = install.client.clone();
        let result = tauri::async_runtime::spawn(async move { client.projects().await }).await;
        if self.cookie().await.as_ref() != Some(&install.cookie) || self.epoch.get() != epoch {
            return;
        }
        let Ok(Ok(projects)) = result else {
            self.status.set_text("Could not load projects.");
            return;
        };
        // A failed save must not lose the user's choices: rebuild the form
        // with the last choices and an explicit retry. The running poll and
        // the registration stay untouched until the write persists.
        let mut kept: Option<Vec<String>> = None;
        let mut failure: Option<String> = None;
        loop {
            let prechecked = kept
                .clone()
                .unwrap_or_else(|| install.reg.muted_projects.clone());
            let (dialog, choices) = self.mute_dialog(&projects, &prechecked, failure.as_deref());
            // Close a dialog containing project names immediately on logout/disable.
            let d = dialog.clone();
            let changed = self
                .toggle
                .connect_toggled(move |_| d.response(gtk::ResponseType::Cancel));
            dialog.show_all();
            let save = dialog.run_future().await == gtk::ResponseType::Ok;
            self.toggle.disconnect(changed);
            dialog.close();
            if !save
                || self.cookie().await.as_ref() != Some(&install.cookie)
                || self.epoch.get() != epoch
            {
                return;
            }
            let ids = choices
                .iter()
                .filter(|(_, c)| c.is_active())
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>();
            let mut prior = install.reg.muted_projects.clone();
            prior.sort();
            let mut ordered = ids.clone();
            ordered.sort();
            // The no-change skip is only sound while the local snapshot is
            // known to mirror the server. A PUT that committed with a lost
            // response makes it untrusted: write anyway so the server
            // converges on what the user chose.
            if self.snapshot_trusted.get() && prior == ordered {
                return;
            }
            self.label("Updating muted projects…", None);
            let (client, id) = (install.client.clone(), install.reg.registration_id.clone());
            // The payload rides into the request task; the kept choices stay
            // here so a failed save can offer the retry.
            let payload = ids.clone();
            let updated =
                tauri::async_runtime::spawn(
                    async move { client.foreground_mutes(&id, &payload).await },
                )
                .await;
            if self.cookie().await.as_ref() != Some(&install.cookie) || self.epoch.get() != epoch {
                return;
            }
            match updated {
                Ok(Ok(reg))
                    if reg.controller_id == install.reg.controller_id
                        && reg.registration_id == install.reg.registration_id =>
                {
                    // Pause the previous poll before changing mutes. Its
                    // response cannot update the tray or issue a notice
                    // after this generation change.
                    let next = epoch + 1;
                    self.epoch.set(next);
                    if let Some(stored) = self.install.borrow_mut().as_mut() {
                        stored.reg = reg.clone();
                    }
                    self.snapshot_trusted.set(true);
                    let install = Install {
                        client: install.client,
                        cookie: install.cookie,
                        reg,
                    };
                    self.poll_existing(next, install).await;
                    return;
                }
                Ok(Err(error)) if authority_lost(&error) => {
                    return self.stop("Session ended. Enable to resume.");
                }
                // Transient failure: keep the choices and offer one explicit
                // retry; delivery continues with the saved mutes. The local
                // snapshot is no longer trusted: this PUT may have committed
                // with a lost response.
                _ => {
                    self.snapshot_trusted.set(false);
                    failure = Some(
                        "Could not save muted projects. Your choices are kept; select Save to retry."
                            .to_string(),
                    );
                    kept = Some(ids);
                }
            }
        }
    }

    fn mute_dialog(
        &self,
        projects: &[Project],
        prechecked: &[String],
        failure: Option<&str>,
    ) -> (gtk::Dialog, Vec<(String, gtk::CheckButton)>) {
        let dialog = gtk::Dialog::builder()
            .title("Mute projects for this install")
            .modal(true)
            .build();
        if let Some(window) = self
            .toggle
            .toplevel()
            .and_then(|w| w.downcast::<gtk::Window>().ok())
        {
            dialog.set_transient_for(Some(&window));
        }
        dialog.add_button("Cancel", gtk::ResponseType::Cancel);
        dialog.add_button("Save", gtk::ResponseType::Ok);
        let search = gtk::SearchEntry::new();
        search.set_placeholder_text(Some("Find a project"));
        dialog.content_area().add(&search);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let scroll = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        scroll.set_min_content_height(160);
        scroll.add(&list);
        dialog.content_area().add(&scroll);
        if let Some(failure) = failure {
            let note = gtk::Label::new(Some(failure));
            note.set_wrap(true);
            dialog.content_area().add(&note);
        }
        if projects.is_empty() {
            list.add(&gtk::Label::new(Some("No projects available.")));
        }
        let choices = projects
            .iter()
            .map(|p| {
                let check = gtk::CheckButton::with_label(&p.name);
                check.set_active(prechecked.contains(&p.id));
                list.add(&check);
                (p.id.clone(), check)
            })
            .collect::<Vec<_>>();
        let buttons = choices.iter().map(|(_, b)| b.clone()).collect::<Vec<_>>();
        search.connect_search_changed(move |entry| {
            let query = entry.text().to_lowercase();
            for b in &buttons {
                b.set_visible(
                    b.label()
                        .unwrap_or_default()
                        .to_lowercase()
                        .contains(&query),
                );
            }
        });
        (dialog, choices)
    }
}

fn revoke(client: Client, id: String) {
    tauri::async_runtime::spawn(async move {
        let _ = client.disable_foreground(&id).await;
    });
}

fn portal(body: &str) {
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>) else {
        return;
    };
    let fields = glib::VariantDict::new(None);
    fields.insert("title", "Entropy");
    fields.insert("body", body);
    let args = glib::Variant::tuple_from_iter(["foreground".to_variant(), fields.end()]);
    bus.call(
        "org.freedesktop.portal.Desktop".into(),
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.Notification",
        "AddNotification",
        Some(&args),
        None,
        gio::DBusCallFlags::NONE,
        3000,
        None::<&gio::Cancellable>,
        |_| {},
    );
}

pub(crate) fn controls(
    app: AppHandle,
    config: Arc<Config>,
    cookies: CookieManager,
    local: bool,
    portals: bool,
) -> gtk::Box {
    let tray_app = app.clone();
    let tray = Rc::new(move |text: &str, count: Option<usize>| {
        if let Some(tray) = tray_app.tray_by_id("entropy") {
            let _ = tray.set_tooltip(Some(format!("Entropy · {text}")));
            let _ = tray.set_title(count.map(|n| n.to_string()));
        }
    });
    let notify = Rc::new(move |fresh| {
        let body = format!("New items needing attention: {fresh}");
        if portals {
            portal(&body);
        } else {
            let _ = app
                .notification()
                .builder()
                .title("Entropy")
                .body(body)
                .show();
        }
    });
    panel(config, cookies, local, tray, notify)
}

fn panel(
    config: Arc<Config>,
    cookies: CookieManager,
    local: bool,
    tray: Rc<dyn Fn(&str, Option<usize>)>,
    notify: Rc<dyn Fn(usize)>,
) -> gtk::Box {
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let panel = Panel {
        config,
        cookies: cookies.clone(),
        local,
        tray,
        notify,
        toggle: gtk::ToggleButton::with_label("Notify while running"),
        mutes: gtk::Button::with_label("Mute projects"),
        status: gtk::Label::new(Some("Off")),
        epoch: Rc::default(),
        install: Rc::default(),
        seen: Rc::default(),
        snapshot_trusted: Rc::new(Cell::new(true)),
    };
    panel.mutes.set_sensitive(false);
    bar.add(&panel.toggle);
    bar.add(&panel.mutes);
    bar.add(&panel.status);
    bar.show_all();
    let p = panel.clone();
    panel.toggle.connect_toggled(move |button| {
        let epoch = p.epoch.get() + 1;
        p.epoch.set(epoch);
        p.mutes.set_sensitive(false);
        if let Some(install) = p.install.borrow_mut().take() {
            revoke(install.client, install.reg.registration_id);
        }
        if button.is_active() {
            p.label("Connecting…", None);
            let p = p.clone();
            glib::MainContext::default().spawn_local(async move {
                p.run(epoch).await;
            });
        } else {
            p.label("Off", None);
        }
    });
    let p = panel.clone();
    cookies.connect_changed(move |_| {
        if p.toggle.is_active() {
            p.stop("Session cookies changed. Enable to resume.");
        }
    });
    let p = panel.clone();
    panel.mutes.connect_clicked(move |_| {
        let p = p.clone();
        glib::MainContext::default().spawn_local(async move {
            p.preferences().await;
        });
    });
    bar
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;
    use tiny_http::{Header, Response, Server};
    use webkit2gtk::{WebContext, WebContextExt, WebView, WebViewExt};

    // Run on the native bridge test's GTK thread; GTK cannot be initialized
    // independently on two Rust test worker threads in the same process.
    pub(crate) fn foreground_control_uses_webkit_session_and_only_scoped_counts() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let api = std::thread::spawn(move || {
            let reg = json!({"controller_id":"controller","registration_id":"install","expires_at":now()+120,"muted_projects":[]});
            for (method, path) in [
                ("GET", "/"),
                ("POST", "/api/foreground/registrations"),
                ("GET", "/api/foreground/registrations/install/notifications"),
                ("DELETE", "/api/foreground/registrations/install"),
            ] {
                let req = server
                    .recv_timeout(Duration::from_secs(12))
                    .unwrap()
                    .expect(path);
                assert_eq!((req.method().as_str(), req.url()), (method, path));
                if path == "/" {
                    req.respond(
                        Response::from_string("<title>ready</title>")
                            .with_header(Header::from_bytes("Content-Type", "text/html").unwrap())
                            .with_header(
                                Header::from_bytes(
                                    "Set-Cookie",
                                    "entropy_session=test; HttpOnly; SameSite=Strict; Path=/",
                                )
                                .unwrap(),
                            ),
                    )
                    .unwrap();
                } else {
                    assert!(req
                        .headers()
                        .iter()
                        .any(|h| h.field.equiv("Cookie")
                            && h.value.as_str() == "entropy_session=test"));
                    let value = match method {
                        "POST" => reg.clone(),
                        "GET" => {
                            json!({"registration":reg,"notifications":[{"id":"n","read":false,"title":"private","body":"secret"}]})
                        }
                        _ => json!({"revoked":true}),
                    };
                    req.respond(Response::from_string(value.to_string()))
                        .unwrap();
                }
            }
        });
        let ctx = WebContext::new_ephemeral();
        let cookies = ctx.cookie_manager().unwrap();
        let view = WebView::with_context(&ctx);
        view.load_uri(&base);
        let main = glib::MainContext::default();
        let displays = Rc::new(Cell::new(0));
        let sink = displays.clone();
        let count = Rc::new(Cell::new(None));
        let tray = count.clone();
        let config = Arc::new(Config::parse(&base).unwrap());
        main.block_on(async {
            for _ in 0..120 {
                if !cookies.cookies_future(&base).await.unwrap().is_empty() {
                    break;
                }
                glib::timeout_future(Duration::from_millis(50)).await;
            }
            let bar = panel(
                config,
                cookies,
                true,
                Rc::new(move |_, n| tray.set(n)),
                Rc::new(move |n| sink.set(n)),
            );
            let toggle = bar.children()[0]
                .clone()
                .downcast::<gtk::ToggleButton>()
                .unwrap();
            assert!(!toggle.is_active());
            toggle.set_active(true);
            for _ in 0..120 {
                if displays.get() > 0 {
                    break;
                }
                glib::timeout_future(Duration::from_millis(50)).await;
            }
            assert_eq!(displays.get(), 1);
            assert_eq!(count.get(), Some(1));
            toggle.set_active(false);
            assert_eq!(count.get(), None);
        });
        api.join().unwrap();
    }

    /// A transient inbox failure degrades the tray but keeps delivery alive;
    /// an auth rejection stops it immediately; a failed mute save keeps the
    /// form open with the choices, and one explicit retry persists them.
    pub(crate) fn foreground_transient_failure_degrades_and_failed_mute_keeps_choices() {
        const INBOX: &str = "/api/foreground/registrations/install/notifications";
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let api = std::thread::spawn(move || {
            let reg = |muted: &[&str]| json!({"controller_id":"controller","registration_id":"install","expires_at":now()+120,"muted_projects":muted});
            let inbox = |registration: serde_json::Value, notifications: serde_json::Value| json!({"registration":registration,"notifications":notifications});
            let step = |method: &str, path: &str, body: String, status: Option<u16>| {
                let req = server
                    .recv_timeout(Duration::from_secs(30))
                    .unwrap()
                    .expect(path);
                assert_eq!((req.method().as_str(), req.url()), (method, path));
                let mut response = Response::from_string(body);
                if let Some(code) = status {
                    response = response.with_status_code(code);
                }
                req.respond(response).unwrap();
            };
            let req = server
                .recv_timeout(Duration::from_secs(30))
                .unwrap()
                .unwrap();
            assert_eq!((req.method().as_str(), req.url()), ("GET", "/"));
            req.respond(
                Response::from_string("<title>ready</title>")
                    .with_header(Header::from_bytes("Content-Type", "text/html").unwrap())
                    .with_header(
                        Header::from_bytes(
                            "Set-Cookie",
                            "entropy_session=test; HttpOnly; SameSite=Strict; Path=/",
                        )
                        .unwrap(),
                    ),
            )
            .unwrap();
            // Phase A: enable, a transient 503, recovery with one unread,
            // then an auth rejection.
            step(
                "POST",
                "/api/foreground/registrations",
                reg(&[]).to_string(),
                None,
            );
            step("GET", INBOX, String::new(), Some(503));
            step(
                "GET",
                INBOX,
                inbox(
                    reg(&[]),
                    json!([{"id":"n1","read":false,"title":"t","body":"b"}]),
                )
                .to_string(),
                None,
            );
            step("GET", INBOX, String::new(), Some(401));
            step(
                "DELETE",
                "/api/foreground/registrations/install",
                json!({"revoked":true}).to_string(),
                None,
            );
            // Phase B: re-enable, one clean poll, the project list, a failed
            // save and its single retry.
            step(
                "POST",
                "/api/foreground/registrations",
                reg(&[]).to_string(),
                None,
            );
            step("GET", INBOX, inbox(reg(&[]), json!([])).to_string(), None);
            step(
                "GET",
                "/api/projects",
                json!([{"id":"proj","name":"Project"}]).to_string(),
                None,
            );
            for (attempt, status) in [(0u16, 503u16), (1, 200u16)] {
                let mut req = server
                    .recv_timeout(Duration::from_secs(30))
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    (req.method().as_str(), req.url()),
                    ("PUT", "/api/foreground/registrations/install/mutes")
                );
                let mut body = String::new();
                req.as_reader().read_to_string(&mut body).unwrap();
                assert_eq!(
                    body,
                    json!({"muted_projects":["proj"]}).to_string(),
                    "the kept choice is sent, and the retry sends it exactly once"
                );
                let response = if attempt == 0 {
                    Response::from_string(String::new()).with_status_code(status)
                } else {
                    Response::from_string(reg(&["proj"]).to_string())
                };
                req.respond(response).unwrap();
            }
            // The resumed poll runs until the test toggles off.
            loop {
                let req = server
                    .recv_timeout(Duration::from_secs(30))
                    .unwrap()
                    .expect("tail");
                if req.method().as_str() == "DELETE" {
                    assert_eq!(req.url(), "/api/foreground/registrations/install");
                    req.respond(Response::from_string(json!({"revoked":true}).to_string()))
                        .unwrap();
                    break;
                }
                assert_eq!((req.method().as_str(), req.url()), ("GET", INBOX));
                req.respond(Response::from_string(
                    inbox(reg(&["proj"]), json!([])).to_string(),
                ))
                .unwrap();
            }
        });
        let ctx = WebContext::new_ephemeral();
        let cookies = ctx.cookie_manager().unwrap();
        let view = WebView::with_context(&ctx);
        view.load_uri(&base);
        let main = glib::MainContext::default();
        let tray_log: Rc<RefCell<Vec<(String, Option<usize>)>>> = Rc::default();
        let log = tray_log.clone();
        let tray = Rc::new(move |text: &str, count: Option<usize>| {
            log.borrow_mut().push((text.to_string(), count))
        });
        let displays = Rc::new(Cell::new(0usize));
        let sink = displays.clone();
        let notify = Rc::new(move |fresh: usize| sink.set(sink.get() + fresh));
        let config = Arc::new(Config::parse(&base).unwrap());
        main.block_on(async {
            for _ in 0..120 {
                if !cookies.cookies_future(&base).await.unwrap().is_empty() {
                    break;
                }
                glib::timeout_future(Duration::from_millis(50)).await;
            }
            let bar = panel(config, cookies, true, tray, notify);
            let toggle = bar.children()[0]
                .clone()
                .downcast::<gtk::ToggleButton>()
                .unwrap();
            let mutes = bar.children()[1].clone().downcast::<gtk::Button>().unwrap();
            assert!(!toggle.is_active());
            assert!(!mutes.is_sensitive(), "the mute form needs a registration");
            toggle.set_active(true);
            // A transient inbox failure degrades the tray; delivery survives.
            wait_for("the degraded tray", || {
                let log = tray_log.borrow();
                log.iter()
                    .any(|(text, count)| text.contains("Retrying") && count.is_none())
            })
            .await;
            assert!(
                toggle.is_active(),
                "a transient failure must not disable delivery"
            );
            assert!(
                mutes.is_sensitive(),
                "a transient failure keeps the registration usable"
            );
            // Recovery: the next poll delivers the one unread item.
            wait_for("the recovered inbox", || {
                let log = tray_log.borrow();
                log.iter().any(|(_, count)| matches!(count, Some(1)))
            })
            .await;
            assert_eq!(displays.get(), 1);
            // An auth rejection stops delivery immediately.
            wait_for("the auth-loss stop", || !toggle.is_active()).await;
            assert!(tray_log
                .borrow()
                .last()
                .unwrap()
                .0
                .contains("Session ended"));
            assert_eq!(displays.get(), 1, "no delivery after the auth loss");
            // Re-enable and exercise the failed-save retry.
            let before = tray_log.borrow().len();
            toggle.set_active(true);
            wait_for("the second registration", || mutes.is_sensitive()).await;
            wait_for("the first poll of the new registration", || {
                let log = tray_log.borrow();
                log.iter()
                    .skip(before)
                    .any(|(text, _)| text.starts_with("Eligible unread: 0"))
            })
            .await;
            use glib::translate::ToGlibPtr;
            mutes.emit_by_name::<()>("clicked", &[]);
            let first = wait_until("the mute form", || find_mute_dialog()).await;
            let first_ptr: *mut gtk::ffi::GtkDialog = first.to_glib_none().0;
            // The user checks the project before saving.
            let mut first_checks = Vec::new();
            find_checkboxes(
                &first.content_area().upcast_ref::<gtk::Widget>(),
                &mut first_checks,
            );
            assert_eq!(first_checks.len(), 1, "the project is listed");
            first_checks[0].set_active(true);
            first.response(gtk::ResponseType::Ok);
            // The failed save rebuilds the form with the choice still checked.
            let second = wait_until("the kept choices", || {
                find_mute_dialog().filter(|dialog| {
                    let ptr: *mut gtk::ffi::GtkDialog = dialog.to_glib_none().0;
                    ptr != first_ptr
                })
            })
            .await;
            let mut checks = Vec::new();
            find_checkboxes(
                &second.content_area().upcast_ref::<gtk::Widget>(),
                &mut checks,
            );
            assert_eq!(checks.len(), 1, "the kept choice is the only checkbox");
            assert!(
                checks[0].is_active(),
                "a failed save keeps the choice checked"
            );
            // The retry persists and the resumed poll runs: wait for the
            // resumed poll's own tray state before touching the toggle. The
            // old poll can contribute at most one stray tick inside the
            // commit window, so two further entries prove the resumed poll
            // ran.
            let entries_before = {
                let log = tray_log.borrow();
                log.iter()
                    .filter(|(text, _)| text.starts_with("Eligible unread"))
                    .count()
            };
            second.response(gtk::ResponseType::Ok);
            wait_for("the resumed poll", || {
                let log = tray_log.borrow();
                log.iter()
                    .filter(|(text, _)| text.starts_with("Eligible unread"))
                    .count()
                    > entries_before + 1
            })
            .await;
            assert!(toggle.is_active(), "a successful save keeps delivery on");
            toggle.set_active(false);
            assert_eq!(displays.get(), 1, "the resumed poll delivers nothing new");
        });
        api.join().unwrap();
    }

    async fn wait_for(what: &str, mut probe: impl FnMut() -> bool) {
        for _ in 0..600 {
            if probe() {
                return;
            }
            glib::timeout_future(Duration::from_millis(50)).await;
        }
        panic!("timed out waiting for {what}");
    }

    async fn wait_until<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
        for _ in 0..600 {
            if let Some(value) = probe() {
                return value;
            }
            glib::timeout_future(Duration::from_millis(50)).await;
        }
        panic!("timed out waiting for {what}");
    }

    fn find_mute_dialog() -> Option<gtk::Dialog> {
        for window in gtk::Window::list_toplevels() {
            if let Ok(dialog) = window.downcast::<gtk::Dialog>() {
                if dialog.title().as_deref() == Some("Mute projects for this install") {
                    return Some(dialog);
                }
            }
        }
        None
    }

    fn find_checkboxes(widget: &gtk::Widget, found: &mut Vec<gtk::CheckButton>) {
        if let Some(check) = widget.downcast_ref::<gtk::CheckButton>() {
            found.push(check.clone());
        }
        if let Some(container) = widget.downcast_ref::<gtk::Container>() {
            for child in container.children() {
                find_checkboxes(&child, found);
            }
        }
    }
}
