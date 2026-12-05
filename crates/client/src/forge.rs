use crate::{Client, Error};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Deserialize)]
pub struct ConnectedForgeSource {
    pub forge: String,
    pub instance: String,
    pub repository: String,
    pub repository_key: String,
}

#[derive(Deserialize)]
struct Credential {
    repository_key: String,
    stored: bool,
}

impl Credential {
    fn stored_for(self, expected: &str) -> Result<bool, Error> {
        if self.repository_key != expected {
            return Err(Error::Wire("connected forge repository key changed"));
        }
        Ok(self.stored)
    }
}

#[derive(Serialize)]
struct StoreToken<'a> {
    repository_key: &'a str,
    token: &'a str,
}

#[derive(Serialize)]
struct RemoveToken<'a> {
    repository_key: &'a str,
}

fn require_key(key: &str) -> Result<(), Error> {
    if key.trim().is_empty() {
        return Err(Error::Wire("missing connected forge repository key"));
    }
    Ok(())
}

fn credential_path(project: &str) -> [&str; 5] {
    ["projects", project, "forge", "connected", "credential"]
}

impl Client {
    /// Resolve the enrolled repository. An older controller may not report connected forges.
    pub async fn connected_forge_source(
        &self,
        project: &str,
    ) -> Result<Option<ConnectedForgeSource>, Error> {
        let reply: Value = self.get(&["projects", project, "forge", "source"]).await?;
        let connected = reply.get("connected").ok_or(Error::Unsupported)?;
        let source: Option<ConnectedForgeSource> = serde_json::from_value(connected.clone())
            .map_err(|_| Error::Wire("invalid connected forge source"))?;
        if let Some(source) = &source {
            require_key(&source.repository_key)?;
            if !matches!(source.forge.as_str(), "forgejo" | "gitea" | "codeberg")
                || source.instance.trim().is_empty()
                || source.repository.trim().is_empty()
            {
                return Err(Error::Wire("invalid connected forge source"));
            }
        }
        Ok(source)
    }

    /// Read only whether a token is configured, bound to the expected repository.
    pub async fn connected_forge_token_stored(
        &self,
        project: &str,
        repository_key: &str,
    ) -> Result<bool, Error> {
        require_key(repository_key)?;
        self.get::<Credential>(&credential_path(project))
            .await?
            .stored_for(repository_key)
    }

    /// Set the shared token for the provider and instance resolved from this repository.
    pub async fn store_connected_forge_token(
        &self,
        project: &str,
        repository_key: &str,
        token: &str,
    ) -> Result<bool, Error> {
        require_key(repository_key)?;
        self.request(
            Method::PUT,
            &credential_path(project),
            Some(&StoreToken {
                repository_key,
                token,
            }),
        )
        .await?
        .json::<Credential>()
        .await
        .map_err(|_| Error::Wire("invalid connected forge credential response"))?
        .stored_for(repository_key)
    }

    /// Remove the shared token for the provider and instance resolved from this repository.
    pub async fn remove_connected_forge_token(
        &self,
        project: &str,
        repository_key: &str,
    ) -> Result<bool, Error> {
        require_key(repository_key)?;
        self.post::<Credential>(
            &[
                "projects",
                project,
                "forge",
                "connected",
                "credential",
                "remove",
            ],
            &RemoveToken { repository_key },
        )
        .await?
        .stored_for(repository_key)
    }
}
