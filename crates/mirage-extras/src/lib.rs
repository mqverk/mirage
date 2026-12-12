//! Power-user subsystems for Mirage: RAM governor/hibernation, encrypted
//! vault, userscripts, forced dark mode, reader mode, vim key engine,
//! per-workspace scratchpads and the BYOK AI sidebar backend.
//!
//! Everything here is pure Rust with no browser-engine dependency; the crate
//! implements [`mirage_core::Vault`] and consumes the shared contracts from
//! `mirage-core`.

pub mod ai_sidebar;
pub mod dark_mode;
pub mod error;
pub mod memory_governor;
pub mod reader;
pub mod scratchpad;
pub mod userscript;
pub mod vault;
pub mod vim_mode;

pub use self::error::{ExtrasError, ExtrasResult};
pub use self::memory_governor::{
    EvictionPlan, MemoryGovernor, SuspendRecord, TabLifecycle, TabRecord,
};
pub use self::vault::ExtrasVault;
