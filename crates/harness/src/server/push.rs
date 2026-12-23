//! The install enrolls directly with the relay. Only its scoped send capability
//! enters the controller, encrypted under the controller's private key.
use super::{bad, not_found, ok, routes, Api};
use crate::auth::push::{PushRegistration, FOREGROUND};
use crate::notifications::eligibility::select_eligible;
use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;

pub(super) struct Relay {
    origin: String,
    client: reqwest::blocking::Client,
}

impl Relay {
    pub(super) fn new(value: &str) -> Option<Self> {
        let url = reqwest::Url::parse(value).ok()?;
        if url.scheme() != "https"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return None;
        }
        Some(Self {
            origin: url.origin().ascii_serialization(),
            client: reqwest::blocking::Client::builder()
                .https_only(true)
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .timeout(Duration::from_secs(3))
                .build()
                .ok()?,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    send_capability: String,
    expires_at: i64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mutes {
    muted_projects: Vec<String>,
}

type Reply = (u16, String);

impl Api {
    pub(super) fn push_registration(
        &self,
        op: routes::Notifications,
        call: &routes::Call<'_>,
    ) -> Reply {
        self.push_response(op, call).unwrap_or_else(|reply| reply)
    }
    fn push_response(
        &self,
        op: routes::Notifications,
        call: &routes::Call<'_>,
    ) -> Result<Reply, Reply> {
        use routes::Notifications::*;
        let internal = |_: String| {
            (
                500,
                json!({"error":"Push registration storage failed."}).to_string(),
            )
        };
        let missing = || not_found("Registration not found.");
        let invalid = || bad("Invalid push request.");
        let token = call
            .token
            .ok_or_else(|| (401, json!({"error":"Sign in required."}).to_string()))?;
        let id = call.parts.get(3).copied().unwrap_or("");
        let auth = &self.controller.auth;
        if matches!(op, PushDelete | ForegroundDelete) {
            return if auth
                .revoke_registration(token, id, matches!(op, ForegroundDelete))
                .map_err(internal)?
            {
                Ok(ok(json!({"revoked":true})))
            } else {
                Err(missing())
            };
        }
        let metadata = |r: &PushRegistration| {
            json!({"registration_id":r.id,"controller_id":r.controller_id,
            "expires_at":r.expires_at.timestamp(),"muted_projects":r.muted_projects})
        };
        let eligible = |after, muted: Vec<String>| {
            let mut notices = self.controller.notifications.since(after)?;
            notices.retain(|n| !n.read);
            select_eligible(
                &self.controller.board,
                &notices,
                after,
                &muted.into_iter().collect(),
            )
            .map_err(|e| e.to_string())
        };
        match op {
            ForegroundCreate => {
                serde_json::from_str::<Create>(call.body).map_err(|_| invalid())?;
                let reg = auth
                    .register_push(token, FOREGROUND, Some(Duration::from_secs(86400)))
                    .map_err(internal)?;
                return Ok(ok(metadata(&reg)));
            }
            ForegroundInbox => {
                let result = auth.foreground_inbox(token,id,|after,r| {
                    Ok(json!({"registration":metadata(r),"notifications":eligible(after,r.muted_projects.clone())?}))
                }).map_err(internal)?.ok_or_else(missing)?;
                return Ok(ok(result));
            }
            ForegroundMutes => {
                auth.push_registration(token, id)
                    .map_err(internal)?
                    .filter(|r| r.endpoint == FOREGROUND)
                    .ok_or_else(missing)?;
                let m: Mutes = serde_json::from_str(call.body).map_err(|_| invalid())?;
                let reg = auth
                    .set_push_mutes(token, id, &m.muted_projects)
                    .map_err(|_| invalid())?
                    .ok_or_else(missing)?;
                return Ok(ok(metadata(&reg)));
            }
            _ => {}
        }
        let relay = self.push_relay.as_ref().ok_or_else(|| {
            (
                503,
                json!({"error":"Push delivery is disabled."}).to_string(),
            )
        })?;
        if matches!(op, PushInbox) {
            let eligible = auth
                .push_inbox(token, id, &relay.origin, eligible)
                .map_err(internal)?
                .ok_or_else(missing)?;
            return Ok(ok(json!(eligible)));
        }
        let reg = if matches!(op, PushCreate) {
            serde_json::from_str::<Create>(call.body).map_err(|_| invalid())?;
            auth.register_push(token, &relay.origin, Some(Duration::from_secs(300)))
                .map_err(internal)?
        } else {
            let read = || {
                auth.push_registration(token, id)
                    .map_err(internal)?
                    .filter(|r| r.endpoint == relay.origin)
                    .ok_or_else(missing)
            };
            let reg = read()?;
            match op {
                PushGet => reg,
                PushMutes => {
                    let m: Mutes = serde_json::from_str(call.body).map_err(|_| invalid())?;
                    auth.set_push_mutes(token, id, &m.muted_projects)
                        .map_err(|_| invalid())?
                        .ok_or_else(missing)?
                }
                PushBind => {
                    let b: Binding = serde_json::from_str(call.body).map_err(|_| invalid())?;
                    if STANDARD
                        .decode(&b.send_capability)
                        .ok()
                        .is_none_or(|v| v.len() != 32)
                    {
                        return Err(invalid());
                    }
                    let expiry = DateTime::from_timestamp(b.expires_at, 0)
                        .filter(|v| *v > Utc::now())
                        .ok_or_else(invalid)?;
                    let encrypted = self
                        .controller
                        .secrets
                        .encrypt(&b.send_capability)
                        .map_err(internal)?;
                    let stored = serde_json::to_string(&encrypted).map_err(|_| invalid())?;
                    if !auth
                        .bind_push(token, id, &relay.origin, &stored, expiry)
                        .map_err(internal)?
                    {
                        return Err((
                            409,
                            json!({"error":"Binding is no longer pending."}).to_string(),
                        ));
                    }
                    read()?
                }
                _ => unreachable!(),
            }
        };
        Ok(ok(
            json!({"registration_id":reg.id,"controller_id":reg.controller_id,"relay_origin":reg.endpoint,
            "expires_at":reg.expires_at.timestamp(),"muted_projects":reg.muted_projects,"active":auth.push_bound(&reg.id).map_err(internal)?}),
        ))
    }

    pub(super) fn dispatch_push(&self) -> Result<(), String> {
        let Some(relay) = &self.push_relay else {
            return Ok(());
        };
        let auth = &self.controller.auth;
        let until = Utc::now();
        for (id, after) in auth.push_cursors(&relay.origin)? {
            let mut notices = self.controller.notifications.since(after)?;
            notices.retain(|n| n.at <= until && !n.read);
            auth.visit_push(&id, &relay.origin, after, until, |reg, encrypted| {
                let muted = reg.muted_projects.iter().cloned().collect();
                if select_eligible(&self.controller.board, &notices, after, &muted)
                    .map_err(|_| "Could not select push events.")?
                    .is_empty()
                {
                    return Ok(false);
                }
                let secret = serde_json::from_str(encrypted)
                    .map_err(|_| "Invalid encrypted push capability.")?;
                let capability = self.controller.secrets.decrypt(&secret)?;
                if reg.expires_at <= Utc::now() {
                    return Ok(true);
                }
                let wake = json!({
                    "controller_id": reg.controller_id,
                    "registration_id": id,
                    "capability": capability
                });
                let result = relay
                    .client
                    .post(format!("{}/v1/wake", relay.origin))
                    .json(&wake)
                    .send();
                // A timeout or ambiguous response never repeats the observed
                // events. A permanent rejection removes just this binding.
                Ok(result.is_ok_and(|r| matches!(r.status().as_u16(), 403 | 404 | 410)))
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{auth::Role, controller::Controller, notifications::NotificationKind};
    use serde_json::Value;
    use std::sync::{Arc, Mutex};

    #[test]
    fn foreground_install_needs_no_relay_and_is_not_a_delivery_binding() {
        let c = Arc::new(Controller::open_fixture(&Controller::scratch("foreground"), 1).unwrap());
        let api = Api::new(c.clone());
        c.auth
            .set_password("owner", Role::Viewer, "fixture-password")
            .unwrap();
        let login = || {
            c.auth
                .authenticate("owner", "fixture-password")
                .unwrap()
                .unwrap()
                .token
        };
        let (a, b) = (login(), login());
        let call = |token: &str, method: &str, path: &str, body: &str, expected| {
            let (status, data) = api.handle_with_auth(method, path, body, Some(token));
            assert_eq!(status, expected, "{method} {path}: {data}");
            serde_json::from_str::<Value>(&data).unwrap()
        };
        let base = "/api/foreground/registrations";
        let r = call(&a, "POST", base, "{}", 200);
        let id = r["registration_id"].as_str().unwrap();
        let path = format!("{base}/{id}");
        let inbox = format!("{path}/notifications");
        let project = c.board.create_project("private").unwrap();
        let card = c
            .board
            .create_card(&project.id, "action", "", 0, &[])
            .unwrap();
        let emit = || {
            c.notifications
                .append(
                    NotificationKind::Question,
                    "private",
                    "body",
                    Some(&card.id),
                    None,
                )
                .unwrap()
        };
        let first_notice = emit();
        assert_eq!(
            call(&a, "GET", &inbox, "", 200)["notifications"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        c.notifications.mark_read(&first_notice.id).unwrap();
        assert_eq!(call(&a, "GET", &inbox, "", 200)["notifications"], json!([]));
        call(&b, "GET", &inbox, "", 404);
        call(&b, "DELETE", &path, "", 404);
        let prefs = json!({"muted_projects":[project.id]}).to_string();
        call(&a, "PUT", &format!("{path}/mutes"), &prefs, 200);
        emit();
        assert_eq!(call(&a, "GET", &inbox, "", 200)["notifications"], json!([]));
        call(
            &a,
            "PUT",
            &format!("{path}/mutes"),
            r#"{"muted_projects":[]}"#,
            200,
        );
        assert_eq!(call(&a, "GET", &inbox, "", 200)["notifications"], json!([]));
        assert!(!c.auth.push_bound(id).unwrap());
        assert!(!c
            .auth
            .bind_push(
                &a,
                id,
                FOREGROUND,
                "not-a-capability",
                Utc::now() + Duration::from_secs(60)
            )
            .unwrap());
        assert!(c.auth.active_push_registrations().unwrap().is_empty());
        let expired = c
            .auth
            .register_push(&a, FOREGROUND, Some(Duration::ZERO))
            .unwrap();
        call(
            &a,
            "GET",
            &format!("{base}/{}/notifications", expired.id),
            "",
            404,
        );
        let other = Arc::new(
            Controller::open_fixture(&Controller::scratch("foreground-other"), 1).unwrap(),
        );
        other
            .auth
            .set_password("owner", Role::Viewer, "fixture-password")
            .unwrap();
        let token = other
            .auth
            .authenticate("owner", "fixture-password")
            .unwrap()
            .unwrap()
            .token;
        assert_ne!(other.auth.controller_id().unwrap(), r["controller_id"]);
        assert_eq!(
            Api::new(other)
                .handle_with_auth("GET", &inbox, "", Some(&token))
                .0,
            404
        );
        call(
            &a,
            "DELETE",
            &format!("/api/push/registrations/{id}"),
            "",
            404,
        );
        call(&a, "DELETE", &path, "", 200);
        call(&a, "GET", &inbox, "", 404);
        let active = call(&a, "POST", base, "{}", 200);
        call(&a, "POST", "/api/auth/logout", "{}", 200);
        call(
            &a,
            "GET",
            &format!(
                "{base}/{}/notifications",
                active["registration_id"].as_str().unwrap()
            ),
            "",
            401,
        );
        call(&a, "POST", base, "{}", 401);
    }

    #[test]
    fn relay_origin_requires_verified_https_and_cannot_include_credentials_or_paths() {
        for invalid in [
            "http://localhost",
            "https://a:b@example.org",
            "https://example.org/v1",
            "https://example.org/?token=abc",
            "https://example.org/#x",
        ] {
            assert!(Relay::new(invalid).is_none());
        }
        assert_eq!(
            Relay::new("https://relay.invalid/").unwrap().origin,
            "https://relay.invalid"
        );
    }

    #[test]
    fn loopback_dispatch_isolated_across_sessions_controllers_logout_and_switch() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", server.server_addr());
        let wakes = Arc::new(Mutex::new(Vec::new()));
        let capture = wakes.clone();
        std::thread::spawn(move || {
            for mut request in server.incoming_requests() {
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                assert!(request
                    .headers()
                    .iter()
                    .all(|h| !h.field.equiv("Authorization") && !h.field.equiv("Cookie")));
                assert_eq!(request.url(), "/v1/wake");
                capture
                    .lock()
                    .unwrap()
                    .push(serde_json::from_str::<Value>(&body).unwrap());
                request.respond(tiny_http::Response::empty(503)).unwrap();
            }
        });
        let setup = || {
            let c = Arc::new(
                Controller::open_fixture(&Controller::scratch("push-loopback"), 1).unwrap(),
            );
            let mut api = Api::new(c.clone());
            // A private fixture, not a runtime option or public constructor.
            api.push_relay = Some(Relay {
                origin: origin.clone(),
                client: reqwest::blocking::Client::builder()
                    .no_proxy()
                    .retry(reqwest::retry::never())
                    .build()
                    .unwrap(),
            });
            c.auth
                .set_password("owner", Role::Viewer, "signed in again")
                .unwrap();
            let login = || {
                c.auth
                    .authenticate("owner", "signed in again")
                    .unwrap()
                    .unwrap()
                    .token
            };
            (api, login(), login())
        };
        let (a, first, second) = setup();
        let (b, other, _) = setup();
        let path = "/api/push/registrations";
        let call = |api: &Api, t: &str, m: &str, p: &str, v: Value, status: u16| {
            let data = if v.is_null() {
                String::new()
            } else {
                v.to_string()
            };
            let (actual, body) = api.handle_with_auth(m, p, &data, Some(t));
            assert_eq!(actual, status, "{m} {p}: {body}");
            serde_json::from_str::<Value>(&body).unwrap()
        };
        let bind = |api: &Api, t: &str, num: u8| {
            let r = call(api, t, "POST", path, json!({}), 200);
            let id = r["registration_id"].as_str().unwrap();
            let cap = STANDARD.encode([num; 32]);
            let data = json!({"send_capability":cap,"expires_at":Utc::now().timestamp()+3600});
            let p = format!("{path}/{id}/binding");
            let active = call(api, t, "PUT", &p, data.clone(), 200);
            assert_eq!(active["expires_at"], data["expires_at"]);
            assert_eq!(active["active"], true);
            assert!(!active.to_string().contains(&cap));
            call(api, t, "PUT", &p, data, 409);
            (
                format!("{path}/{id}"),
                json!({"controller_id":r["controller_id"],"registration_id":id,"capability":cap}),
            )
        };
        call(
            &a,
            &first,
            "POST",
            path,
            json!({"endpoint":"https://bad"}),
            400,
        );
        let (pa, wa) = bind(&a, &first, 1);
        let (ps, ws) = bind(&a, &second, 2);
        let (pb, wb) = bind(&b, &other, 3);
        call(&a, &second, "GET", &pa, Value::Null, 404);
        call(&b, &first, "GET", &pa, Value::Null, 401);
        call(&b, &other, "DELETE", &pa, Value::Null, 404);
        call(
            &a,
            &second,
            "PUT",
            &format!("{pa}/mutes"),
            json!({"muted_projects":[]}),
            404,
        );
        let project = a.controller.board.create_project("private").unwrap();
        let card = a
            .controller
            .board
            .create_card(&project.id, "card", "", 0, &[])
            .unwrap();
        let emit = || {
            a.controller
                .notifications
                .append(
                    NotificationKind::Question,
                    "sensitive",
                    "/private/path",
                    Some(&card.id),
                    None,
                )
                .unwrap()
        };
        call(
            &a,
            &second,
            "PUT",
            &format!("{ps}/mutes"),
            json!({"muted_projects":[project.id]}),
            200,
        );
        emit();
        let inbox = format!("{pa}/notifications");
        let read = call(&a, &first, "GET", &inbox, Value::Null, 200);
        assert_eq!(read.as_array().unwrap().len(), 1);
        assert_eq!(read[0]["title"], "sensitive");
        call(&a, &second, "GET", &inbox, Value::Null, 404);
        assert_eq!(
            call(
                &a,
                &second,
                "GET",
                &format!("{ps}/notifications"),
                Value::Null,
                200
            ),
            json!([])
        );
        a.dispatch_push().unwrap();
        a.dispatch_push().unwrap();
        b.dispatch_push().unwrap();
        assert_eq!(*wakes.lock().unwrap(), vec![wa.clone()]);
        call(
            &a,
            &second,
            "PUT",
            &format!("{ps}/mutes"),
            json!({"muted_projects":[]}),
            200,
        );
        a.dispatch_push().unwrap();
        call(&a, &first, "POST", "/api/auth/logout", json!({}), 200);
        call(&a, &first, "GET", &pa, Value::Null, 401);
        emit();
        a.dispatch_push().unwrap();
        let project = b.controller.board.create_project("other").unwrap();
        let card = b
            .controller
            .board
            .create_card(&project.id, "card", "", 0, &[])
            .unwrap();
        b.controller
            .notifications
            .append(
                NotificationKind::Blocked,
                "secret",
                "body",
                Some(&card.id),
                None,
            )
            .unwrap();
        b.dispatch_push().unwrap();
        assert_eq!(*wakes.lock().unwrap(), vec![wa, ws, wb]);
        call(&b, &other, "DELETE", &pb, Value::Null, 200);
        call(&b, &other, "GET", &pb, Value::Null, 404);
    }
}
