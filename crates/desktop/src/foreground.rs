//! Native foreground polling only. Nothing from this module enters the page.
use crate::foreground_guard::current;
use entropy_client::{Auth, Client, ForegroundRegistration};
use entropy_desktop::Config;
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
        self.mutes.set_sensitive(true);
        self.poll_existing(epoch, install).await;
    }

    async fn poll_existing(&self, epoch: u64, install: Install) {
        let Install {
            client,
            cookie,
            reg,
        } = install;
        let mut seen = HashSet::new();
        while self.epoch.get() == epoch {
            let (request, id) = (client.clone(), reg.registration_id.clone());
            let response =
                tauri::async_runtime::spawn(async move { request.foreground_inbox(&id).await })
                    .await;
            let token = self.cookie().await;
            if self.epoch.get() != epoch {
                return;
            }
            let Ok(Ok(inbox)) = response else {
                return self.stop("Foreground inbox unavailable. Enable to retry.");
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
            let fresh = unread.difference(&seen).count();
            self.label(
                &format!("Eligible unread: {}", unread.len()),
                Some(unread.len()),
            );
            // Do not place private card text or paths on the lock screen.
            if fresh > 0 {
                (self.notify)(fresh);
            }
            seen = unread;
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
        if projects.is_empty() {
            list.add(&gtk::Label::new(Some("No projects available.")));
        }
        let choices = projects
            .into_iter()
            .map(|p| {
                let check = gtk::CheckButton::with_label(&p.name);
                check.set_active(install.reg.muted_projects.contains(&p.id));
                list.add(&check);
                (p.id, check)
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
        // Pause the previous poll before changing mutes. Its response cannot
        // update the tray or issue a notice after this generation change.
        let next = epoch + 1;
        let ids = choices
            .into_iter()
            .filter(|(_, c)| c.is_active())
            .map(|(id, _)| id)
            .collect::<Vec<_>>();
        let mut prior = install.reg.muted_projects.clone();
        prior.sort();
        let mut ordered = ids.clone();
        ordered.sort();
        if prior == ordered {
            return;
        }
        self.epoch.set(next);
        self.label("Updating muted projects…", None);
        let (client, id) = (install.client.clone(), install.reg.registration_id.clone());
        let updated =
            tauri::async_runtime::spawn(async move { client.foreground_mutes(&id, &ids).await })
                .await;
        if self.epoch.get() != next {
            return;
        }
        if !matches!(updated,Ok(Ok(ref r)) if r.controller_id==install.reg.controller_id && r.registration_id==install.reg.registration_id)
        {
            return self.stop("Could not save muted projects.");
        }
        self.poll_existing(next, install).await;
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
}
