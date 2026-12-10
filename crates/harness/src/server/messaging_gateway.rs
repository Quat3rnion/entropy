use super::{bad, json, ok, Api, Value};
use crate::messaging::gateway::{CredentialError, Platform};
use serde::Deserialize;

pub(super) const MAX_CREDENTIAL_BODY_BYTES: usize = 128 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Connect {
    project_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credential {
    value: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    role: crate::auth::Role,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Test {
    user: String,
}

fn read<T: serde::de::DeserializeOwned>(body: &str) -> Result<T, String> {
    serde_json::from_str(body).map_err(|_| "Invalid messaging settings.".into())
}

fn run(platform: &str, action: impl FnOnce(Platform) -> Result<Value, String>) -> (u16, String) {
    platform
        .parse()
        .and_then(action)
        .map_or_else(|error| bad(&error), ok)
}

impl Api {
    pub(super) fn messaging_status(&self) -> (u16, String) {
        self.controller
            .gateway
            .snapshot(&self.controller.secrets)
            .map_or_else(|error| bad(&error), ok)
    }

    pub(super) fn messaging_connect(&self, platform: &str, body: &str) -> (u16, String) {
        run(platform, |p| {
            let input: Connect = read(body)?;
            self.controller.connect_messaging(p, &input.project_id)?;
            Ok(json!({"connected":true}))
        })
    }

    pub(super) fn messaging_disconnect(&self, platform: &str) -> (u16, String) {
        run(platform, |p| {
            self.controller.gateway.disconnect(p)?;
            Ok(json!({"connected":false}))
        })
    }

    pub(super) fn messaging_credential(
        &self,
        platform: &str,
        field: &str,
        body: Option<&str>,
    ) -> (u16, String) {
        let platform = match platform.parse::<Platform>() {
            Ok(platform) => platform,
            Err(error) => return bad(&error),
        };
        // A derived struct also accepts positional JSON arrays. Only accept
        // the documented object so a credential must be keyed by `value`.
        if body.is_some_and(|body| !body.trim_start().starts_with('{')) {
            return bad("Invalid messaging settings.");
        }
        let input: Option<Credential> = match body.map(read).transpose() {
            Ok(input) => input,
            Err(error) => return bad(&error),
        };
        let value = input.as_ref().map(|input| input.value.as_str());
        match self.controller.gateway.update_credential(
            &self.controller.secrets,
            platform,
            field,
            value,
        ) {
            Ok(()) => ok(json!({"name":field, "stored":value.is_some()})),
            Err(CredentialError::Invalid) => bad("Invalid messaging credential field or value."),
            Err(CredentialError::Unusable(error)) => bad(&error),
            Err(CredentialError::Connected) => (
                409,
                json!({"error":"Disconnect the platform before changing its credentials."})
                    .to_string(),
            ),
            Err(CredentialError::Storage) => (
                500,
                json!({"error":"Could not update the messaging credential."}).to_string(),
            ),
        }
    }

    pub(super) fn messaging_pair(&self, platform: &str, body: &str) -> (u16, String) {
        run(platform, |p| {
            let input: Pair = read(body)?;
            Ok(json!(self.controller.gateway.issue(p, input.role)?))
        })
    }

    pub(super) fn messaging_user(&self, platform: &str, user: &str, body: &str) -> (u16, String) {
        run(platform, |p| {
            Ok(json!(self.controller.gateway.set_user(
                p,
                user,
                read(body)?
            )?))
        })
    }

    pub(super) fn messaging_test(&self, platform: &str, body: &str) -> (u16, String) {
        run(platform, |p| {
            let input: Test = read(body)?;
            self.controller.messaging_test(p, &input.user)?;
            Ok(json!({"queued":true}))
        })
    }
}
