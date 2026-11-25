//! Core domain types, errors, connection configuration, and driver contracts for Manta.

pub mod approval;
pub mod classifier;
pub mod connection;
pub mod driver;
pub mod error;
pub mod ipc;
pub mod policy;

pub use error::{MantaError, Result};
