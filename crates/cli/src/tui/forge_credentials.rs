use super::{App, Page};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use entropy_client::{ConnectedForgeSource, Error, Role};
use ratatui::{
    layout::Rect,
    text::Line,
    widgets::{Paragraph, Wrap},
    Frame,
};

struct Target {
    project: String,
    source: ConnectedForgeSource,
    stored: bool,
}

#[derive(Default)]
enum Prompt {
    #[default]
    Closed,
    Token(String),
    Remove,
}

#[derive(Default)]
pub(super) struct ForgeCredentials {
    target: Option<Target>,
    prompt: Prompt,
    status: &'static str,
}

impl ForgeCredentials {
    pub(super) fn entering_token(&self) -> bool {
        matches!(self.prompt, Prompt::Token(_))
    }

    pub(super) fn paste_token(&mut self, pasted: &str) {
        if let Prompt::Token(token) = &mut self.prompt {
            if !pasted.chars().any(char::is_control) {
                token.push_str(pasted);
            }
        }
    }
}

impl App {
    pub(super) fn forge_admin(&self) -> bool {
        self.access
            .principal
            .as_ref()
            .is_some_and(|principal| matches!(principal.role, Role::Admin | Role::Owner))
    }

    pub(super) async fn open_forge_credentials(&mut self) {
        if !self.forge_admin() {
            self.notice = "Sign in as an admin to manage forge tokens.".into();
            return;
        }
        self.change(Page::ForgeCredentials);
        self.notice.clear();
        self.forge_credentials.status = match self.load_forge_credentials().await {
            Ok(true) => "",
            Ok(false) if self.project_id().is_none() => "No project is selected.",
            Ok(false) => "This project has no connected forge.",
            Err(error) => forge_error(error, false),
        };
    }

    async fn load_forge_credentials(&mut self) -> Result<bool, Error> {
        let Some(project) = self.project_id().map(str::to_owned) else {
            return Ok(false);
        };
        let Some(source) = self.client.connected_forge_source(&project).await? else {
            return Ok(false);
        };
        let stored = self
            .client
            .connected_forge_token_stored(&project, &source.repository_key)
            .await?;
        self.forge_credentials.target = Some(Target {
            project,
            source,
            stored,
        });
        Ok(true)
    }

    pub(super) async fn forge_credential_key(&mut self, key: KeyEvent) -> bool {
        if !matches!(self.page, Page::ForgeCredentials) {
            return false;
        }
        match &mut self.forge_credentials.prompt {
            Prompt::Token(token) => match key.code {
                KeyCode::Esc => self.forge_credentials.prompt = Prompt::Closed,
                KeyCode::Enter if key.kind == KeyEventKind::Press => {
                    if let Prompt::Token(token) = std::mem::take(&mut self.forge_credentials.prompt)
                    {
                        if token.is_empty() {
                            self.forge_credentials.status = "Enter a token to save it.";
                        } else {
                            self.change_forge_credential(Some(token)).await;
                        }
                    }
                }
                KeyCode::Backspace => {
                    token.pop();
                }
                KeyCode::Char(c)
                    if !c.is_control() && (key.modifiers - KeyModifiers::SHIFT).is_empty() =>
                {
                    token.push(c);
                }
                _ => {}
            },
            Prompt::Remove => match key.code {
                KeyCode::Esc => self.forge_credentials.prompt = Prompt::Closed,
                KeyCode::Enter if key.kind == KeyEventKind::Press => {
                    self.forge_credentials.prompt = Prompt::Closed;
                    self.change_forge_credential(None).await;
                }
                _ => {}
            },
            Prompt::Closed => {
                let Some(target) = &self.forge_credentials.target else {
                    return false;
                };
                if !self.forge_admin() || Some(target.project.as_str()) != self.project_id() {
                    return false;
                }
                if key.kind != KeyEventKind::Press || !key.modifiers.is_empty() {
                    return false;
                }
                self.forge_credentials.prompt = match key.code {
                    KeyCode::Char('e') => Prompt::Token(String::new()),
                    KeyCode::Char('r') if target.stored => Prompt::Remove,
                    _ => return false,
                };
                self.forge_credentials.status = "";
            }
        }
        true
    }

