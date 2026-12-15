use super::{Owner, Settings, Store, Ticket};
use crate::subagents::Cancellation;
use std::ffi::OsStr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) const HOLD_TIMEOUT: &str = "Maximum resource hold time reached";
pub(crate) const STOPPED: &str = "Resource ticket canceled";

#[derive(Clone)]
pub(crate) struct Scope {
    store: Arc<Store>,
    owner: Owner,
    lifecycle: Option<Arc<crate::lifecycle::Lifecycle>>,
    call: Option<String>,
    effect: Option<String>,
    explicit: Option<(String, bool, Option<u64>)>,
    inspect: Option<Vec<String>>,
    cancellation: Option<Cancellation>,
    progress: Option<(String, std::sync::mpsc::Sender<serde_json::Value>)>,
    board: Option<Arc<crate::board::Board>>,
    formatters: Arc<std::sync::atomic::AtomicUsize>,
}

impl Scope {
    pub(crate) fn new(
        store: Arc<Store>,
        run_id: &str,
        session_id: Option<&str>,
        card_id: Option<&str>,
    ) -> Self {
        Self {
            store,
            owner: Owner {
                run_id: run_id.into(),
                session_id: session_id.map(str::to_owned),
                card_id: card_id.map(str::to_owned),
            },
            lifecycle: None,
            call: None,
            effect: None,
            explicit: None,
            inspect: None,
            cancellation: None,
            progress: None,
            board: None,
            formatters: Default::default(),
        }
    }

    pub(crate) fn worker(mut self, lifecycle: Arc<crate::lifecycle::Lifecycle>) -> Self {
        self.lifecycle = Some(lifecycle);
        self
    }

    pub(crate) fn card_board(mut self, board: Arc<crate::board::Board>) -> Self {
        self.board = Some(board);
        self
    }

    pub(crate) fn cancellation(mut self, token: Option<&Cancellation>) -> Self {
        self.cancellation = token.cloned();
        self
    }

    pub(crate) fn call(mut self, call: &str, effect: Option<&str>) -> Self {
        self.call = (!call.is_empty()).then(|| call.into());
        self.effect = effect.map(str::to_owned);
        self
    }

    pub(crate) fn progress(
        mut self,
        name: &str,
        sender: &std::sync::mpsc::Sender<serde_json::Value>,
    ) -> Self {
        self.progress = Some((name.into(), sender.clone()));
        self
    }

    pub(crate) fn for_command(mut self, command: &[String]) -> Self {
        self.inspect = Some(command.to_vec());
        // A call can format several files. Each formatter invocation has its
        // own ticket; it must not consume the original command's ticket. The
        // derived effect lets the call's wait receipt include formatter waits.
        let n = self
            .formatters
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.effect = self.effect.map(|effect| format!("{effect}:fmt:{n}"));
        self.explicit = None;
        self
    }

    pub(crate) fn explicit(mut self, resource: &str, exclusive: bool, hold: Option<u64>) -> Self {
        self.explicit = Some((resource.into(), exclusive, hold));
        self
    }

    pub(crate) fn token(&self) -> Option<&Cancellation> {
        self.cancellation.as_ref()
    }

    pub(crate) fn command<S: AsRef<OsStr>>(
        &self,
        program: &str,
        args: &[S],
    ) -> Result<Option<Permit>, String> {
        let (settings, _) = self
            .store
            .settings_in(&*self.store.db.lock().map_err(super::error)?)?;
        let args: Vec<_> = args.iter().map(|s| s.as_ref().to_string_lossy()).collect();
        let args = std::iter::once(program).chain(args.iter().map(|s| s.as_ref()));
        let build = if let Some(tokens) = &self.inspect {
            detects(tokens.iter().map(String::as_str).collect(), &settings, 0)
        } else {
            detects(args.collect(), &settings, 0)
        };
        if let Some((resource, exclusive, hold)) = &self.explicit {
            // Use a consistent order when a heavy command also needs a
            // different resource. A GPU slot is not a build-slot override.
            if build && resource != "build" {
                let (first, second) = if resource.as_str() < "build" {
                    ((resource.as_str(), *exclusive), ("build", false))
                } else {
                    (("build", false), (resource.as_str(), *exclusive))
                };
                let prior = self.reserve(first.0, first.1, *hold, None)?;
                let mut permit = self.reserve(second.0, second.1, *hold, Some(&prior))?;
                permit.additional = Some(Box::new(prior));
                return Ok(Some(permit));
            }
            let permit = self.reserve(resource, *exclusive, *hold, None)?;
            Ok(Some(permit))
        } else {
            self.ensure_active()?;
            let tickets = self.store.bind_manual(&self.owner)?;
            let have_build = tickets.iter().any(|ticket| ticket.resource == "build");
            let mut manual = None;
            for ticket in tickets {
                let mut permit = self.permit(ticket, true);
                permit.additional = manual.map(Box::new);
                manual = Some(permit);
            }
            if build && !have_build {
                let mut permit = self.reserve("build", false, None, manual.as_ref())?;
                permit.additional = manual.map(Box::new);
                Ok(Some(permit))
            } else {
                Ok(manual)
            }
        }
    }

