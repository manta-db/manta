//! Core domain types, errors, connection configuration, and driver contracts for Manta.

pub mod approval;
pub mod classifier;
pub mod connection;
pub mod driver;
pub mod error;

pub use error::{MantaError, Result};
