use super::{Display, Tone};
use entropy_client::{Client, Error, UpdateCheck, UpdateStatus};
use ratatui::text::{Line, Span};
use std::cmp::Ordering;
use tokio::sync::oneshot;

const INSTALLED: &str = env!("CARGO_PKG_VERSION");

#[derive(Default)]
pub(super) enum Updates {
    #[default]
    Idle,
    Checking(oneshot::Receiver<Result<UpdateCheck, Error>>),
    Ready(Result<UpdateCheck, Error>),
}

impl Updates {
    pub(super) fn start(&mut self, client: &Client, refresh: bool) {
        if matches!(self, Self::Checking(_)) {
            return;
        }
        let client = client.clone();
        let (tx, rx) = oneshot::channel();
        *self = Self::Checking(rx);
        tokio::spawn(async move {
            let result = if refresh {
                client.check_updates().await
            } else {
                client.updates().await
            };
            let _ = tx.send(result);
        });
    }

    pub(super) fn drain(&mut self) -> bool {
        let Self::Checking(rx) = self else {
            return false;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(oneshot::error::TryRecvError::Empty) => return false,
            Err(oneshot::error::TryRecvError::Closed) => Err(Error::Wire("no update response")),
        };
        *self = Self::Ready(result);
        true
    }

    pub(super) fn lines(&self, display: Display) -> Vec<Line<'static>> {
        let mut lines = vec![
            Line::from(vec![
                display.chip("u", Tone::Accent),
                Span::raw("  Check for updates"),
            ]),
            Line::from(format!("Installed CLI: {INSTALLED}")),
        ];
        let status = match self {
            Self::Idle => "Update check not run.",
            Self::Checking(_) => "Checking for updates...",
            Self::Ready(Err(Error::Http(404 | 405))) => {
                "This controller does not support update checks."
            }
            Self::Ready(Err(Error::Transport)) => "Cannot reach the controller.",
            Self::Ready(Ok(check)) if check.status == UpdateStatus::Ok => {
                if let Some(release) = &check.release {
                    let prerelease = if release.prerelease {
                        " (pre-release)"
                    } else {
                        ""
                    };
                    lines.push(Line::from(display.inline(&format!(
                        "Newest published: {}{prerelease}",
                        release.version
                    ))));
                    if let Some(url) = release.canonical_url() {
                        lines.push(Line::from(url.to_owned()));
                    }
                    match release.compare_to_installed(INSTALLED) {
                        Some(Ordering::Greater) => "Update available.",
                        Some(Ordering::Equal) => "Matches the installed CLI.",
                        Some(Ordering::Less) => "The installed CLI is newer.",
                        None => "Cannot compare release versions.",
                    }
                } else {
                    "No published release found."
                }
            }
            Self::Ready(_) => "Update check unavailable.",
        };
        lines.push(Line::from(status));
        lines
    }
}
