use super::{
    AgentWorkspaceRules, HostGrant, Mode, Policy, ProjectSettings, Sandbox, WorkspaceMode,
    WorkspaceRules,
};

#[cfg(target_os = "linux")]
#[test]
fn unmetered_shell_exit_closes_inherited_pipes_without_late_output() {
    let mut cmd = std::process::Command::new("sh");
    cmd.args([
        "-c",
        "(sleep 2; printf late; printf late >&2) & printf out; printf err >&2; exit 7",
    ]);
    let token = crate::subagents::Cancellation::detached();
    for cancellation in [Some(&token), None] {
        let (out, reason) = super::command_output(&mut cmd, cancellation, None, true).unwrap();
        assert_eq!(reason, None);
        assert_eq!(out.status.code(), Some(7));
        assert_eq!(out.stdout, b"out");
        assert_eq!(out.stderr, b"err");
    }
}

/// Live members of the process group `leader`.
#[cfg(target_os = "linux")]
fn group_members(leader: i32) -> Vec<i32> {
    std::fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| {
            let pid: i32 = entry.ok()?.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            let mut parts = stat.rsplit_once(") ")?.1.split_whitespace();
            let live = !matches!(parts.next()?, "Z" | "X");
            (live && parts.nth(1)?.parse() == Ok(leader)).then_some(pid)
        })
        .collect()
}

