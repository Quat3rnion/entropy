use crate::{controller::Controller, provider_config::AuthStatus};
use std::{path::Path, sync::Arc, time::Duration};

impl Controller {
    pub(crate) fn start_codex_refresh(self: &Arc<Self>) {
        if !self.auto_codex {
            return;
        }
        let weak = Arc::downgrade(self);
        std::thread::spawn(move || {
            while let Some(ctl) = weak.upgrade() {
                if !ctl.on_phone() || ctl.phone_runs.accepts() {
                    ctl.refresh_codex_accounts(crate::codex_version::refresh);
                }
                drop(ctl);
                std::thread::sleep(Duration::from_secs(6 * 3600));
            }
        });
    }

    fn refresh_codex_accounts(&self, resolve: impl FnOnce(&Path) -> String) {
        let Ok(providers) = self.providers.list() else {
            return;
        };
        let mut accounts = providers
            .iter()
            .filter(|p| {
                p.enabled
                    && p.auth.oauth_preset() == Some("codex")
                    && matches!(self.providers.auth_status(&p.id), Ok(AuthStatus::Present))
            })
            .peekable();
        if accounts.peek().is_none() {
            return;
        }
        let version = resolve(&self.dir);
        if let Ok(mut current) = self.providers.codex_version.write() {
            *current = version;
        }
        for provider in accounts {
            if !matches!(self.discover_provider_models(&provider.id, false, Some(provider)), Ok(probe) if probe.ok && !probe.models.is_empty())
            {
                eprintln!("Codex model refresh unavailable; keeping the previous catalog.");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        controller::Controller,
        provider_oauth::{self, Tokens},
    };
    use serde_json::json;

    #[test]
    fn background_codex_refresh_preserves_choices_and_last_good_catalog() {
        let dir = Controller::scratch("codex-refresh");
        let ctl = Controller::open_fixture(&dir, 1).unwrap();
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", server.server_addr());
        provider_oauth::use_mock(&ctl.providers, &endpoint);
        let provider = serde_json::from_value(json!({
            "id":"codex-fixture","name":"Codex","kind":"hosted","enabled":true,
            "auth":{"type":"oauth","preset":"codex"},"protocol":"openai",
            "endpoint":endpoint,"model":"pinned","models":["old","capability:vision"]
        }))
        .unwrap();
        ctl.providers
            .add_oauth_provider(
                &provider,
                &Tokens {
                    access: "test-only-token".into(),
                    refresh: None,
                    expires_at: None,
                },
            )
            .unwrap();
        let worker = std::thread::spawn(move || {
            for models in [json!([{"slug":"gpt-6.3-astra"}]), json!([])] {
                let req = server
                    .recv_timeout(std::time::Duration::from_secs(60))
                    .unwrap()
                    .unwrap();
                assert_eq!(req.method(), &tiny_http::Method::Get);
                assert!(req.url().ends_with("models?client_version=0.177.4"));
                req.respond(tiny_http::Response::from_string(
                    json!({"models":models}).to_string(),
                ))
                .unwrap();
            }
        });
        for _ in 0..2 {
            ctl.refresh_codex_accounts(|_| "0.177.4".into());
            let saved = ctl.providers.get(&provider.id).unwrap().unwrap();
            assert_eq!(saved.model, "pinned");
            assert_eq!(saved.models, ["gpt-6.3-astra", "capability:vision"]);
        }
        worker.join().unwrap();
        ctl.providers.clear_oauth_tokens(&provider.id).unwrap();
        ctl.refresh_codex_accounts(|_| panic!("signed-out accounts must not trigger lookups"));
        drop(ctl);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
