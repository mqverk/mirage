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

pub use self::ai_sidebar::{
    default_base_url, extract_completion, summary_prompt, AiRequest, AiSidebar, Completion,
    PageContext, MAX_PAGE_CHARS,
};
pub use self::dark_mode::DarkModeConfig;
pub use self::error::{ExtrasError, ExtrasResult};
pub use self::memory_governor::{
    page_size_bytes, read_process_rss_bytes, EvictionPlan, MemoryGovernor, SuspendRecord,
    TabLifecycle, TabRecord,
};
pub use self::reader::{
    archive_single_file, extract_article, html_to_markdown, markdown_to_html, Article,
};
pub use self::scratchpad::{ScratchpadDoc, ScratchpadStore};
pub use self::userscript::{parse_script, MatchPattern, ParsedScript, ScriptManager};
pub use self::vault::ExtrasVault;
pub use self::vim_mode::{generate_hint_labels, Action, Key, Mode, VimEngine};