    async fn change_forge_credential(&mut self, token: Option<String>) {
        let Some(target) = &self.forge_credentials.target else {
            return;
        };
        if !self.forge_admin() || Some(target.project.as_str()) != self.project_id() {
            self.forge_credentials = ForgeCredentials::default();
            return;
        }
        let project = &target.project;
        let key = &target.source.repository_key;
        let store = token.is_some();
        let result = match token.as_deref() {
            Some(token) => {
                self.client
                    .store_connected_forge_token(project, key, token)
                    .await
            }
            None => self.client.remove_connected_forge_token(project, key).await,
        };
        drop(token);
        match result {
            Ok(stored) if stored == store => {
                if let Some(target) = &mut self.forge_credentials.target {
                    target.stored = stored;
                }
                self.forge_credentials.status = if stored {
                    "Token saved."
                } else {
                    "Token removed."
                };
            }
            result => {
                // The server may have changed the token or repository before the response failed.
                self.forge_credentials.target = None;
                self.forge_credentials.status = match result {
                    Err(error) => forge_error(error, true),
                    Ok(_) => "Cannot confirm the token change. Press F6 to reload.",
                };
            }
        }
    }

    pub(super) fn draw_forge_credentials(&self, frame: &mut Frame<'_>, area: Rect) {
        let d = self.display;
        let settings = &self.forge_credentials;
        let mut lines = Vec::new();
        if let Some(project) = self.projects.get(self.project) {
            lines.push(Line::from(format!("Project: {}", d.inline(&project.name))));
        } else {
            lines.push(Line::from("Use p to choose a project."));
        }
        if !settings.status.is_empty() {
            lines.push(Line::from(settings.status));
        }
        if let Some(target) = settings.target.as_ref().filter(|target| {
            Some(target.project.as_str()) == self.project_id() && self.forge_admin()
        }) {
            lines.push(Line::from(if target.stored {
                "Token: Stored"
            } else {
                "Token: Not stored"
            }));
            match &settings.prompt {
                Prompt::Closed => {
                    lines.push(Line::from(if target.stored {
                        "e Replace   r Remove   p Projects"
                    } else {
                        "e Set token   p Projects"
                    }));
                    lines.push(Line::from("F6 Reload   Esc Board"));
                }
                Prompt::Token(token) => {
                    let mask = "*".repeat(token.chars().count().min(16));
                    lines.push(Line::from(format!("New token: {mask}")));
                    lines.push(Line::from("Enter Save   Esc Cancel"));
                }
                Prompt::Remove => {
                    lines.push(Line::from("Remove the shared token?"));
                    lines.push(Line::from("Enter Remove   Esc Cancel"));
                }
            }
            lines.extend([
                Line::from(format!("Forge: {}", d.inline(&target.source.forge))),
                Line::from(format!("Instance: {}", d.inline(&target.source.instance))),
                Line::from(format!(
                    "Repository: {}",
                    d.inline(&target.source.repository)
                )),
                Line::from("Projects on this exact forge and instance share this token."),
            ]);
        } else {
            lines.push(Line::from("p Projects   F6 Reload   Esc Board"));
        }
        frame.render_widget(
            Paragraph::new(lines)
                .block(d.panel("Admin: Forge token"))
                .wrap(Wrap { trim: false }),
            area,
        );
    }
}

fn forge_error(error: Error, write: bool) -> &'static str {
    match error {
        Error::Http(401 | 403) => "Sign in as an admin to manage forge tokens.",
        _ if write => "Cannot confirm the token change. Press F6 to reload.",
        Error::Unsupported | Error::Http(404 | 405 | 501) => {
            "This controller does not support connected forge tokens."
        }
        _ => "Cannot load connected forge credentials. Press F6 to reload.",
    }
}
