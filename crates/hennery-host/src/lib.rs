//! The hennery host: runs ACP adapters for one machine and relays their
//! sessions to the collector (ACP core spec §2).

pub mod acp_activity;
mod acp_driver;
pub mod adapter;
pub mod agent_home;
pub mod connection;
pub mod delegation;
pub mod enrollment;
pub mod files;
pub mod forget;
pub mod forget_codex;
pub mod git;
pub mod hook_sets;
pub mod identity;
mod limit_stop;
pub mod logging;
pub mod outbox;
pub mod pairing;
pub mod paths;
pub mod profile;
pub mod projects;
pub mod quota;
pub mod quota_read;
pub mod roster;
pub mod runtime;
pub mod session;
pub mod skills;
pub mod skills_sync;
pub mod transport;
pub mod uplink;
pub mod usage;
pub mod walk;
mod work_github;
#[doc(hidden)]
pub mod work_isolation;
pub mod workspace;

pub use adapter::AgentCommand;
pub use connection::{HostConfig, run, run_until};
