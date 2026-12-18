//! Kamimusuhi resident node daemon.
//!
//! Runs on both the 24h continuity node (Raspberry Pi) and the daytime
//! cognition node (llm_master). It keeps the node observable, routes chat
//! requests across local / llm_master / HAI tiers, spools durable writes
//! locally and delivers them to the NAS, and on the continuity node
//! supervises K-CORE and snapshots the canonical store.
//!
//! It never initializes an individual and never writes canonical state.

pub mod agenthub;
pub mod agora;
pub mod approvals;
pub mod background;
pub mod browser;
pub mod capabilities;
pub mod client;
pub mod cognition;
pub mod commitments;
pub mod config;
pub mod curl_tool;
pub mod delegation;
pub mod dialogue;
pub mod dialogue_host;
pub mod feed;
pub mod git_tool;
pub mod host_exec;
pub mod identity;
pub mod intercom;
pub mod jobs;
pub mod judge;
pub mod kcore;
pub mod library;
pub mod mcp;
pub mod memory;
pub mod memory_stall;
pub mod muse_backup;
pub mod probes;
mod provider_capacity;
pub mod remote;
pub mod research_tool;
pub mod router;
pub mod self_improvement;
pub mod self_inspect;
pub mod self_notes;
pub mod selfmon;
pub mod server;
pub mod service_control;
pub mod social;
pub mod spool;
pub mod state;
pub mod status;
pub mod task_ledger;
pub mod task_orchestrator;
pub mod task_review;
pub mod task_worktree;
pub mod tasks;
pub mod tools;
mod turn_routes;
pub mod usage;
pub mod util;
