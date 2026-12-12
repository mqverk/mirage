//! Power-user contracts: hibernation, vault, userscripts, AI sidebar, reader.

use crate::WorkspaceId;
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HibernationPolicy {
    pub ram_budget_bytes: u64,
    pub idle_after: Duration,
    pub keep_pinned: bool,
    pub keep_audible: bool,
}

impl Default for HibernationPolicy {
    fn default() -> Self {
        Self {
            ram_budget_bytes: 1536 * 1024 * 1024,
            idle_after: Duration::from_secs(300),
            keep_pinned: true,
            keep_audible: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VaultItemKind {
    Bookmark,
    Session,
    VpnConfig,
    Credential,
    Note,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultItem {
    pub id: String,
    pub kind: VaultItemKind,
    pub title: String,
    /// Plaintext payload; encrypted at rest with Argon2id + ChaCha20-Poly1305.
    pub payload: String,
    pub updated_at_unix: u64,
}

pub trait Vault: Send + Sync {
    fn unlock(&self, password: &str) -> Result<(), crate::VaultError>;
    fn lock(&self);
    fn is_unlocked(&self) -> bool;
    fn put(&self, item: VaultItem) -> Result<(), crate::VaultError>;
    fn get(&self, id: &str) -> Result<Option<VaultItem>, crate::VaultError>;
    fn list(&self, kind: Option<VaultItemKind>) -> Result<Vec<VaultItem>, crate::VaultError>;
    fn delete(&self, id: &str) -> Result<(), crate::VaultError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AiProvider {
    OpenRouter,
    Groq,
    Gemini,
    LocalOpenAi,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiConfig {
    pub provider: AiProvider,
    pub base_url: String,
    pub model: String,
    /// Name of the vault item holding the key. Never the key itself.
    pub api_key_ref: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Userscript {
    pub id: String,
    pub name: String,
    pub matches: Vec<String>,
    pub source: String,
    pub enabled: bool,
    pub run_at: UserscriptRunAt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UserscriptRunAt {
    DocumentStart,
    DocumentEnd,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scratchpad {
    pub workspace: WorkspaceId,
    pub markdown: String,
    pub updated_at_unix: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReaderExport {
    Markdown,
    Pdf,
    SingleFileHtml,
}
