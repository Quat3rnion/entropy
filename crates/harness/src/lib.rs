//! Entropy harness core library.
//!
//! The harness owns its agent loop and scheduler. The workspace service is the
//! trust boundary for every attributed edit: workers claim whole files, record
//! deltas, and are reconstructed in clean checkouts.

pub mod agent;
pub mod agents;
pub mod assembler;
pub mod attribution;
pub mod auth;
pub mod board;
pub mod boards;
pub mod budget;
pub mod chat_attachments;
pub mod chat_model;
pub mod command;
pub mod compaction;
pub mod controller;
pub mod delegation;
pub mod discord;
pub mod dispatch;
pub mod dream;
pub mod effect;
pub mod execution;
pub mod extension_catalog;
pub mod fixture;
pub mod forge;
pub mod forge_store;
pub mod fs;
pub mod git_projects;
pub mod git_timeline;
pub mod gitlab;
pub mod journal;
pub mod knowledge;
pub mod leases;
pub mod lifecycle;
pub mod mcp_runtime;
pub mod memory;
pub mod memory_graph;
pub mod messaging;
pub mod model_routing;
pub mod notifications;
pub mod orchestrator;
pub mod otlp;
pub mod overrides;
pub mod plugin_api;
pub mod plugins;
pub mod policy;
pub mod provider_config;
pub mod provider_presets;
pub mod publish;
pub mod registry_index;
pub mod scheduler;
pub mod secret_store;
pub mod sections;
pub mod server;
pub mod sessions;
pub mod skills;
pub mod slash_commands;
pub mod store;
pub mod tool_permissions;
pub mod tools;
pub mod traces;
pub mod types;
pub mod usage;
pub mod verifier;
pub mod workspace;
