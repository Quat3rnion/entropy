//! Entropy harness core library.
//!
//! The harness owns its agent loop and scheduler. The workspace service is the
//! trust boundary for every attributed edit: workers claim whole files, record
//! deltas, and are reconstructed in clean checkouts.

pub mod acp_client;
pub mod agent;
mod agent_change_tool;
mod agent_definition_change;
pub mod agents;
mod approval_transcript;
pub mod assembler;
pub mod attribution;
pub mod auth;
pub(crate) mod auto_review;
pub(crate) mod auto_triage;
mod best_of;
pub mod board;
mod board_tools;
pub mod boards;
pub mod browser;
mod browser_proxy;
pub mod budget;
#[cfg(test)]
mod card_flow_tests;
pub mod card_run;
mod card_run_lifecycle;
mod chat_agent_create;
pub mod chat_attachments;
pub mod chat_model;
pub mod chat_tools;
pub mod checkpoints;
#[cfg(windows)]
#[doc(hidden)]
pub mod checkpoints_seam {
    pub use crate::checkpoints::{seam_capture_tool, seam_restore, seam_undo_then_redo};
}
mod codex_refresh;
mod codex_version;
pub mod command;
pub mod compaction;
pub mod concurrency;
#[cfg(test)]
mod contract_output;
pub mod controller;
mod custom_commands;
pub mod delegation;
mod denied_writes;
pub mod discord;
pub mod dispatch;
pub mod docs_cache;
#[cfg(windows)]
mod dpapi;
mod folder_mode;
/// Narrow seam for the Windows-only integration test
/// `tests/windows_dpapi.rs`; not part of the public API.
#[cfg(windows)]
#[doc(hidden)]
pub mod dpapi_seam {
    pub use crate::dpapi::KEY_FILE_TAG;
}
/// Narrow seam for the Windows-only integration test
/// `tests/windows_dpapi.rs`; not part of the public API.
#[cfg(windows)]
#[doc(hidden)]
pub mod hosts_seam {
    pub use crate::hosts::ssh_seam::{
        capture_for_test, check_thread_owner, key_file, with_plain_key, Output,
    };
}
pub mod dream;
#[doc(hidden)]
pub mod editor_chat;
pub mod effect;
#[doc(hidden)]
pub mod environments;
#[doc(hidden)]
pub mod event_memory;
pub mod execution;
pub mod experiments;
pub mod extension_catalog;
mod extension_change_tool;
pub mod extension_lifecycle;
pub mod extension_source;
pub mod fixture;
pub mod forge;
pub mod forge_cli;
mod forge_credentials;
pub mod forge_feed;
mod forge_instances;
pub mod forge_store;
pub mod forge_transport;
mod forge_upstreams;
pub mod forge_wait;
mod formatters;
pub mod fs;
pub mod git_projects;
pub mod git_timeline;
pub mod gitlab;
pub(crate) mod glob_pattern;
mod goals;
mod grep;
mod harness_notice;
mod history;
mod hosts;
pub mod instructions;
pub mod interactions;
pub mod journal;
pub mod knowledge;
pub mod leases;
pub mod legacy_secrets;
pub mod lifecycle;
pub mod lsp;
pub mod mcp_runtime;
pub mod mcp_secrets;
pub mod mdns;
pub mod memory;
pub mod memory_graph;
pub mod messaging;
pub mod model_routing;
pub mod notifications;
pub mod openui;
pub mod orchestrator;
pub mod otlp;
pub mod overrides;
pub(crate) mod owner_only;
/// Narrow seam for the Windows-only integration test
/// `tests/windows_owner_only.rs`; not part of the public API.
#[cfg(windows)]
#[doc(hidden)]
pub mod owner_only_seam {
    pub use crate::owner_only::{
        create_dir, create_private, current_user_sid, is_owner_only, open_private,
    };
}
pub(crate) mod plans;
pub(crate) mod plans_swarm;
pub mod platform;
#[cfg(windows)]
pub(crate) mod windows_exec;
#[cfg(windows)]
pub(crate) mod windows_paths;
#[cfg(windows)]
#[doc(hidden)]
pub mod windows_paths_seam {
    pub use crate::windows_paths::{write_leaf, Content, Dir};
}
#[cfg(windows)]
pub(crate) mod windows_isolation;
/// Narrow seam for the Windows-only integration test
/// `tests/windows_exec.rs`; not part of the public API.
#[cfg(windows)]
#[doc(hidden)]
pub mod windows_exec_seam {
    pub use crate::windows_exec::{
        powershell_program, run_confined, run_unconfined, spawn_script, Job,
    };
}
#[cfg(any(windows, all(test, target_os = "linux")))]
mod windows_terminal;
/// Narrow seam for the Windows-only integration test
/// `tests/windows_terminal.rs`; not part of the public API.
#[cfg(windows)]
#[doc(hidden)]
pub mod windows_terminal_seam {
    pub use crate::windows_terminal::{
        parse_session_state, session_script, stopped_cancellation, ParsedState, Session,
    };
}
/// Per-project WSL2 worker execution (Windows milestone W4). The argv
/// builders are platform-neutral; probing and spawning are Windows-only.
pub(crate) mod wsl;
/// Narrow seam for the Windows-only integration test
/// `tests/windows_wsl.rs`; not part of the public API.
#[cfg(windows)]
#[doc(hidden)]
pub mod wsl_seam {
    pub use crate::wsl::{
        probe, run_test_command, run_test_command_with, to_wsl_path, TestCancellation, Unavailable,
    };
}
pub mod plugin_api;
mod plugin_package;
mod plugin_runtime;
pub mod plugins;
pub mod policy;
pub mod pricing;
pub mod profiles;
pub mod provider_capabilities;
pub mod provider_config;
pub mod provider_oauth;
pub mod provider_presets;
pub mod provider_queue;
pub mod publish;
pub mod publish_worker;
mod recipes;
pub mod registry_index;
mod releases;
pub mod remote_helper;
#[doc(hidden)]
pub mod repo_map;
mod resource_guard;
#[doc(hidden)]
pub mod root_access;
pub mod run_budget;
mod run_context;
mod run_services;
mod run_wiring;
pub mod sandbox;
mod sandbox_install;
#[cfg(test)]
mod scale611_tests;
pub mod scheduler;
pub mod secret_store;
pub mod sections;
pub mod server;
pub mod session_naming;
pub mod sessions;
pub mod skills;
mod skills_hub;
pub mod slash_commands;
#[doc(hidden)]
pub mod spending;
pub(crate) mod sqlite;
pub mod ssh_projects;
pub mod state_tools;
mod stats;
#[doc(hidden)]
pub mod storage;
pub mod store;
mod store_facade;
#[doc(hidden)]
pub mod subagents;
#[cfg(any(target_os = "linux", windows))]
mod terminal;
mod tool_args;
mod tool_call_policy;
pub mod tool_permissions;
pub mod tool_text;
pub mod tools;
pub mod traces;
#[doc(hidden)]
pub mod turn_meter;
pub mod types;
pub mod usage;
mod user_model;
pub mod verifier;
pub mod wake;
mod web_fetch;
pub mod web_search;
mod working_context;
pub mod workspace;
pub mod workspace_roots;
#[cfg(target_os = "linux")]
mod workstation;
