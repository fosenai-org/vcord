//! Internal session components for the Rust migration.
//!
//! Session I/O and native auto/merge save candidates use the existing layout.
//! Pure composition has no persistence; the coordinator joins admission,
//! selected bytes, lifecycle policy and the existing CAS publisher. Explicit
//! evidenced merge can close obligations; automatic facts never do. Nothing
//! here owns Core state or dispatches installed hooks.
//! The existing CLI remains authoritative until the complete hot path is wired
//! and tested. The example executable is a differential-test adapter only.
pub mod approval;
pub mod autosave;
pub mod boundary_map;
pub mod checkpoint_fields;
pub mod checkpoint_format;
pub mod checkpoint_items;
pub mod checkpoint_ledger;
#[cfg(unix)]
pub mod checkpoint_prepare;
#[cfg(unix)]
pub mod checkpoint_save;
#[cfg(unix)]
pub mod checkpoint_store;
pub mod checkpoint_workflow;
pub mod dataset_basis;
pub mod derive;
pub mod event;
#[cfg(unix)]
pub mod execution_interval;
#[cfg(unix)]
pub mod experience;
#[cfg(unix)]
pub mod git_basis;
#[cfg(unix)]
pub mod hook_runtime;
#[cfg(unix)]
pub mod hook_state;
#[cfg(unix)]
pub mod host_status;
#[cfg(unix)]
pub mod input;
pub mod ledger_projection;
#[cfg(unix)]
pub mod mcp;
mod mcp_compact;
pub mod memory_merge;
#[cfg(unix)]
pub mod memory_save;
pub mod projection;
pub mod prompt_source;
#[cfg(unix)]
mod public_verification;
pub mod resource_basis;
#[cfg(unix)]
pub mod rules;
#[cfg(unix)]
pub mod session;
#[cfg(unix)]
pub mod session_sqlite;
#[cfg(unix)]
pub mod start_projection;
pub mod structure_audit;
#[cfg(unix)]
pub mod task_report;
pub mod task_structure;
pub mod timing;
#[cfg(unix)]
pub mod verification;
#[cfg(unix)]
pub mod verification_events;
#[cfg(unix)]
mod verification_process;
#[cfg(unix)]
pub mod verify_record;

pub mod work_selection;

#[cfg(unix)]
pub mod task_fork_join;

#[cfg(unix)]
pub mod checkpoint_transfer;

#[cfg(unix)]
pub mod state_transport;

/// Read-only context for the business guard; never an action authority.
pub mod work_context;

#[cfg(unix)]
pub mod verification_continuation;
