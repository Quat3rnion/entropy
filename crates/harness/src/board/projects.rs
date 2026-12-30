use super::*;

impl Board {
    pub fn projects(&self) -> Result<Vec<Project>, BoardError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, name, created_at, directory, git_url, default_branch, instructions, ssh_location
                 FROM projects ORDER BY created_at",
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                let created: String = row.get(2)?;
                Ok(Project {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    created_at: created.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                    directory: row.get(3)?,
                    git_url: row.get(4)?,
                    default_branch: row.get(5)?,
                    instructions: project_instructions(row)?,
                    ssh_location: project_ssh_location(row)?,
                })
            })
            .map_err(|e| BoardError::Io(e.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| BoardError::Io(e.to_string()))
    }

    pub fn create_project(&self, name: &str) -> Result<Project, BoardError> {
        let conn = self.lock()?;
        let project = Project {
            id: format!("prj-{}", Uuid::new_v4()),
            name: name.to_string(),
            created_at: Utc::now(),
            directory: None,
            git_url: None,
            default_branch: None,
            instructions: Vec::new(),
            ssh_location: None,
        };
        conn.execute(
            "INSERT INTO projects (id, name, created_at) VALUES (?1, ?2, ?3)",
            params![project.id, project.name, project.created_at.to_rfc3339()],
        )
        .map_err(|e| BoardError::Io(format!("create project: {e}")))?;
        Ok(project)
    }

    pub fn project(&self, id: &str) -> Result<Project, BoardError> {
        let conn = self.lock()?;
        Self::project_in(&conn, id)
    }

    pub(crate) fn project_in(conn: &Connection, id: &str) -> Result<Project, BoardError> {
        let mut stmt = conn
            .prepare(
                "SELECT id, name, created_at, directory, git_url, default_branch, instructions, ssh_location
                 FROM projects WHERE id = ?1",
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        stmt.query_row(params![id], |row| {
            let created: String = row.get(2)?;
            Ok(Project {
                id: row.get(0)?,
                name: row.get(1)?,
                created_at: created.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
                directory: row.get(3)?,
                git_url: row.get(4)?,
                default_branch: row.get(5)?,
                instructions: project_instructions(row)?,
                ssh_location: project_ssh_location(row)?,
            })
        })
        .map_err(|_| BoardError::NotFound(id.to_string()))
    }

    /// Change the operator-configured list of checkout-relative guidance patterns.
    pub fn set_project_instructions(
        &self,
        id: &str,
        instructions: &[String],
    ) -> Result<(), BoardError> {
        self.update_project_configuration(id, |paths, _, _| {
            *paths = instructions.to_vec();
            Ok(())
        })
        .map(|_| ())
    }

    pub fn project_settings(
        &self,
        id: &str,
    ) -> Result<crate::sandbox::ProjectSettings, BoardError> {
        let conn = self.lock()?;
        Self::project_settings_in(&conn, id)
    }

    pub(crate) fn project_settings_in(
        conn: &rusqlite::Connection,
        id: &str,
    ) -> Result<crate::sandbox::ProjectSettings, BoardError> {
        let settings: Option<String> = conn
            .query_row(
                "SELECT worker_settings FROM projects WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .map_err(|err| match err {
                rusqlite::Error::QueryReturnedNoRows => BoardError::NotFound(id.into()),
                _ => BoardError::Io(err.to_string()),
            })?;
        let mut settings: crate::sandbox::ProjectSettings = settings
            .map(|json| serde_json::from_str(&json).map_err(|err| BoardError::Io(err.to_string())))
            .transpose()
            .map(Option::unwrap_or_default)?;
        auto_retry::read_setting_in(&conn, id, &mut settings)?;
        Ok(settings)
    }

    pub fn set_project_settings(
        &self,
        id: &str,
        settings: &crate::sandbox::ProjectSettings,
    ) -> Result<(), BoardError> {
        self.update_project_configuration(id, |_, current, _| {
            *current = settings.clone();
            Ok(())
        })
        .map(|_| ())
    }

    pub(crate) fn read_project_configuration(
        conn: &Connection,
        id: &str,
    ) -> Result<ProjectConfiguration, BoardError> {
        let (paths, settings, formatters): (Option<String>, Option<String>, Option<String>) = conn
            .query_row(
                "SELECT instructions, worker_settings, formatter_settings FROM projects WHERE id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(board_io)?
            .ok_or_else(|| BoardError::NotFound(id.into()))?;
        let paths = serde_json::from_str(paths.as_deref().unwrap_or("[]"))
            .map_err(|err| BoardError::Corrupt(err.to_string()))?;
        let mut settings = serde_json::from_str(settings.as_deref().unwrap_or("{}"))
            .map_err(|err| BoardError::Corrupt(err.to_string()))?;
        auto_retry::read_setting_in(conn, id, &mut settings)?;
        let formatters = serde_json::from_str(formatters.as_deref().unwrap_or("{}"))
            .map_err(|err| BoardError::Corrupt(err.to_string()))?;
        Ok((paths, settings, formatters))
    }

    pub(crate) fn project_configuration(
        &self,
        id: &str,
    ) -> Result<ProjectConfiguration, BoardError> {
        Self::read_project_configuration(&*self.lock()?, id)
    }

    pub(crate) fn publication_mode(
        &self,
        project: &str,
    ) -> Result<crate::policy::Policy, BoardError> {
        review::publication_mode(&*self.lock()?, project)
    }

    /// Apply a settings change against one row version, with no partial write
    /// if validation fails or a concurrent PATCH updates another field.
    pub(crate) fn update_project_configuration(
        &self,
        id: &str,
        update: impl FnOnce(
            &mut Vec<String>,
            &mut crate::sandbox::ProjectSettings,
            &mut crate::formatters::Settings,
        ) -> Result<(), BoardError>,
    ) -> Result<ProjectConfiguration, BoardError> {
        self.update_project_configuration_and_policy(id, None, update)
    }

    pub(crate) fn update_project_configuration_and_policy(
        &self,
        id: &str,
        policy: Option<crate::policy::Policy>,
        update: impl FnOnce(
            &mut Vec<String>,
            &mut crate::sandbox::ProjectSettings,
            &mut crate::formatters::Settings,
        ) -> Result<(), BoardError>,
    ) -> Result<ProjectConfiguration, BoardError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(board_io)?;
        let (mut paths, mut settings, mut formatters) = Self::read_project_configuration(&tx, id)?;
        let previous = (settings.auto_retry, settings.auto_retry_mark);
        let columns = |paths: &Vec<String>,
                       settings: &crate::sandbox::ProjectSettings,
                       formatters: &crate::formatters::Settings|
         -> Result<[String; 3], BoardError> {
            let encode = |err: serde_json::Error| BoardError::Io(err.to_string());
            // `auto_retry` has its own table: the previous release refuses
            // unknown fields here.
            let mut stored = settings.clone();
            stored.auto_retry = false;
            stored.auto_retry_mark = None;
            Ok([
                serde_json::to_string(paths).map_err(encode)?,
                serde_json::to_string(&stored).map_err(encode)?,
                serde_json::to_string(formatters).map_err(encode)?,
            ])
        };
        let before = columns(&paths, &settings, &formatters)?;
        update(&mut paths, &mut settings, &mut formatters)?;
        // The controller owns the mark: it moves each time the setting turns
        // on, so only later blocks are retried.
        settings.auto_retry_mark = match (settings.auto_retry, previous) {
            (false, _) => None,
            (true, (true, mark @ Some(_))) => mark,
            (true, _) => Some(auto_retry::last_event_in(&tx)?),
        };
        if paths
            .iter()
            .any(|path| !crate::instructions::valid_pattern(path))
        {
            return Err(BoardError::Io(
                "instructions must be valid relative file or glob patterns".into(),
            ));
        }
        crate::browser_proxy::validate_allowlist(&settings.sandbox.browser_allowlist)
            .map_err(BoardError::Io)?;
        let after = columns(&paths, &settings, &formatters)?;
        // A change of `auto_retry` alone is not a project change: it must not
        // fire the triggers on these columns.
        if before != after || previous.0 == settings.auto_retry {
            tx.execute(
                "UPDATE projects SET instructions = ?1, worker_settings = ?2, formatter_settings = ?3 WHERE id = ?4",
                params![after[0], after[1], after[2], id],
            )
            .map_err(board_io)?;
        }
        auto_retry::write_setting_in(&tx, id, settings.auto_retry_mark)?;
        if let Some(mode) = policy {
            crate::publish::set_project_mode(&tx, id, mode)
                .map_err(|err| BoardError::Io(err.to_string()))?;
        }
        tx.commit().map_err(board_io)?;
        Ok((paths, settings, formatters))
    }

    pub(crate) fn record_sandbox_event(
        &self,
        card_id: &str,
        detail: &str,
    ) -> Result<(), BoardError> {
        Self::event(&*self.lock()?, card_id, "sandbox.unconfined", detail)
    }

    /// A card comment that says one thing about its runs one time.
    pub(crate) fn record_notice_once(&self, card_id: &str, text: &str) -> Result<(), BoardError> {
        if self
            .events(card_id)?
            .iter()
            .any(|event| event.detail == text)
        {
            return Ok(());
        }
        Self::event(&*self.lock()?, card_id, "card.commented", text)
    }

    /// True while the open attempt of a card runs its check.
    pub(crate) fn checking(&self, card: &str) -> Result<bool, BoardError> {
        self.lock()?
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM card_run_states s JOIN attempts a ON a.id=s.attempt_id
                 WHERE a.card_id=?1 AND json_extract(a.payload,'$.finished_at') IS NULL
                   AND json_extract(s.state,'$.stage')='verify')",
                [card],
                |row| row.get(0),
            )
            .map_err(board_io)
    }

    /// The audit of a root request: who approved what and how it ended.
    pub(crate) fn record_root(
        &self,
        card_id: &str,
        kind: &str,
        detail: &str,
    ) -> Result<(), BoardError> {
        Self::event(&*self.lock()?, card_id, kind, detail)
    }

    pub(crate) fn record_schedule_failure(
        &self,
        card_id: &str,
        detail: &str,
    ) -> Result<(), BoardError> {
        Self::event(&*self.lock()?, card_id, "schedule.card_failed", detail)
    }

    /// Keep the background sweep from starting this card until the operator
    /// starts it. Set by "Approve plan only" and by releasing a run.
    pub(crate) fn hold_auto_dispatch(&self, card_id: &str) -> Result<(), BoardError> {
        Self::hold_in(&*self.lock()?, card_id)
    }

    pub(crate) fn hold_in(conn: &Connection, card_id: &str) -> Result<(), BoardError> {
        if Self::auto_dispatch_held_in(conn, card_id)? {
            return Ok(());
        }
        Self::event(
            conn,
            card_id,
            "dispatch.hold",
            "On hold: start it with Run.",
        )
    }

    /// End the hold. A manual start, a move to Ready and a resume do this.
    pub(crate) fn release_auto_dispatch_hold(&self, card_id: &str) -> Result<(), BoardError> {
        Self::release_hold_in(&*self.lock()?, card_id)
    }

    pub fn auto_dispatch_held(&self, card_id: &str) -> Result<bool, BoardError> {
        Self::auto_dispatch_held_in(&*self.lock()?, card_id)
    }

    pub(super) fn auto_dispatch_held_in(
        conn: &Connection,
        card_id: &str,
    ) -> Result<bool, BoardError> {
        let last = conn
            .query_row(
                "SELECT kind FROM events WHERE card_id = ?1
                 AND kind IN ('dispatch.hold', 'dispatch.hold_cleared')
                 ORDER BY seq DESC LIMIT 1",
                params![card_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(board_io)?;
        Ok(last.as_deref() == Some("dispatch.hold"))
    }

    pub(super) fn release_hold_in(conn: &Connection, card_id: &str) -> Result<(), BoardError> {
        if Self::auto_dispatch_held_in(conn, card_id)? {
            Self::event(
                conn,
                card_id,
                "dispatch.hold_cleared",
                "The operator started it.",
            )?;
        }
        Ok(())
    }

    /// Remove a project that was created but never enrolled successfully.
    /// Used to roll back a failed clone; only empty projects are eligible.
    pub fn delete_project(&self, id: &str) -> Result<(), BoardError> {
        let conn = self.lock()?;
        let cards: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM cards WHERE project_id = ?1",
                params![id],
                |row| row.get(0),
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        if cards > 0 {
            return Err(BoardError::InvalidTransition {
                from: CardStatus::Draft,
                to: CardStatus::Canceled,
            });
        }
        conn.execute("DELETE FROM events WHERE card_id = ?1", params![id])
            .map_err(|e| BoardError::Io(e.to_string()))?;
        auto_retry::write_setting_in(&conn, id, None)?;
        conn.execute("DELETE FROM projects WHERE id = ?1", params![id])
            .map_err(|e| BoardError::Io(e.to_string()))?;
        Ok(())
    }

    /// Associate a project with a working directory and optional SSH remote.
    /// A project enrolled on an SSH remote has no local checkout; writing a
    /// local directory here would bypass that state, so it is refused.
    pub fn set_project_location(
        &self,
        id: &str,
        directory: &str,
        git_url: Option<&str>,
        default_branch: Option<&str>,
    ) -> Result<Project, BoardError> {
        let _location = self.lock_project_locations()?;
        let conn = self.lock()?;
        let ssh: Option<Option<String>> = conn
            .query_row(
                "SELECT ssh_location FROM projects WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| BoardError::Io(e.to_string()))?;
        if ssh.flatten().is_some() {
            return Err(BoardError::LocationConflict(
                "This project is enrolled on an SSH remote. Detach it or relocate the remote location instead of setting a local directory.".into(),
            ));
        }
        let changed = conn
            .execute(
                "UPDATE projects SET directory = ?1, git_url = ?2, default_branch = ?3 WHERE id = ?4",
                params![directory, git_url, default_branch, id],
            )
            .map_err(|e| BoardError::Io(e.to_string()))?;
        if changed == 0 {
            return Err(BoardError::NotFound(id.to_string()));
        }
        Self::event_static(&conn, id, "project.location", directory)
            .map_err(|e| BoardError::Io(e.to_string()))?;
        drop(conn);
        self.project(id)
    }

    /// Enroll the project checkout on a remote SSH host. The local
    /// `directory` becomes NULL and the remote path is stored only in
    /// `ssh_location`. Fails while the project has an active run.
    pub fn attach_ssh_location(
        &self,
        id: &str,
        location: &SshLocation,
    ) -> Result<Project, BoardError> {
        let _guard = self.lock_project_locations()?;
        {
            let mut conn = self.lock()?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(board_io)?;
            Self::require_project_idle_in(&tx, id)?;
            match Self::ssh_state_in(&tx, id)? {
                None => return Err(BoardError::NotFound(id.to_string())),
                Some(Some(_)) => {
                    return Err(BoardError::LocationConflict(
                        "This project is already enrolled on an SSH remote. Relocate the remote location instead.".into(),
                    ));
                }
                Some(None) => {}
            }
            let payload =
                serde_json::to_string(location).map_err(|e| BoardError::Corrupt(e.to_string()))?;
            tx.execute(
                "UPDATE projects SET ssh_location = ?1, directory = NULL WHERE id = ?2",
                params![payload, id],
            )
            .map_err(board_io)?;
            Self::event_static(
                &tx,
                id,
                "project.ssh_attached",
                &format!("{}:{}", location.profile_id, location.directory),
            )
            .map_err(|e| BoardError::Io(e))?;
            tx.commit().map_err(board_io)?;
        }
        self.project(id)
    }

    /// Clear the SSH enrollment. The project keeps no local checkout until
    /// one is enrolled. Fails while the project has an active run.
    pub fn detach_ssh_location(&self, id: &str) -> Result<Project, BoardError> {
        let _guard = self.lock_project_locations()?;
        {
            let mut conn = self.lock()?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(board_io)?;
            Self::require_project_idle_in(&tx, id)?;
            match Self::ssh_state_in(&tx, id)? {
                None => return Err(BoardError::NotFound(id.to_string())),
                Some(Some(current)) => {
                    tx.execute(
                        "UPDATE projects SET ssh_location = NULL WHERE id = ?1",
                        params![id],
                    )
                    .map_err(board_io)?;
                    Self::event_static(
                        &tx,
                        id,
                        "project.ssh_detached",
                        &format!("{}:{}", current.profile_id, current.directory),
                    )
                    .map_err(|e| BoardError::Io(e))?;
                }
                Some(None) => {
                    return Err(BoardError::LocationConflict(
                        "This project has no SSH remote to detach.".into(),
                    ));
                }
            }
            tx.commit().map_err(board_io)?;
        }
        self.project(id)
    }

    /// Move an SSH project to another remote location. Admin authorization
    /// belongs to the caller; this method requires the current location to
    /// match `expected` and the project to be idle. Cards, events and
    /// history are preserved and nothing is copied.
    pub fn relocate_ssh_location(
        &self,
        id: &str,
        expected: &SshLocation,
        next: &SshLocation,
    ) -> Result<Project, BoardError> {
        let _guard = self.lock_project_locations()?;
        {
            let mut conn = self.lock()?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(board_io)?;
            Self::require_project_idle_in(&tx, id)?;
            match Self::ssh_state_in(&tx, id)? {
                None => return Err(BoardError::NotFound(id.to_string())),
                Some(Some(current)) if current == *expected => {}
                Some(Some(_)) => {
                    return Err(BoardError::LocationConflict(
                        "The remote location changed since it was read. Reload it before relocating.".into(),
                    ));
                }
                Some(None) => {
                    return Err(BoardError::LocationConflict(
                        "This project has no SSH remote to relocate.".into(),
                    ));
                }
            }
            let payload =
                serde_json::to_string(next).map_err(|e| BoardError::Corrupt(e.to_string()))?;
            tx.execute(
                "UPDATE projects SET ssh_location = ?1 WHERE id = ?2",
                params![payload, id],
            )
            .map_err(board_io)?;
            Self::event_static(
                &tx,
                id,
                "project.ssh_relocated",
                &format!(
                    "{}:{} -> {}:{}",
                    expected.profile_id, expected.directory, next.profile_id, next.directory
                ),
            )
            .map_err(|e| BoardError::Io(e))?;
            tx.commit().map_err(board_io)?;
        }
        self.project(id)
    }

    /// One atomic compare-and-set of the project checkout location: inside
    /// a single immediate transaction the idle guard, the exact expected
    /// local directory and the exact expected SSH location are verified
    /// before the write. Cards, events and history are preserved and
    /// nothing is copied.
    pub fn transition_ssh_location(
        &self,
        id: &str,
        expected: &LocationExpectation,
        target: LocationTarget,
    ) -> Result<Project, BoardError> {
        let _guard = self.lock_project_locations()?;
        {
            let mut conn = self.lock()?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(board_io)?;
            Self::require_project_idle_in(&tx, id)?;
            let row: Option<(Option<String>, Option<String>)> = tx
                .query_row(
                    "SELECT directory, ssh_location FROM projects WHERE id = ?1",
                    params![id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(|e| BoardError::Io(e.to_string()))?;
            let Some((directory, ssh_payload)) = row else {
                return Err(BoardError::NotFound(id.to_string()));
            };
            let current: Option<SshLocation> = match ssh_payload {
                Some(payload) => serde_json::from_str(&payload)
                    .map_err(|_| BoardError::Corrupt("ssh_location does not parse".into()))?,
                None => None,
            };
            if directory != expected.directory {
                return Err(BoardError::LocationConflict(
                    "The local checkout changed since it was read. Reload it before changing the location.".into(),
                ));
            }
            if current != expected.ssh_location {
                return Err(BoardError::LocationConflict(
                    "The remote location changed since it was read. Reload it before relocating."
                        .into(),
                ));
            }
            match (&target, current) {
                (LocationTarget::Detach, Some(current)) => {
                    tx.execute(
                        "UPDATE projects SET ssh_location = NULL WHERE id = ?1",
                        params![id],
                    )
                    .map_err(board_io)?;
                    Self::event_static(
                        &tx,
                        id,
                        "project.ssh_detached",
                        &format!("{}:{}", current.profile_id, current.directory),
                    )
                    .map_err(|e| BoardError::Io(e))?;
                }
                (LocationTarget::Detach, None) => {
                    return Err(BoardError::LocationConflict(
                        "This project has no SSH remote to detach.".into(),
                    ));
                }
                (LocationTarget::Ssh(next), _) => {
                    let payload = serde_json::to_string(next)
                        .map_err(|e| BoardError::Corrupt(e.to_string()))?;
                    let event = if expected.ssh_location.is_some() {
                        "project.ssh_relocated"
                    } else {
                        "project.ssh_attached"
                    };
                    let detail = match &expected.ssh_location {
                        Some(previous) => format!(
                            "{}:{} -> {}:{}",
                            previous.profile_id,
                            previous.directory,
                            next.profile_id,
                            next.directory
                        ),
                        None => format!("{}:{}", next.profile_id, next.directory),
                    };
                    tx.execute(
                        "UPDATE projects SET ssh_location = ?1, directory = NULL WHERE id = ?2",
                        params![payload, id],
                    )
                    .map_err(board_io)?;
                    Self::event_static(&tx, id, event, &detail).map_err(|e| BoardError::Io(e))?;
                }
            }
            tx.commit().map_err(board_io)?;
        }
        self.project(id)
    }

    /// `Ok(None)` is no such project; `Some(None)` is a project without an
    /// SSH remote; `Some(Some(_))` is the enrolled remote location.
    pub(super) fn ssh_state_in(
        conn: &Connection,
        id: &str,
    ) -> Result<Option<Option<SshLocation>>, BoardError> {
        let row: Option<Option<String>> = conn
            .query_row(
                "SELECT ssh_location FROM projects WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| BoardError::Io(e.to_string()))?;
        match row {
            None => Ok(None),
            Some(None) => Ok(Some(None)),
            Some(Some(payload)) => serde_json::from_str(&payload)
                .map(Some)
                .map_err(|_| BoardError::Corrupt("ssh_location does not parse".into())),
        }
    }

    /// True while any card of the project runs or holds an unfinished
    /// attempt. A location transition must not race a live worker.
    pub(super) fn require_project_idle_in(
        conn: &Connection,
        project_id: &str,
    ) -> Result<(), BoardError> {
        let running: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM cards WHERE project_id = ?1 AND status = 'running'",
                params![project_id],
                |row| row.get(0),
            )
            .map_err(board_io)?;
        let unfinished: i64 = if running > 0 {
            running
        } else {
            conn.query_row(
                "SELECT COUNT(*) FROM attempts a JOIN cards c ON c.id = a.card_id
                 WHERE c.project_id = ?1 AND json_extract(a.payload, '$.finished_at') IS NULL",
                params![project_id],
                |row| row.get(0),
            )
            .map_err(board_io)?
        };
        if unfinished > 0 {
            return Err(BoardError::ProjectBusy(format!(
                "Project {project_id} has an active run. Wait for it to finish before changing the checkout location."
            )));
        }
        Ok(())
    }

    /// Serialize enrollment with operations that check the recorded location
    /// and then make local writes. Acquire before the board connection lock.
    pub(crate) fn lock_project_locations(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, ()>, BoardError> {
        // The lock guards no value.
        Ok(self
            .project_locations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
    }
}
