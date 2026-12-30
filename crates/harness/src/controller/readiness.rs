use super::*;

impl Controller {
    /// At startup, sessions still marked running or waiting that cannot have
    /// a live run become unknown, for the operator to reconcile: card-run,
    /// child and automatic review sessions (their loop lived in the previous
    /// process), and sessions of a project that no longer exists. Root chat
    /// sessions stay open across restarts. Returns how many were marked.
    pub fn reconcile_orphan_sessions(&self) -> usize {
        let Ok(sessions) = self.sessions.list(None) else {
            return 0;
        };
        let mut marked = 0;
        for session in sessions {
            if !matches!(
                session.status,
                crate::sessions::SessionStatus::Running | crate::sessions::SessionStatus::Waiting
            ) {
                continue;
            }
            let review = session.is_auto_review();
            let card_run = !review && self.sessions.is_card_run(&session.id).unwrap_or(false);
            if card_run && session.status == crate::sessions::SessionStatus::Waiting {
                let queued = session
                    .card_id
                    .as_deref()
                    .and_then(|card| self.board.model_phase_wait(card).ok().flatten())
                    .and_then(|intent| {
                        serde_json::from_str::<crate::card_run_lifecycle::PhaseHandoff>(&intent)
                            .ok()
                    })
                    .is_some_and(|handoff| handoff.session_id == session.id);
                if queued {
                    continue;
                }
                let parked = self
                    .interactions
                    .list(crate::interactions::Filter {
                        session: Some(&session.id),
                        ..Default::default()
                    })
                    .is_ok_and(|items| {
                        items.into_iter().any(|item| {
                            item.card_id.as_ref().is_some_and(|card| {
                                self.board
                                    .owns_interaction_block(card, &item.block_reason())
                                    .unwrap_or(false)
                            }) && (item.state == crate::interactions::State::Pending
                                || self.resume_interaction(&item).is_ok())
                        })
                    });
                if parked {
                    continue;
                }
            }
            let orphaned = self.board.project(&session.project).is_err();
            if (review || card_run || orphaned || session.parent_id.is_some())
                && self
                    .sessions
                    .set_status(&session.id, crate::sessions::SessionStatus::Unknown)
                    .is_ok()
            {
                let _ = self.sessions.append(
                    &session.id,
                    "system",
                    if review {
                        "Controller restarted during automatic review. The outcome is unknown."
                    } else if session.parent_id.is_some() {
                        "controller restarted while this subagent was live; outcome unknown"
                    } else if card_run {
                        "controller restarted while this card run was live; outcome unknown"
                    } else {
                        "project no longer exists; outcome unknown"
                    },
                );
                marked += 1;
            }
        }
        marked
    }

