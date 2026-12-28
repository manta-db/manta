//! Core domain types, errors, connection configuration, and driver contracts for Manta.

pub mod agent;
pub mod agent_account;
pub mod agent_detect;
pub mod agent_resume;
pub mod agent_usage;
pub mod approval;
pub mod classifier;
pub mod codex_notify;
pub mod connection;
pub mod driver;
pub mod engine_spec;
pub mod error;
pub mod ipc;
pub mod keyvalue;
pub mod policy;
pub mod skill;

pub use error::{MantaError, Result};
