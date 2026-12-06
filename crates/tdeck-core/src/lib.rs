//! Core of TermuxDeck.
//!
//! Owns everything that is not UI: the on-disk layout, game / driver /
//! container models, session detection, driver isolation and process spawning.

#![forbid(unsafe_code)]

pub mod config;
pub mod containers;
pub mod drivers;
pub mod dxvk;
pub mod error;
pub mod models;
pub mod paths;
pub mod session;
pub mod util;

pub use error::{Error, Result};
pub use models::{
    ContainerInfo, DriverKind, DriverProfile, DxvkProfile, GameConfig, RunnerInfo, RunnerKind,
    WineArch,
};
pub use paths::DeckPaths;
pub use session::{SessionInfo, SessionMode};

/// Library version taken from Cargo metadata.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