    /// Ordered first-run checklist computed from real controller state. Each
    /// step says whether it is done and what to do next.
    pub fn readiness(&self) -> serde_json::Value {
        let providers = self.providers.list().unwrap_or_default();
        let enabled: Vec<_> = providers.iter().filter(|p| p.enabled).collect();
        let discovered = enabled.iter().any(|p| !p.models.is_empty());
        let cached_models = enabled
            .iter()
            .any(|p| !p.models.is_empty() && p.model_source == Some(ModelSource::ModelsDev));
        let auth_ready = |p: &ProviderConfig| {
            matches!(
                self.providers.auth_status(&p.id),
                Ok(AuthStatus::Present | AuthStatus::NotRequired)
            )
        };
        let usable =
            self.chat_provider("", None, None).is_some() || enabled.iter().any(|p| auth_ready(p));
        let projects = self.board.projects().unwrap_or_default();
        let routes = self.routes.list(None).unwrap_or_default();
        let unpinned_oauth = enabled
            .iter()
            .any(|p| p.auth.oauth_preset().is_some() && p.model.trim().is_empty());
        let route_ready = if unpinned_oauth {
            enabled
                .iter()
                .any(|p| !p.model.trim().is_empty() && auth_ready(p))
                || routes.iter().any(|route| {
                    let applicable = (route.key == "orchestrator" && route.project_id.is_none())
                        || projects.iter().any(|project| {
                            (route.key == "orchestrator" || route.key == project.id)
                                && route
                                    .project_id
                                    .as_deref()
                                    .is_none_or(|id| id == project.id)
                        });
                    applicable
                        && std::iter::once(&route.primary)
                            .chain(&route.fallbacks)
                            .any(|target| {
                                !target.model.trim().is_empty()
                                    && enabled.iter().any(|p| {
                                        p.id == target.provider_id
                                            && auth_ready(p)
                                            && (!p.model.trim().is_empty()
                                                || p.models.contains(&target.model))
                                    })
                            })
                })
        } else {
            usable && (!routes.is_empty() || enabled.len() == 1)
        };
        let skills = self
            .extensions
            .list(None, Some(crate::extension_catalog::ExtensionKind::Skill))
            .unwrap_or_default();
        let step = |id: &str, title: &str, done: bool, detail: String, view: &str| serde_json::json!({"id": id, "title": title, "done": done, "detail": detail, "view": view});
        let steps = vec![
            step(
                "provider",
                "Add a model provider",
                !enabled.is_empty(),
                if enabled.is_empty() {
                    "No enabled provider. Add one in Control Center, Providers. Local engines need no key.".to_string()
                } else {
                    format!("{} enabled provider(s).", enabled.len())
                },
                "settings:providers",
            ),
            step(
                "models",
                "Discover models",
                discovered,
                if cached_models {
                    "The model lists include cached models.dev entries. These entries are not verified for your account.".to_string()
                } else if discovered {
                    "A provider reported its models.".to_string()
                } else {
                    "Run Test on a provider so its models are listed.".to_string()
                },
                "settings:providers",
            ),
            step(
                "route",
                "Choose the orchestrator model",
                route_ready,
                if unpinned_oauth && !route_ready {
                    "Add a model route named orchestrator and select one of the listed models."
                        .to_string()
                } else if routes.is_empty() {
                    "Optional with one provider. Add a model route named orchestrator to pin a model and fallbacks.".to_string()
                } else {
                    format!("{} model route(s).", routes.len())
                },
                "settings:agents",
            ),
            step(
                "project",
                "Create or import a project",
                !projects.is_empty(),
                if projects.is_empty() {
                    "Use New to create a project or Import to open an existing one.".to_string()
                } else {
                    format!("{} project(s).", projects.len())
                },
                "projects",
            ),
            step(
                "skills",
                "Add a skill (optional)",
                !skills.is_empty(),
                "Browse skills.sh in Skills and import one. Imports start untrusted.".to_string(),
                "skills",
            ),
        ];
        let ready = steps
            .iter()
            .take(4)
            .all(|item| item["done"].as_bool() == Some(true));
        // The worker sandbox is not a setup step: this controller can be
        // ready for chat while cards cannot run here. Report the same warmup
        // state the health endpoint reports, plus the probe reason when the
        // sandbox is unavailable.
        let status = self.sandbox_warmup_status();
        let mut sandbox = serde_json::json!({"status": status});
        if status == "failed" {
            if let Some(reason) = self.sandbox_warmup.get().and_then(|r| r.reason.as_ref()) {
                sandbox["reason"] = serde_json::json!(reason);
            }
        }
        serde_json::json!({"ready": ready, "steps": steps, "sandbox": sandbox})
    }