    fn reserve(
        &self,
        resource: &str,
        exclusive: bool,
        hold: Option<u64>,
        prior: Option<&Permit>,
    ) -> Result<Permit, String> {
        self.ensure_active()?;
        let t = self.store.enqueue(
            &self.owner,
            resource,
            exclusive,
            hold,
            self.call.as_deref(),
            self.effect.as_deref(),
            true,
        )?;
        let id = t.id.clone();
        let t = match self.wait(t, true, prior) {
            Ok(ticket) if ticket.state == "held" => ticket,
            Ok(ticket) => {
                return Err(ticket
                    .reason
                    .unwrap_or_else(|| format!("Resource ticket is {}.", ticket.state)))
            }
            Err(err) => {
                let _ = self.store.release(&id, &self.owner, &err);
                return Err(err);
            }
        };
        if let Err(err) = self.ensure_active() {
            let _ = self.store.release(&id, &self.owner, &err);
            return Err(err);
        }
        // For the same stable key an existing started claim is unknown,
        // including a crash between this commit and spawning the process.
        // A second caller must not release or replay that claim.
        self.store.start_runner(&self.owner, &id)?;
        Ok(self.permit(t, false))
    }

    fn permit(&self, t: Ticket, manual: bool) -> Permit {
        let budget = (t.deadline.expect("held ticket has deadline") - chrono::Utc::now())
            .to_std()
            .unwrap_or_default();
        Permit {
            ticket: t.id,
            store: self.store.clone(),
            deadline: Instant::now() + budget,
            expired: std::sync::atomic::AtomicBool::new(false),
            additional: None,
            manual,
        }
    }

    fn ensure_active(&self) -> Result<(), String> {
        if let Some(reason) = self.token().and_then(Cancellation::reason) {
            return Err(reason.into());
        }
        if let Some(lifecycle) = &self.lifecycle {
            if !lifecycle
                .needs_terminal(&self.owner.run_id)
                .map_err(super::error)?
            {
                return Err("The owning worker has ended.".into());
            }
        }
        if let Some((board, card)) = self.board.as_ref().zip(self.owner.card_id.as_deref()) {
            if board.card(card).map_err(super::error)?.status != crate::board::CardStatus::Running {
                return Err("The owning card attempt stopped.".into());
            }
        }
        Ok(())
    }

    fn check_manual(&self) -> Result<(), String> {
        self.ensure_active()?;
        if self.owner.session_id.is_none() {
            return Err("A manual hold needs a recorded session. Use resource_run instead.".into());
        }
        Ok(())
    }

    pub(crate) fn acquire(
        &self,
        resource: &str,
        exclusive: bool,
        hold: Option<u64>,
    ) -> Result<Ticket, String> {
        self.check_manual()?;
        let t = self.store.enqueue(
            &self.owner,
            resource,
            exclusive,
            hold,
            self.call.as_deref(),
            self.effect.as_deref(),
            false,
        )?;
        if let Err(reason) = self.ensure_active() {
            let _ = self.store.release(&t.id, &self.owner, &reason);
            return Err(reason);
        }
        Ok(t)
    }

    pub(crate) fn wait_ticket(&self, id: &str) -> Result<Ticket, String> {
        self.check_manual()?;
        let t = self.store.poll(&self.owner, id, self.call.as_deref())?;
        let result = self.wait(t, false, None);
        if let Err(reason) = &result {
            let _ = self.store.release(id, &self.owner, reason);
        }
        result
    }

    pub(crate) fn release(&self, id: &str) -> Result<Ticket, String> {
        self.store
            .release(id, &self.owner, "Released by the ticket owner.")
    }

    pub(crate) fn status(&self) -> Result<super::Snapshot, String> {
        self.store.snapshot()
    }

