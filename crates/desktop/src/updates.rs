use entropy_client::{Auth, Client, Error, UpdateCheck, UpdateStatus};
use entropy_desktop::Config;
use gtk::prelude::*;
use std::{cell::RefCell, cmp::Ordering, rc::Rc, sync::Arc};
use webkit2gtk::{glib, CookieManager, CookieManagerExt};

pub(super) fn update_strip(
    cookies: Option<CookieManager>,
    config: Arc<Config>,
    local: bool,
    installed: String,
    open_external: impl Fn(&str) + 'static,
) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.set_border_width(6);
    let status = gtk::Label::new(None);
    status.set_xalign(0.0);
    status.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let check = gtk::Button::with_label("Check for updates");
    let notes = gtk::LinkButton::with_label("", "GitHub release notes");
    notes.set_no_show_all(true);
    notes.connect_activate_link(move |notes| {
        if notes.is_visible() {
            if let Some(url) = notes.uri() {
                open_external(&url);
            }
        }
        glib::Propagation::Stop
    });
    row.pack_start(&status, true, true, 0);
    row.pack_start(&check, false, false, 0);
    row.pack_start(&notes, false, false, 0);
    row.show_all();

    let strip = Rc::new(UpdateStrip {
        cookies: cookies.as_ref().map(|cookies| cookies.downgrade()),
        config,
        local,
        installed,
        status,
        notes,
        check: check.downgrade(),
        rejected_session: RefCell::new(None),
    });
    if let Some(cookies) = cookies {
        let strip = Rc::downgrade(&strip);
        cookies.connect_changed(move |_| {
            if let Some(strip) = strip.upgrade() {
                strip.start(Check::SignIn);
            }
        });
    }
    strip.start(Check::Startup);
    check.connect_clicked(move |_| strip.start(Check::Manual));
    row
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Check {
    Startup,
    Manual,
    SignIn,
}

struct UpdateStrip {
    cookies: Option<glib::WeakRef<CookieManager>>,
    config: Arc<Config>,
    local: bool,
    installed: String,
    status: gtk::Label,
    notes: gtk::LinkButton,
    check: glib::WeakRef<gtk::Button>,
    // Set only after the startup GET returns 401. The inner value is the
    // rejected cookie, if any. A new session consumes this one-time retry.
    rejected_session: RefCell<Option<Option<String>>>,
}

impl UpdateStrip {
    fn start(self: &Rc<Self>, kind: Check) {
        let Some(check) = self.check.upgrade().filter(|button| button.is_sensitive()) else {
            return;
        };
        if kind == Check::SignIn {
            if self.rejected_session.borrow().is_none() {
                return;
            }
        } else {
            self.begin(&check);
        }
        let strip = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let refresh = kind == Check::Manual;
            let token = session_cookie(
                strip.cookies.as_ref().and_then(glib::WeakRef::upgrade),
                &strip.config,
                refresh,
            )
            .await;
            if kind == Check::SignIn {
                // Several changed signals can overlap. Only the first new
                // session may start a check, and never during a manual check.
                if !check.is_sensitive() || !strip.take_retry(token.as_deref()) {
                    return;
                }
                strip.begin(&check);
            } else if refresh {
                // A manual check with the new cookie takes the place of the retry.
                strip.take_retry(token.as_deref());
            }
            let startup_token = (kind == Check::Startup).then(|| token.clone());
            let result = fetch(strip.config.clone(), strip.local, refresh, token).await;
            if matches!(result, Err(Error::Http(401))) {
                if let Some(rejected) = startup_token {
                    strip.rejected_session.replace(Some(rejected));
                }
            }
            let (message, url) = describe(result, &strip.installed);
            set_status(&strip.status, &strip.installed, &message);
            if let Some(url) = url {
                strip.notes.set_uri(&url);
                strip.notes.show();
            }
            check.set_sensitive(true);
            if kind != Check::SignIn {
                // A cookie can arrive while a request is in progress. Read it
                // once more if a retry is pending; do not poll any endpoint.
                strip.start(Check::SignIn);
            }
        });
    }

    fn begin(&self, check: &gtk::Button) {
        check.set_sensitive(false);
        self.notes.hide();
        set_status(&self.status, &self.installed, "Checking for updates");
    }

    fn take_retry(&self, token: Option<&str>) -> bool {
        let mut pending = self.rejected_session.borrow_mut();
        if token.is_some() && pending.as_ref().is_some_and(|old| old.as_deref() != token) {
            pending.take();
            true
        } else {
            false
        }
    }
}

fn describe(result: Result<UpdateCheck, Error>, installed: &str) -> (String, Option<String>) {
    let release = match result {
        Ok(result) if result.status == UpdateStatus::Ok => match result.release {
            Some(release) => release,
            None => return ("No published release found".into(), None),
        },
        Err(Error::Http(401)) => {
            return (
                "Sign in to the controller to check for updates".into(),
                None,
            );
        }
        _ => return ("Update check unavailable".into(), None),
    };
    let pre = if release.prerelease {
        " (pre-release)"
    } else {
        ""
    };
    let message = match release.compare_to_installed(installed) {
        Some(Ordering::Greater) => format!("Update available: {}{pre}", release.version),
        Some(Ordering::Equal) => format!("Latest published version{pre}"),
        Some(Ordering::Less) => format!("No newer release. Latest: {}{pre}", release.version),
        None => return ("Update check unavailable".into(), None),
    };
    (message, release.canonical_url().map(str::to_owned))
}

fn set_status(label: &gtk::Label, installed: &str, status: &str) {
    let text = format!("Desktop app {installed}: {status}");
    label.set_text(&text);
    label.set_tooltip_text(Some(&text));
}

async fn session_cookie(
    cookies: Option<CookieManager>,
    config: &Config,
    refresh: bool,
) -> Option<String> {
    // Read the session from the same private WebKit profile as the panel.
    // The native client sends it only to this controller and follows no redirects.
    let cookies = cookies?;
    let mut url = config.url().clone();
    {
        let mut path = url.path_segments_mut().ok()?;
        path.pop_if_empty().push("api").push("updates");
        if refresh {
            path.push("check");
        }
    }
    cookies
        .cookies_future(url.as_str())
        .await
        .ok()?
        .into_iter()
        .find_map(|mut cookie| {
            if cookie.name().as_deref() == Some("entropy_session") {
                cookie.value().map(|value| value.to_string())
            } else {
                None
            }
        })
}

async fn fetch(
    config: Arc<Config>,
    local: bool,
    refresh: bool,
    token: Option<String>,
) -> Result<UpdateCheck, Error> {
    tauri::async_runtime::spawn(async move {
        let auth = token.as_deref().map_or(Auth::None, Auth::SessionCookie);
        let client = if local {
            Client::loopback(config.url().as_str(), auth)
        } else {
            Client::new(config.url().as_str(), auth)
        }?;
        if refresh {
            client.check_updates().await
        } else {
            client.updates().await
        }
    })
    .await
    .map_err(|_| Error::Transport)?
}