    /// Real data for informational slash commands, replacing placeholders.
    pub(super) fn command_report(&self, project_id: &str, command: &str) -> Option<String> {
        match command {
            "/skills" => {
                let mut lines = Vec::new();
                for record in self
                    .extensions
                    .list(None, Some(crate::extension_catalog::ExtensionKind::Skill))
                    .unwrap_or_default()
                {
                    lines.push(format!(
                        "- {} ({:?}, {})",
                        record.name,
                        record.status,
                        if record.trusted {
                            "trusted"
                        } else {
                            "untrusted"
                        }
                    ));
                }
                Some(if lines.is_empty() {
                    "No skills in the catalog. Open Skills to browse skills.sh.".to_string()
                } else {
                    format!("Skills:\n{}", lines.join("\n"))
                })
            }
            "/mcp" => {
                let mut lines = Vec::new();
                for record in self
                    .extensions
                    .list(None, Some(crate::extension_catalog::ExtensionKind::Mcp))
                    .unwrap_or_default()
                {
                    let tools = record.config["tools"].as_array().map_or(0, Vec::len);
                    let allowed = record.config["access"].as_object().map_or(0, |map| {
                        map.values()
                            .filter(|v| v.as_str() == Some("read_only"))
                            .count()
                    });
                    lines.push(format!(
                        "- {} ({:?}, {}, {} tools discovered, {} read-only)",
                        record.name,
                        record.status,
                        if record.trusted {
                            "trusted"
                        } else {
                            "untrusted"
                        },
                        tools,
                        allowed
                    ));
                }
                Some(if lines.is_empty() {
                    "No MCP servers. Open MCP servers to browse the registry.".to_string()
                } else {
                    format!("MCP servers:\n{}", lines.join("\n"))
                })
            }
            "/tools" => {
                let names = ToolRegistry::for_platform(self.platform)
                    .names()
                    .into_iter()
                    .map(str::to_string)
                    .collect::<Vec<_>>();
                Some(format!("Built-in tools:\n{}", names.join(", ")))
            }
            "/usage" => self.usage.summary_all().ok().map(|summary| {
                format!(
                    "Usage: {} records, {} input and {} output tokens, speed {}.",
                    summary.records,
                    summary.input_tokens,
                    summary.output_tokens,
                    summary
                        .output_tokens_per_second()
                        .map_or("unknown".to_string(), |v| format!("{v:.1} tok/s"))
                )
            }),
            "/doctor" => {
                let readiness = self.readiness();
                let lines: Vec<String> = readiness["steps"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .map(|step| {
                        format!(
                            "- [{}] {}: {}",
                            if step["done"].as_bool() == Some(true) {
                                "x"
                            } else {
                                " "
                            },
                            step["title"].as_str().unwrap_or(""),
                            step["detail"].as_str().unwrap_or("")
                        )
                    })
                    .collect();
                let _ = project_id;
                Some(format!("Setup checklist:\n{}", lines.join("\n")))
            }
            _ => None,
        }
    }

    /// Delete history older than the retention window. Returns the rows
    /// removed per store. Called from the server sweep; never touches cards,
    /// links, memory entries or plugin settings.
    pub fn prune_history(&self, keep_days: u64) -> Result<Value, String> {
        self.prune_history_inner(keep_days, true)
    }

    pub(crate) fn prune_operational_history(&self, keep_days: u64) -> Result<Value, String> {
        self.prune_history_inner(keep_days, false)
    }

    fn prune_history_inner(&self, keep_days: u64, include_usage: bool) -> Result<Value, String> {
        let cutoff = (chrono::Utc::now() - chrono::Duration::days(keep_days as i64)).to_rfc3339();
        let mut report = json!({});
        let apply = |_name: &str, conn: &rusqlite::Connection, table: &str, column: &str| -> u64 {
            conn.execute(
                &format!("DELETE FROM {table} WHERE {column} < ?1"),
                rusqlite::params![cutoff],
            )
            .unwrap_or(0) as u64
        };
        // Attachments: files plus rows.
        {
            let dir = self.dir.join("attachments.db");
            if let Ok(conn) = rusqlite::Connection::open(&dir) {
                let rows: Vec<String> = conn
                    .prepare("SELECT path FROM chat_attachments WHERE created_at < ?1")
                    .and_then(|mut stmt| {
                        stmt.query_map(rusqlite::params![cutoff], |row| row.get::<_, String>(0))
                            .map(|rows| rows.filter_map(Result::ok).collect())
                    })
                    .unwrap_or_default();
                for path in &rows {
                    let _ = std::fs::remove_file(path);
                }
                let removed = conn
                    .execute(
                        "DELETE FROM chat_attachments WHERE created_at < ?1",
                        rusqlite::params![cutoff],
                    )
                    .unwrap_or(0) as u64;
                report["attachments"] = json!(removed);
            }
        }
        {
            let conn = rusqlite::Connection::open(self.dir.join("traces.db")).ok();
            if let Some(conn) = &conn {
                report["traces"] = json!(apply("traces", conn, "trace_sessions", "started_at"));
            }
        }
        if include_usage {
            let conn = rusqlite::Connection::open(self.dir.join("usage.db")).ok();
            if let Some(conn) = &conn {
                let _ = conn.pragma_update(None, "foreign_keys", true);
                report["usage"] = json!(apply("usage", conn, "usage_records", "recorded_at"));
            }
        }
        {
            let conn = rusqlite::Connection::open(self.dir.join("plugins.db")).ok();
            if let Some(conn) = &conn {
                report["receipts"] = json!(apply("receipts", conn, "plugin_receipts", "at"));
            }
        }
        {
            let conn = rusqlite::Connection::open(self.dir.join("memory.db")).ok();
            if let Some(conn) = &conn {
                report["dream_runs"] = json!(apply("dreams", conn, "dream_runs", "created_at"));
            }
        }
        Ok(report)
    }
}