    fn wait(&self, mut t: Ticket, command: bool, prior: Option<&Permit>) -> Result<Ticket, String> {
        let mut beat = Instant::now();
        let mut last_update = None;
        let began_waiting = t.state == "waiting";
        while t.state == "waiting" {
            self.ensure_active()?;
            if let Some(reason) = prior.and_then(Permit::stop_reason) {
                return Err(reason.into());
            }
            if last_update.is_none_or(|(pos, when): (Option<usize>, Instant)| {
                pos != t.position || when.elapsed() >= Duration::from_secs(10)
            }) {
                self.report(&t, "queued");
                last_update = Some((t.position, Instant::now()));
            }
            if Instant::now() >= beat {
                if let Some(lifecycle) = &self.lifecycle {
                    lifecycle
                        .heartbeat(
                            &self.owner.run_id,
                            &format!(
                                "waiting for {} slot (position {})",
                                t.resource,
                                t.position.unwrap_or(1)
                            ),
                            None,
                        )
                        .map_err(super::error)?;
                }
                beat = Instant::now() + Duration::from_secs(2);
            }
            std::thread::sleep(Duration::from_millis(250));
            t = self.store.poll(
                &self.owner,
                &t.id,
                (!command).then_some(self.call.as_deref()).flatten(),
            )?;
        }
        if began_waiting && t.state == "held" {
            self.report(&t, "granted");
        }
        Ok(t)
    }

    fn report(&self, ticket: &Ticket, state: &str) {
        let Some((name, sender)) = &self.progress else {
            return;
        };
        let now = ticket.granted_at.unwrap_or_else(chrono::Utc::now);
        let _ = sender.send(serde_json::json!({
            "id":self.call,"name":name,"resource":ticket.resource,"ticket":ticket.id,
            "exclusive":ticket.exclusive,"state":state,"position":ticket.position,
            "wait_seconds":ticket.wait_seconds,
            "waited_seconds":(now-ticket.created_at).num_seconds().max(0)
        }));
    }
}

pub(crate) struct Permit {
    store: Arc<Store>,
    ticket: String,
    deadline: Instant,
    expired: std::sync::atomic::AtomicBool,
    additional: Option<Box<Permit>>,
    manual: bool,
}

impl Permit {
    pub(crate) fn timed_out(&self) -> bool {
        self.expired.load(std::sync::atomic::Ordering::Relaxed)
            || self.additional.as_deref().is_some_and(Self::timed_out)
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub(crate) fn record_group(&self, group: &super::process::Group) -> Result<(), String> {
        self.store.record_group(&self.ticket, group)
    }
    pub(crate) fn stop_reason(&self) -> Option<&'static str> {
        if Instant::now() >= self.deadline {
            self.expired();
            return Some(HOLD_TIMEOUT);
        }
        if let Some(reason) = self.additional.as_deref().and_then(Self::stop_reason) {
            return Some(reason);
        }
        // A lost store connection cannot authorize continuing a resource hold.
        let held = self.store.db.lock().ok().and_then(|db| {
            db.prepare_cached("SELECT state='held' FROM tickets WHERE id=?1")
                .ok()?
                .query_row([&self.ticket], |r| r.get::<_, bool>(0))
                .ok()
        });
        (held != Some(true)).then_some(STOPPED)
    }

    fn expired(&self) {
        self.expired
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn before_spawn(&self) -> Result<(), &'static str> {
        if let Some(reason) = self.stop_reason() {
            return Err(reason);
        }
        Ok(())
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let expired = self.expired.load(std::sync::atomic::Ordering::Relaxed);
        let reason = if expired {
            HOLD_TIMEOUT
        } else {
            "Command ended."
        };
        let mut finish = self
            .store
            .finish(&self.ticket, reason, expired, self.manual);
        for delay in [25, 75, 225] {
            if finish.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(delay));
            finish = self
                .store
                .finish(&self.ticket, reason, expired, self.manual);
        }
        self.store.forget_runner(&self.ticket);
        if let Err(err) = finish {
            eprintln!("{err}");
        }
    }
}

pub(super) fn valid_prefix(prefix: &str) -> bool {
    !prefix.trim().is_empty()
        && prefix.split_whitespace().all(|word| {
            word.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b'+'))
        })
}

fn basename(program: &str) -> &str {
    Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program)
}