/// A shell that closes its pipes and keeps a background writer alive.
#[cfg(target_os = "linux")]
fn abandoned_writer(panic: bool) {
    let dir = crate::types::scratch_root().join(format!("reap-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut cmd = std::process::Command::new("sh");
    cmd.args([
        "-c",
        "echo $$ > leader; (while :; do echo x >> log; sleep 0.02; done) >/dev/null 2>&1 & exec >/dev/null 2>&1; wait",
    ])
    .current_dir(&dir);
    super::COLLECT_FAULT.set(Some(panic));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        super::command_output(&mut cmd, None, None, true)
    }));
    assert!(match &result {
        Err(_) => panic,
        Ok(result) => !panic && result.is_err(),
    });
    let leader = std::fs::read_to_string(dir.join("leader"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let left = group_members(leader);
    // Clean up before the assertion, so that a failure leaves nothing.
    unsafe { libc::kill(-leader, libc::SIGKILL) };
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(left.is_empty(), "still alive: {left:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_collection_error_leaves_no_live_process_of_the_command() {
    abandoned_writer(false);
}

#[cfg(target_os = "linux")]
#[test]
fn a_collection_panic_leaves_no_live_process_of_the_command() {
    abandoned_writer(true);
}

fn sandbox_with(workspace: WorkspaceMode, mode: Mode) -> Sandbox {
    let mut sandbox = Sandbox::default();
    sandbox.settings.sandbox.workspace = workspace;
    sandbox.settings.sandbox.mode = mode;
    sandbox
}

#[test]
fn terminal_policy_only_admits_explicit_unconfined_workers() {
    // Only Mode::Off qualifies for a terminal session. Required and
    // BestEffort are never admitted, and profile state forces Required
    // even when the setting says off, so neither can weaken the policy.
    assert!(sandbox_with(WorkspaceMode::TrustedLocal, Mode::Off).terminal_policy_allows());
    assert!(!sandbox_with(WorkspaceMode::TrustedLocal, Mode::Required).terminal_policy_allows());
    assert!(!sandbox_with(WorkspaceMode::TrustedLocal, Mode::BestEffort).terminal_policy_allows());
    let state =
        std::env::temp_dir().join(format!("entropy-terminal-policy-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(state.join("profile-memory")).unwrap();
    let mut sandbox = sandbox_with(WorkspaceMode::TrustedLocal, Mode::Off);
    sandbox.state_dir = Some(state.clone());
    assert!(!sandbox.terminal_policy_allows());
    std::fs::remove_dir_all(state).unwrap();
}

#[test]
fn the_specialist_restriction_fails_closed() {
    let state =
        std::env::temp_dir().join(format!("entropy-specialist-scope-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(state.join("profile-memory")).unwrap();
    let mut sandbox = sandbox_with(WorkspaceMode::TrustedLocal, Mode::Off);
    sandbox.state_dir = Some(state.clone());
    sandbox.project = Some("plain".into());
    assert!(sandbox.specialist_restricted(), "no profile store");
    std::fs::write(state.join("profiles.db"), "not a database".repeat(100)).unwrap();
    assert_eq!(
        sandbox.restriction(),
        Some(super::Restriction::Unverified),
        "unreadable profile store"
    );
    assert_eq!(sandbox.effective().reason, Some("unverified"));
    assert!(!sandbox
        .settings
        .isolated_network_notice(sandbox.restriction())
        .contains("has specialist"));
    std::fs::remove_file(state.join("profiles.db")).unwrap();
    crate::profiles::ProfileStore::open(&state.join("profiles.db")).unwrap();
    assert!(!sandbox.specialist_restricted());
    assert!(sandbox.terminal_policy_allows());
    sandbox.project = None;
    assert!(sandbox.specialist_restricted(), "unknown project");
    assert!(!sandbox.terminal_policy_allows());
    // A terminal that decided for the host before the change must not
    // hand its state to a sandboxed command.
    let root = state.with_extension("root");
    std::fs::create_dir_all(&root).unwrap();
    let refused = sandbox.run_with_fds(&root, "true", &[""], &[], None, "target", None, &[2]);
    assert!(refused.is_err_and(|error| error.contains("setting changed")));
    std::fs::remove_dir_all(root).unwrap();
    std::fs::remove_dir_all(state).unwrap();
}

#[test]
fn settings_saved_before_the_workspace_setting_load_as_trusted_local() {
    // A project row saved before the workspace policy existed has no
    // workspace key. It must keep the legacy behaviour, not fail.
    let legacy: Policy = serde_json::from_str(
        r#"{"mode":"required","network":"host","browser_allowlist":["localhost:8888"]}"#,
    )
    .unwrap();
    assert_eq!(legacy.workspace, WorkspaceMode::TrustedLocal);
    let empty: Policy = serde_json::from_str("{}").unwrap();
    assert_eq!(empty.workspace, WorkspaceMode::TrustedLocal);
    assert!(Policy::default().workspace.is_trusted_local());
    // The same holds for the WSL2 opt-in: no key means the native
    // surface, on every platform.
    assert_eq!(legacy.wsl, None);
    assert_eq!(empty.wsl, None);
}

#[test]
fn wsl_options_round_trip_and_stay_out_of_stored_settings_when_off() {
    let off = Policy::default();
    let text = serde_json::to_string(&off).unwrap();
    assert!(!text.contains("wsl"), "{text}");
    let on = Policy {
        wsl: Some(super::WslOptions {
            distro: Some("Ubuntu-24.04".to_string()),
        }),
        ..Default::default()
    };
    let text = serde_json::to_string(&on).unwrap();
    assert!(
        text.contains(r#""wsl":{"distro":"Ubuntu-24.04"}"#),
        "{text}"
    );
    let restored: Policy = serde_json::from_str(&text).unwrap();
    assert_eq!(restored, on);
    // An opt-in without a distro selection runs the default distro.
    let default_distro = Policy {
        wsl: Some(super::WslOptions { distro: None }),
        ..Default::default()
    };
    let text = serde_json::to_string(&default_distro).unwrap();
    assert!(text.contains(r#""wsl":{}"#), "{text}");
    let restored: Policy = serde_json::from_str(&text).unwrap();
    assert_eq!(restored, default_distro);
    // Unknown fields are still rejected.
    assert!(serde_json::from_str::<Policy>(r#"{"wsl":{"nope":true}}"#).is_err());
}

#[test]
fn wsl_distro_names_are_validated_before_a_run_depends_on_them() {
    let ok = super::WslOptions {
        distro: Some("Ubuntu-24.04".to_string()),
    };
    assert!(ok.validate().is_ok());
    let none = super::WslOptions { distro: None };
    assert!(none.validate().is_ok());
    for distro in ["", "   ", "U\u{0007}buntu", &"x".repeat(101)] {
        let bad = super::WslOptions {
            distro: Some(distro.to_string()),
        };
        assert!(bad.validate().is_err(), "{distro:?} must be refused");
    }
}

#[test]
fn workspace_modes_parse_and_reject_unknown_values() {
    assert_eq!(
        serde_json::from_str::<WorkspaceMode>(r#""trusted_local""#).unwrap(),
        WorkspaceMode::TrustedLocal
    );
    assert_eq!(
        serde_json::from_str::<WorkspaceMode>(r#""folder""#).unwrap(),
        WorkspaceMode::Folder
    );
    assert_eq!(
        serde_json::from_str::<WorkspaceMode>(r#""managed""#).unwrap(),
        WorkspaceMode::Managed
    );
    assert!(serde_json::from_str::<WorkspaceMode>(r#""unconfined""#).is_err());
    assert!(WorkspaceMode::Folder.requires_enforcement());
    assert!(WorkspaceMode::Managed.requires_enforcement());
    assert!(!WorkspaceMode::TrustedLocal.requires_enforcement());
}

#[test]
fn trusted_local_is_not_serialized_into_stored_settings() {
    let legacy = Policy::default();
    let text = serde_json::to_string(&legacy).unwrap();
    assert!(!text.contains("workspace"), "{text}");
    let folder = Policy {
        workspace: WorkspaceMode::Folder,
        ..Default::default()
    };
    let text = serde_json::to_string(&folder).unwrap();
    assert!(text.contains(r#""workspace":"folder""#), "{text}");
}

#[test]
fn a_policy_run_is_refused_when_the_surface_cannot_enforce_it() {
    // Trusted local never gates on the workspace policy.
    assert!(sandbox_with(WorkspaceMode::TrustedLocal, Mode::Off)
        .workspace_admission()
        .is_ok());
    assert!(sandbox_with(WorkspaceMode::TrustedLocal, Mode::BestEffort)
        .workspace_admission()
        .is_ok());
    // Folder needs a confined worker: sandbox.mode off cannot enforce it.
    let error = sandbox_with(WorkspaceMode::Folder, Mode::Off)
        .workspace_admission()
        .unwrap_err();
    assert!(error.contains("folder workspace policy"), "{error}");
    assert!(sandbox_with(WorkspaceMode::Folder, Mode::Required)
        .workspace_admission()
        .is_ok());
    assert!(sandbox_with(WorkspaceMode::Folder, Mode::BestEffort)
        .workspace_admission()
        .is_ok());
    // Managed needs a confined worker too: sandbox.mode off cannot
    // enforce it, while an enforcing surface admits the run.
    let error = sandbox_with(WorkspaceMode::Managed, Mode::Off)
        .workspace_admission()
        .unwrap_err();
    assert!(error.contains("managed workspace policy"), "{error}");
    assert!(sandbox_with(WorkspaceMode::Managed, Mode::Required)
        .workspace_admission()
        .is_ok());
    assert!(sandbox_with(WorkspaceMode::Managed, Mode::BestEffort)
        .workspace_admission()
        .is_ok());
}

#[test]
fn only_policy_runs_refuse_the_unconfined_fallback() {
    assert!(sandbox_with(WorkspaceMode::TrustedLocal, Mode::Off)
        .workspace_unconfined_refusal("bwrap unavailable")
        .is_none());
    let error = sandbox_with(WorkspaceMode::Folder, Mode::BestEffort)
        .workspace_unconfined_refusal("bwrap unavailable")
        .unwrap();
    assert!(error.contains("folder workspace policy"), "{error}");
    assert!(error.contains("bwrap unavailable"), "{error}");
    let error = sandbox_with(WorkspaceMode::Managed, Mode::BestEffort)
        .workspace_unconfined_refusal("bwrap unavailable")
        .unwrap();
    assert!(error.contains("managed workspace policy"), "{error}");
}

fn managed_settings(rules: WorkspaceRules) -> ProjectSettings {
    let mut settings = ProjectSettings::default();
    settings.sandbox.workspace = WorkspaceMode::Managed;
    settings.sandbox.workspace_rules = rules;
    settings
}

#[test]
fn workspace_rules_round_trip_and_reject_unknown_and_invalid_shapes() {
    let text = r#"{
        "read": ["src/**"],
        "write": [],
        "agents": {
            "scout": {
                "read": [],
                "write": ["src/kept.rs"],
                "grants": [
                    {"source": "/srv/data", "target": "/mnt/data", "write": true}
                ]
            }
        }
    }"#;
    let rules: WorkspaceRules = serde_json::from_str(text).unwrap();
    assert!(rules.validate().is_ok());
    let encoded = serde_json::to_string(&rules).unwrap();
    let decoded: WorkspaceRules = serde_json::from_str(&encoded).unwrap();
    assert_eq!(rules, decoded);
    // Unknown keys are rejected instead of silently ignored.
    assert!(serde_json::from_str::<WorkspaceRules>(r#"{"nope": []}"#).is_err());
    assert!(serde_json::from_str::<AgentWorkspaceRules>(r#"{"read": [], "nope": 1}"#).is_err());
    // A relative grant source is invalid.
    assert!(HostGrant {
        source: std::path::PathBuf::from("data"),
        target: std::path::PathBuf::from("/mnt/data"),
        write: false,
    }
    .validate()
    .is_err());
    assert!(HostGrant {
        source: std::path::PathBuf::from("/srv/data"),
        target: std::path::PathBuf::from("mnt/data"),
        write: false,
    }
    .validate()
    .is_err());
    // A .. component could hide a target inside the workspace.
    assert!(HostGrant {
        source: std::path::PathBuf::from("/srv/data"),
        target: std::path::PathBuf::from("/mnt/../workspace/data"),
        write: false,
    }
    .validate()
    .is_err());
    // An empty rules object is the default and never serialized into
    // stored settings.
    let empty = WorkspaceRules::default();
    assert!(empty.is_empty());
    let policy = Policy::default();
    assert!(!serde_json::to_string(&policy)
        .unwrap()
        .contains("workspace_rules"));
    let managed = Policy {
        workspace: WorkspaceMode::Managed,
        workspace_rules: rules,
        ..Default::default()
    };
    let text = serde_json::to_string(&managed).unwrap();
    assert!(text.contains("workspace_rules"), "{text}");
}

#[test]
fn managed_without_allowlists_keeps_the_unnarrowed_baseline() {
    // Managed with no rules is the Folder baseline: whole workspace,
    // no narrowing. There is no access object to enforce.
    assert!(
        super::workspace_access(&managed_settings(WorkspaceRules::default()), None)
            .unwrap()
            .is_none()
    );
    // An agent section without allowlists does not narrow either.
    let rules = WorkspaceRules {
        agents: [(
            "scout".to_owned(),
            AgentWorkspaceRules {
                grants: vec![HostGrant {
                    source: "/srv/data".into(),
                    target: "/mnt/data".into(),
                    write: false,
                }],
                ..Default::default()
            },
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    assert!(
        super::workspace_access(&managed_settings(rules), Some("scout"))
            .unwrap()
            .is_none()
    );
    // Folder and trusted local never produce a narrowing object.
    let mut settings = managed_settings(WorkspaceRules {
        read: vec!["src/**".to_owned()],
        ..Default::default()
    });
    settings.sandbox.workspace = WorkspaceMode::Folder;
    assert!(super::workspace_access(&settings, None).unwrap().is_none());
}

#[test]
fn managed_access_narrows_and_deny_wins_over_write_grants() {
    let rules = WorkspaceRules {
        read: vec!["src/**".to_owned()],
        write: vec!["src/kept.rs".to_owned()],
        ..Default::default()
    };
    let access = super::workspace_access(&managed_settings(rules), None)
        .unwrap()
        .expect("allowlists must produce an access object");
    assert!(access.can_read("src/kept.rs"));
    assert!(access.can_read("src/nested/deep.rs"));
    assert!(!access.can_read("outside.txt"));
    // The write allowlist narrows further: a readable path is not
    // writable unless the write allowlist matches too (deny wins).
    assert!(access.can_write("src/kept.rs"));
    assert!(!access.can_write("src/other.rs"));
    assert!(!access.can_write("outside.txt"));
    // A per-agent section narrows further and never broadens.
    let rules = WorkspaceRules {
        read: vec!["src/**".to_owned()],
        agents: [(
            "scout".to_owned(),
            AgentWorkspaceRules {
                read: vec!["src/kept.rs".to_owned()],
                ..Default::default()
            },
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    let access = super::workspace_access(&managed_settings(rules), Some("scout"))
        .unwrap()
        .expect("agent allowlists must produce an access object");
    assert!(access.can_read("src/kept.rs"));
    assert!(!access.can_read("src/other.rs"));
    // Without the agent identity the agent section does not apply.
    let access = super::workspace_access(
        &managed_settings(WorkspaceRules {
            read: vec!["src/**".to_owned()],
            agents: [(
                "scout".to_owned(),
                AgentWorkspaceRules {
                    read: vec!["src/kept.rs".to_owned()],
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        }),
        None,
    )
    .unwrap()
    .expect("project allowlists still narrow");
    assert!(access.can_read("src/other.rs"));
}

#[test]
fn managed_grants_come_only_from_the_running_agents_section() {
    let rules = WorkspaceRules {
        agents: [(
            "scout".to_owned(),
            AgentWorkspaceRules {
                grants: vec![HostGrant {
                    source: "/srv/data".into(),
                    target: "/mnt/data".into(),
                    write: false,
                }],
                ..Default::default()
            },
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    let settings = managed_settings(rules);
    assert_eq!(super::workspace_grants(&settings, Some("scout")).len(), 1);
    assert!(super::workspace_grants(&settings, Some("other")).is_empty());
    assert!(super::workspace_grants(&settings, None).is_empty());
}

#[test]
fn the_narrowing_plan_masks_denied_paths_and_keeps_allowed_writes() {
    let repo = crate::fixture::DisposableRepo::new("sandbox-narrow-plan");
    repo.write("src/kept.rs", "kept\n");
    repo.write("src/hidden.rs", "hidden\n");
    repo.write("outside.txt", "outside\n");
    std::fs::create_dir_all(repo.path("empty-dir")).unwrap();
    let rules = WorkspaceRules {
        read: vec!["src/**".to_owned()],
        write: vec!["src/kept.rs".to_owned()],
        ..Default::default()
    };
    let access = super::workspace_access(&managed_settings(rules), None)
        .unwrap()
        .expect("allowlists must produce an access object");
    let root = repo.root.canonicalize().unwrap();
    let plan = super::narrow_workspace(&root, &access).unwrap();
    let relative = |path: &std::path::Path| {
        let rel = path.strip_prefix(&root).unwrap();
        if rel.as_os_str().is_empty() {
            std::path::PathBuf::from(".")
        } else {
            rel.to_path_buf()
        }
    };
    let describe = |op: &super::NarrowOp| match op {
        super::NarrowOp::Mask(path) => (format!("mask:{}", relative(path).display()), false),
        super::NarrowOp::Bind { path, write } => {
            (format!("bind:{}", relative(path).display()), *write)
        }
    };
    let ops: Vec<_> = plan.ops.iter().map(|op| describe(op)).collect();
    let names: Vec<_> = ops.iter().map(|(name, _)| name.clone()).collect();
    // The whole workspace is masked first; only the allowed entries are
    // re-bound inside it.
    assert_eq!(ops.first().unwrap().0, "mask:.", "ops: {names:?}");
    // Git metadata stays visible so the worker can commit.
    assert!(names.contains(&"bind:.git".to_owned()), "{names:?}");
    // The allowed directory is materialized, then masked again so only
    // its allowed entries survive.
    let src_bind = names.iter().position(|n| n == "bind:src").unwrap();
    let src_mask = names.iter().position(|n| n == "mask:src").unwrap();
    assert!(src_bind < src_mask, "{names:?}");
    // The denied files are never re-bound; the empty directory with no
    // readable file stays masked away.
    assert!(!names.contains(&"bind:outside.txt".to_owned()), "{names:?}");
    assert!(!names.contains(&"bind:empty-dir".to_owned()), "{names:?}");
    // The readable-but-write-denied file is re-bound read-only inside
    // the masked directory.
    assert!(
        names.contains(&"bind:src/hidden.rs".to_owned()),
        "{names:?}"
    );
    assert!(ops
        .iter()
        .all(|(name, write)| !write || name == "bind:src/kept.rs"));
    // Only the write-allowlisted file is bound read-write, and it is
    // the last decision for that directory.
    let writable = plan.writable();
    assert_eq!(
        writable.iter().map(|p| relative(p)).collect::<Vec<_>>(),
        vec![std::path::PathBuf::from("src/kept.rs")]
    );
    // A workspace with no narrowing produces no plan.
    let settings = managed_settings(WorkspaceRules::default());
    let access = super::workspace_access(&settings, None).unwrap();
    assert!(access.is_none());
}

/// A fixture whose top level holds only `.git` plus the caller's files,
/// so no top-level entry is denied and the nested rules carry the test.
fn nested_fixture(label: &str) -> crate::fixture::DisposableRepo {
    let repo = crate::fixture::DisposableRepo::new(label);
    for name in ["app.rs", "parser.rs", "config.rs"] {
        std::fs::remove_file(repo.path(name)).unwrap();
    }
    repo
}

fn describe_ops(plan: &super::NarrowedPaths, root: &std::path::Path) -> Vec<(String, bool)> {
    let relative = |path: &std::path::Path| {
        let rel = path.strip_prefix(root).unwrap();
        if rel.as_os_str().is_empty() {
            std::path::PathBuf::from(".")
        } else {
            rel.to_path_buf()
        }
    };
    plan.ops
        .iter()
        .map(|op| match op {
            super::NarrowOp::Mask(path) => (format!("mask:{}", relative(path).display()), false),
            super::NarrowOp::Bind { path, write } => {
                (format!("bind:{}", relative(path).display()), *write)
            }
        })
        .collect()
}

/// t_0646e16b: a writable carve-out inside a nested directory must be
/// re-bound read-write even when no top-level entry is denied. The old
/// early return skipped every writable re-bind below a clean level.
#[test]
fn nested_writes_are_rebound_without_a_top_level_denial() {
    let repo = nested_fixture("sandbox-nested-writes");
    repo.write("src/kept.rs", "kept\n");
    repo.write("src/hidden.rs", "hidden\n");
    let rules = WorkspaceRules {
        read: vec!["src/**".to_owned()],
        write: vec!["src/kept.rs".to_owned()],
        ..Default::default()
    };
    let access = super::workspace_access(&managed_settings(rules), None)
        .unwrap()
        .expect("allowlists must produce an access object");
    let root = repo.root.canonicalize().unwrap();
    let plan = super::narrow_workspace(&root, &access).unwrap();
    let ops = describe_ops(&plan, &root);
    let names: Vec<_> = ops.iter().map(|(name, _)| name.clone()).collect();
    // The clean top level is not masked; the dirty directory is bound,
    // masked again, and its allowed entries are re-bound inside it.
    assert!(!names.contains(&"mask:.".to_owned()), "{names:?}");
    let src_bind = names
        .iter()
        .position(|n| n == "bind:src")
        .expect("the dirty directory must be re-bound");
    let src_mask = names
        .iter()
        .position(|n| n == "mask:src")
        .expect("the dirty directory must be masked");
    assert!(src_bind < src_mask, "{names:?}");
    // The write-allowlisted file is re-bound read-write, the readable
    // one read-only.
    assert!(
        ops.iter()
            .any(|(name, write)| name == "bind:src/kept.rs" && *write),
        "{names:?}"
    );
    assert!(
        ops.iter()
            .any(|(name, write)| name == "bind:src/hidden.rs" && !*write),
        "{names:?}"
    );
    assert_eq!(
        plan.writable()
            .iter()
            .map(|p| p.strip_prefix(&root).unwrap().to_path_buf())
            .collect::<Vec<_>>(),
        vec![std::path::PathBuf::from("src/kept.rs")]
    );
}

/// t_0646e16b: nested read denials below a clean top level must still
/// hide their files. The old early return skipped the recursion.
#[test]
fn nested_denials_are_enforced_without_a_top_level_denial() {
    let repo = nested_fixture("sandbox-nested-denials");
    repo.write("src/visible.rs", "visible\n");
    repo.write("src/secret.rs", "secret\n");
    repo.write("src/deep/x.rs", "deep\n");
    let rules = WorkspaceRules {
        read: vec!["src/visible.rs".to_owned(), "src/deep/**".to_owned()],
        // A write list that matches no readable file keeps every
        // readable file read-only, isolating the read-denial aspect.
        write: vec!["src/never.rs".to_owned()],
        ..Default::default()
    };
    let access = super::workspace_access(&managed_settings(rules), None)
        .unwrap()
        .expect("allowlists must produce an access object");
    let root = repo.root.canonicalize().unwrap();
    let plan = super::narrow_workspace(&root, &access).unwrap();
    let ops = describe_ops(&plan, &root);
    let names: Vec<_> = ops.iter().map(|(name, _)| name.clone()).collect();
    assert!(!names.contains(&"mask:.".to_owned()), "{names:?}");
    assert!(
        names.contains(&"bind:src/visible.rs".to_owned()),
        "{names:?}"
    );
    assert!(names.contains(&"bind:src/deep".to_owned()), "{names:?}");
    // The denied file is never re-bound inside the masked directory.
    assert!(
        !names.contains(&"bind:src/secret.rs".to_owned()),
        "{names:?}"
    );
    assert!(!names.contains(&"mask:src/deep".to_owned()), "{names:?}");
    assert!(plan.writable().is_empty());
}

/// t_0646e16b: a top-level write allowlist with no top-level denial
/// still gets its read-write re-bind. The old early return dropped it.
#[test]
fn top_level_allowed_writes_are_rebound_without_a_denial() {
    let repo = nested_fixture("sandbox-top-write");
    repo.write("top.txt", "top\n");
    repo.write("notes/a.md", "notes\n");
    let rules = WorkspaceRules {
        read: vec!["top.txt".to_owned(), "notes/**".to_owned()],
        write: vec!["top.txt".to_owned()],
        ..Default::default()
    };
    let access = super::workspace_access(&managed_settings(rules), None)
        .unwrap()
        .expect("allowlists must produce an access object");
    let root = repo.root.canonicalize().unwrap();
    let plan = super::narrow_workspace(&root, &access).unwrap();
    let ops = describe_ops(&plan, &root);
    let names: Vec<_> = ops.iter().map(|(name, _)| name.clone()).collect();
    assert!(
        ops.iter()
            .any(|(name, write)| name == "bind:top.txt" && *write),
        "{names:?}"
    );
    assert_eq!(
        plan.writable()
            .iter()
            .map(|p| p.strip_prefix(&root).unwrap().to_path_buf())
            .collect::<Vec<_>>(),
        vec![std::path::PathBuf::from("top.txt")]
    );
    // Untouched clean entries stay visible through the read-only root.
    assert!(!names.contains(&"bind:notes".to_owned()), "{names:?}");
}

/// t_0646e16b: the resolved nested carve-outs reach the public
/// confinement plan that `spawn` and the cache-reuse checks share.
#[test]
fn the_public_confinement_plan_carries_nested_write_carveouts() {
    let repo = nested_fixture("sandbox-admission-nested");
    repo.write("src/kept.rs", "kept\n");
    repo.write("src/hidden.rs", "hidden\n");
    let rules = WorkspaceRules {
        read: vec!["src/**".to_owned()],
        write: vec!["src/kept.rs".to_owned()],
        ..Default::default()
    };
    let mut sandbox = sandbox_with(WorkspaceMode::Managed, Mode::Required);
    sandbox.settings.sandbox.workspace_rules = rules;
    let root = repo.root.canonicalize().unwrap();
    let plan = match sandbox.admission(&root, "/bin/true", &[], &[]) {
        Ok(super::SpawnPlan::Confined(plan)) => plan,
        other => panic!("the confined fixture must confine the run: {other:?}"),
    };
    let kept = root.join("src/kept.rs");
    let hidden = root.join("src/hidden.rs");
    assert!(
        plan.writable.contains(&(kept.clone(), kept.clone())),
        "{:?}",
        plan.writable
    );
    // The readable-but-write-denied file stays on the read-only side.
    assert!(
        plan.readable.contains(&(hidden.clone(), hidden.clone())),
        "{:?}",
        plan.readable
    );
    assert!(!plan.writable.contains(&(hidden.clone(), hidden)));
}

/// t_e0e61d43: a planning or diagnostic invocation never writes. The
/// writable carve-outs of a Managed policy downgrade to read-only for
/// those invocations, exactly as the host grants do; ordinary runs keep
/// their intended writable behavior.
#[test]
fn planning_and_read_only_invocations_downgrade_write_carveouts() {
    let repo = nested_fixture("sandbox-readonly-narrow");
    repo.write("src/kept.rs", "kept\n");
    repo.write("src/hidden.rs", "hidden\n");
    let rules = WorkspaceRules {
        read: vec!["src/**".to_owned()],
        write: vec!["src/kept.rs".to_owned()],
        ..Default::default()
    };
    let root = repo.root.canonicalize().unwrap();
    let kept = root.join("src/kept.rs");
    let check_mount = |_path: &std::path::Path| -> Result<(), String> { Ok(()) };

    // Outside planning the write carve-out stays writable.
    let mut sandbox = sandbox_with(WorkspaceMode::Managed, Mode::Required);
    sandbox.settings.sandbox.workspace_rules = rules.clone();
    let policy = sandbox.worker_policy(&root, &check_mount).unwrap();
    let writable: Vec<_> = policy
        .narrowing
        .as_ref()
        .unwrap()
        .writable()
        .into_iter()
        .map(|path| path.to_path_buf())
        .collect();
    assert_eq!(writable, vec![kept.clone()]);

    // A planning invocation downgrades the carve-out to read-only.
    sandbox.settings.plan_mode = true;
    let policy = sandbox.worker_policy(&root, &check_mount).unwrap();
    let narrowing = policy.narrowing.as_ref().unwrap();
    assert!(narrowing.writable().is_empty());
    let ops = describe_ops(narrowing, &root);
    assert!(
        ops.iter()
            .any(|(name, write)| name == "bind:src/kept.rs" && !*write),
        "{ops:?}"
    );

    // A read-only diagnostic invocation downgrades the same way.
    let mut diagnostics = sandbox_with(WorkspaceMode::Managed, Mode::Required);
    diagnostics.settings.sandbox.workspace_rules = rules;
    diagnostics.read_only = true;
    let policy = diagnostics.worker_policy(&root, &check_mount).unwrap();
    assert!(policy.narrowing.as_ref().unwrap().writable().is_empty());
}

/// t_e0e61d43: the public confinement plan of a read-only invocation
/// keeps the writable carve-outs on the read-only side.
#[test]
fn a_read_only_invocation_keeps_write_carveouts_read_only_in_the_public_plan() {
    let repo = nested_fixture("sandbox-admission-readonly");
    repo.write("src/kept.rs", "kept\n");
    repo.write("src/hidden.rs", "hidden\n");
    let rules = WorkspaceRules {
        read: vec!["src/**".to_owned()],
        write: vec!["src/kept.rs".to_owned()],
        ..Default::default()
    };
    let mut sandbox = sandbox_with(WorkspaceMode::Managed, Mode::Required);
    sandbox.settings.sandbox.workspace_rules = rules;
    sandbox.read_only = true;
    let root = repo.root.canonicalize().unwrap();
    let plan = match sandbox.admission(&root, "/bin/true", &[], &[]) {
        Ok(super::SpawnPlan::Confined(plan)) => plan,
        other => panic!("the confined fixture must confine the run: {other:?}"),
    };
    let kept = root.join("src/kept.rs");
    assert!(
        !plan.writable.contains(&(kept.clone(), kept.clone())),
        "{:?}",
        plan.writable
    );
    assert!(
        plan.readable.contains(&(kept.clone(), kept)),
        "{:?}",
        plan.readable
    );
}

// ---- t_614: single-pass workspace walk equivalence and timing ----

/// Deterministic generator for reproducible random trees.
struct WalkRng(u64);

impl WalkRng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn projection(ops: &[super::NarrowOp], root: &std::path::Path) -> Vec<(String, bool)> {
    let relative = |path: &std::path::Path| {
        path.strip_prefix(root)
            .unwrap_or(path)
            .display()
            .to_string()
    };
    ops.iter()
        .map(|op| match op {
            super::NarrowOp::Mask(path) => (format!("mask:{}", relative(path)), false),
            super::NarrowOp::Bind { path, write } => (format!("bind:{}", relative(path)), *write),
        })
        .collect()
}

/// The pre-fusion walk, kept verbatim as the equivalence baseline and
/// the RED timing reference: every directory level ran two separate
/// recursive walks (`readable_subtree` plus `clean_subtree`), and each
/// dirty level was walked again while its ops were emitted.
mod naive_walk {
    use crate::sandbox::{NarrowOp, WorkspaceAccess};
    use std::path::{Path, PathBuf};

    pub fn narrow(root: &Path, access: &WorkspaceAccess) -> Result<Vec<NarrowOp>, String> {
        let mut ops = Vec::new();
        enforce_directory(root, access, "", &mut ops)?;
        Ok(ops)
    }

    fn enforce_directory(
        dir: &Path,
        access: &WorkspaceAccess,
        prefix: &str,
        ops: &mut Vec<NarrowOp>,
    ) -> Result<(), String> {
        let (allowed, denied) = classify_entries(dir, access, prefix)?;
        if denied {
            ops.push(NarrowOp::Mask(dir.to_path_buf()));
            return rebind_allowed(access, prefix, &allowed, ops);
        }
        let needed: Vec<_> = allowed
            .iter()
            .filter(|(_, write, dirty)| *write || *dirty)
            .cloned()
            .collect();
        if needed.is_empty() {
            return Ok(());
        }
        rebind_allowed(access, prefix, &needed, ops)
    }

    fn rebind_allowed(
        access: &WorkspaceAccess,
        prefix: &str,
        allowed: &[(PathBuf, bool, bool)],
        ops: &mut Vec<NarrowOp>,
    ) -> Result<(), String> {
        for (path, write, dirty) in allowed {
            ops.push(NarrowOp::Bind {
                path: path.clone(),
                write: *write,
            });
            if *dirty {
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("");
                let child_prefix = format!("{prefix}{name}/");
                ops.push(NarrowOp::Mask(path.clone()));
                let (allowed, _denied) = classify_entries(path, access, &child_prefix)?;
                rebind_allowed(access, &child_prefix, &allowed, ops)?;
            }
        }
        Ok(())
    }

    fn classify_entries(
        dir: &Path,
        access: &WorkspaceAccess,
        prefix: &str,
    ) -> Result<(Vec<(PathBuf, bool, bool)>, bool), String> {
        let entries = std::fs::read_dir(dir)
            .map_err(|err| format!("read workspace for the managed policy: {err}"))?;
        let mut allowed = Vec::new();
        let mut denied = false;
        for entry in entries {
            let entry = entry.map_err(|err| err.to_string())?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            if name == ".git" {
                allowed.push((path, false, false));
                continue;
            }
            let relative = format!("{prefix}{name}");
            let kind = entry
                .file_type()
                .map_err(|err| format!("inspect {}: {err}", path.display()))?;
            if kind.is_dir() {
                if !readable_subtree(&path, &format!("{relative}/"), access) {
                    denied = true;
                    continue;
                }
                let dirty = !clean_subtree(&path, &format!("{relative}/"), access);
                allowed.push((path, false, dirty));
                continue;
            }
            if access.can_read(&relative) {
                // A link is never bound.
                if !kind.is_symlink() {
                    allowed.push((path, access.can_write(&relative), false));
                }
            } else {
                denied = true;
            }
        }
        Ok((allowed, denied))
    }

    fn readable_subtree(dir: &Path, prefix: &str, access: &WorkspaceAccess) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".git" {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if readable_subtree(&entry.path(), &format!("{prefix}{name}/"), access) {
                    return true;
                }
                continue;
            }
            if access.can_read(&format!("{prefix}{name}")) {
                return true;
            }
        }
        false
    }

    fn clean_subtree(dir: &Path, prefix: &str, access: &WorkspaceAccess) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return true;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".git" {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if !clean_subtree(&entry.path(), &format!("{prefix}{name}/"), access) {
                    return false;
                }
                continue;
            }
            let relative = format!("{prefix}{name}");
            if !access.can_read(&relative) || (!kind.is_symlink() && access.can_write(&relative)) {
                return false;
            }
        }
        true
    }
}

fn access_for(rules: WorkspaceRules) -> super::WorkspaceAccess {
    super::workspace_access(&managed_settings(rules), None)
        .unwrap()
        .expect("a nonempty allowlist must produce an access object")
}

const RANDOM_DIR_NAMES: [&str; 4] = ["a", "b", "c", "x"];
const RANDOM_FILE_NAMES: [&str; 4] = ["r0.rs", "r1.rs", "w.rs", "s.rs"];

fn make_symlink(target: &str, link: &std::path::Path) {
    #[cfg(unix)]
    let _ = std::os::unix::fs::symlink(target, link);
    #[cfg(not(unix))]
    let _ = (target, link);
}

fn grow_random_tree(dir: &std::path::Path, rng: &mut WalkRng, depth: u32) {
    let files = 1 + rng.below(4) as usize;
    for _ in 0..files {
        let name = RANDOM_FILE_NAMES[rng.below(RANDOM_FILE_NAMES.len() as u64) as usize];
        std::fs::write(dir.join(name), "x\n").unwrap();
    }
    if depth > 0 {
        let branches = rng.below(3) as usize;
        for _ in 0..branches {
            let name = RANDOM_DIR_NAMES[rng.below(RANDOM_DIR_NAMES.len() as u64) as usize];
            let child = dir.join(name);
            std::fs::create_dir_all(&child).unwrap();
            grow_random_tree(&child, rng, depth - 1);
        }
    }
    match rng.below(10) {
        0 => {
            // Git metadata stays controller-owned at every level.
            std::fs::create_dir_all(dir.join(".git/objects")).unwrap();
            std::fs::write(dir.join(".git/index"), "x").unwrap();
        }
        1 => std::fs::create_dir_all(dir.join("empty")).unwrap(),
        2 => {
            make_symlink("r0.rs", &dir.join("link"));
        }
        3 => {
            // A symlink to a directory is classified by its path.
            make_symlink("a", &dir.join("dirlink"));
        }
        _ => {}
    }
}

/// Grow a tree of readable (`r*.rs`), writable (`w.rs`) and denied
/// (`s.rs`) files so every directory ends up dirty and the recursion
/// paths are exercised.
fn grow_dirty_tree(dir: &std::path::Path, depth: u32) -> std::io::Result<()> {
    for index in 0..8 {
        std::fs::write(dir.join(format!("r{index}.rs")), "x\n")?;
    }
    std::fs::write(dir.join("w.rs"), "x\n")?;
    std::fs::write(dir.join("s.rs"), "x\n")?;
    if depth > 0 {
        for branch in 0..3 {
            let child = dir.join(format!("d{branch}"));
            std::fs::create_dir_all(&child)?;
            grow_dirty_tree(&child, depth - 1)?;
        }
    }
    Ok(())
}

fn median_walk(
    root: &std::path::Path,
    access: &super::WorkspaceAccess,
    reps: usize,
) -> std::time::Duration {
    let mut times: Vec<std::time::Duration> = (0..reps)
        .map(|_| {
            let start = std::time::Instant::now();
            super::narrow_workspace(root, access).unwrap();
            start.elapsed()
        })
        .collect();
    times.sort();
    times[reps / 2]
}

#[test]
fn m614_single_pass_walk_matches_the_two_pass_reference() {
    let read_sets: &[&[&str]] = &[
        &["r*.rs", "w.rs"],
        &["r0.rs"],
        &["a/**", "x/**"],
        &["**/r*.rs", "**/w.rs"],
        &["**"],
    ];
    let write_sets: &[&[&str]] = &[&["w.rs"], &["r0.rs", "w.rs"], &["**"], &["s.rs"]];
    let mut rng = WalkRng(0x614);
    for case in 0..200 {
        let root =
            crate::types::scratch_root().join(format!("m614-equiv-{case}-{:#x}", rng.next()));
        std::fs::create_dir_all(&root).unwrap();
        grow_random_tree(&root, &mut rng, 3);
        let rules = WorkspaceRules {
            read: read_sets[rng.below(read_sets.len() as u64) as usize]
                .iter()
                .map(|pattern| (*pattern).to_owned())
                .collect(),
            write: write_sets[rng.below(write_sets.len() as u64) as usize]
                .iter()
                .map(|pattern| (*pattern).to_owned())
                .collect(),
            ..Default::default()
        };
        let access = access_for(rules);
        let root = root.canonicalize().unwrap();
        let expected = naive_walk::narrow(&root, &access).unwrap();
        let plan = super::narrow_workspace(&root, &access).unwrap();
        assert_eq!(
            projection(&plan.ops, &root),
            projection(&expected, &root),
            "case {case} diverged from the two-pass reference"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[test]
fn m614_workspace_walk_timing_small_and_large() {
    let rules = WorkspaceRules {
        read: vec!["r*.rs".to_owned(), "w.rs".to_owned()],
        write: vec!["w.rs".to_owned()],
        ..Default::default()
    };
    let access = access_for(rules);
    let base = crate::types::scratch_root().join(format!("m614-timing-{:#x}", WalkRng(7).next()));
    let small = base.join("small");
    let large = base.join("large");
    std::fs::create_dir_all(&small).unwrap();
    std::fs::create_dir_all(&large).unwrap();
    grow_dirty_tree(&small, 1).unwrap();
    grow_dirty_tree(&large, 5).unwrap();
    let canonical = |path: &std::path::Path| path.canonicalize().unwrap();
    let (small, large) = (canonical(&small), canonical(&large));
    // Equivalence first: the plans must agree at both sizes.
    let expected_small = naive_walk::narrow(&small, &access).unwrap();
    let plan_small = super::narrow_workspace(&small, &access).unwrap();
    assert_eq!(
        projection(&plan_small.ops, &small),
        projection(&expected_small, &small)
    );
    let expected_large = naive_walk::narrow(&large, &access).unwrap();
    let plan_large = super::narrow_workspace(&large, &access).unwrap();
    assert_eq!(
        projection(&plan_large.ops, &large),
        projection(&expected_large, &large)
    );
    let reps = 3;
    let small_new = median_walk(&small, &access, reps);
    let large_new = median_walk(&large, &access, reps);
    let mut large_old_times: Vec<std::time::Duration> = (0..reps)
        .map(|_| {
            let start = std::time::Instant::now();
            naive_walk::narrow(&large, &access).unwrap();
            start.elapsed()
        })
        .collect();
    large_old_times.sort();
    let large_old = large_old_times[reps / 2];
    println!(
        "m614 walk median of {reps}: small single-pass {:?} ({} ops), large single-pass {:?} ({} ops), large two-pass reference {:?}",
        small_new,
        plan_small.ops.len(),
        large_new,
        plan_large.ops.len(),
        large_old
    );
    std::fs::remove_dir_all(&base).unwrap();
}