fn detects(mut words: Vec<&str>, settings: &Settings, depth: usize) -> bool {
    if depth >= 5 {
        return false;
    }
    loop {
        let Some(&word) = words.first() else {
            return false;
        };
        if matches!(
            basename(word),
            "exec"
                | "command"
                | "env"
                | "time"
                | "nice"
                | "nohup"
                | "if"
                | "then"
                | "elif"
                | "else"
                | "do"
                | "!"
                | "{"
        ) || word.contains('=')
            || word.starts_with('-')
        {
            words.remove(0);
        } else if basename(word) == "timeout" {
            words.remove(0);
            while let Some(option) = words.first().filter(|opt| opt.starts_with('-')) {
                let separate_value = matches!(*option, "-k" | "-s" | "--kill-after" | "--signal");
                words.remove(0);
                if separate_value && !words.is_empty() {
                    words.remove(0);
                }
            }
            if !words.is_empty() {
                words.remove(0);
            }
        } else {
            break;
        }
    }
    let Some(program) = words.first().map(|name| basename(name)) else {
        return false;
    };
    if matches!(program, "sh" | "bash" | "dash" | "zsh" | "ksh") {
        if let Some(script) = words.windows(2).find_map(|pair| {
            (pair[0].starts_with('-') && !pair[0].starts_with("--") && pair[0].contains('c'))
                .then_some(pair[1])
        }) {
            return shell_segments(script).iter().any(|line| {
                shlex::split(line).is_some_and(|tokens| {
                    detects(
                        tokens.iter().map(String::as_str).collect(),
                        settings,
                        depth + 1,
                    )
                })
            });
        }
    }
    words[0] = program;
    if program == "cargo" {
        // rustup accepts a leading +toolchain.
        if words.get(1).is_some_and(|arg| arg.starts_with('+')) {
            words.remove(1);
        }
    }
    if matches!(
        program,
        "cargo" | "npm" | "pnpm" | "yarn" | "bun" | "go" | "dotnet" | "vite" | "docker"
    ) {
        while words.get(1).is_some_and(|arg| arg.starts_with('-')) {
            let flag = words.remove(1);
            if flag == "--" {
                break;
            }
            if matches!(
                flag,
                "--config"
                    | "-Z"
                    | "--manifest-path"
                    | "--prefix"
                    | "--cwd"
                    | "-C"
                    | "--dir"
                    | "--filter"
                    | "-F"
                    | "--workspace"
                    | "-w"
                    | "--root"
                    | "--mode"
                    | "--context"
                    | "--host"
                    | "-H"
                    | "--loglevel"
            ) && words.len() > 1
            {
                words.remove(1);
            }
        }
    }
    settings.build_commands.iter().any(|rule| {
        let mut fields = rule.split_whitespace();
        fields
            .next()
            .is_some_and(|first| basename(first) == program)
            && fields
                .enumerate()
                .all(|(i, field)| words.get(i + 1) == Some(&field))
    })
}

// Find real command separators, not separators inside a quoted argument.
// This is a scheduling heuristic, not a shell parser or security policy.
fn shell_segments(script: &str) -> Vec<&str> {
    let mut segments = Vec::new();
    let mut start = 0;
    let mut quote = None;
    let mut escape = false;
    let mut comment = false;
    for (offset, c) in script.char_indices() {
        if comment {
            if c == '\n' {
                comment = false;
                start = offset + 1;
            }
        } else if escape {
            escape = false;
        } else if c == '\\' && quote != Some('\'') {
            escape = true;
        } else if quote == Some(c) {
            quote = None;
        } else if quote.is_none() {
            match c {
                '\'' | '"' => quote = Some(c),
                '#' if offset == start || script[..offset].ends_with(char::is_whitespace) => {
                    segments.push(&script[start..offset]);
                    comment = true;
                }
                ';' | '|' | '&' | '\n' | '(' | ')' => {
                    segments.push(&script[start..offset]);
                    start = offset + 1;
                }
                _ => {}
            }
        }
    }
    if !comment {
        segments.push(&script[start..]);
    }
    segments
}

#[cfg(test)]
mod review_tests {
    use super::*;
    #[test]
    fn review_detects_prefixed_package_scripts() {
        for words in [
            vec!["npm", "--prefix", "web", "test"],
            vec!["npm", "--prefix", "web", "run", "build"],
            vec!["pnpm", "--dir", "web", "test"],
            vec!["yarn", "--cwd", "web", "run", "build"],
            vec!["bun", "--cwd", "web", "test"],
        ] {
            assert!(detects(words.clone(), &Settings::default(), 0), "{words:?}");
        }
    }
}
