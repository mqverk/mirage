//! Workspace persistence contracts (session save/restore).

use crate::{ContainerId, TabId, WorkspaceId};
use serde::{Deserialize, Serialize};
use url::Url;

/// A serialisable tab descriptor used for session restore and workspace export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabSnapshot {
    pub tab: TabId,
    pub container: ContainerId,
    pub url: Option<Url>,
    pub title: String,
    pub scroll_y: u32,
    pub pinned: bool,
    pub muted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSnapshot {
    pub workspace: WorkspaceId,
    pub name: String,
    pub tabs: Vec<TabSnapshot>,
    pub active_tab: Option<TabId>,
    pub saved_at_unix: u64,
}

/// Storage for workspaces and sessions. Implemented by `mirage-profiles` on top
/// of SQLite; the Android layer uses the same implementation.
pub trait SessionStore: Send + Sync {
    fn save_workspace(&self, snapshot: &WorkspaceSnapshot) -> Result<(), crate::ProfileError>;
    fn load_workspace(
        &self,
        id: WorkspaceId,
    ) -> Result<Option<WorkspaceSnapshot>, crate::ProfileError>;
    fn list_workspaces(&self) -> Result<Vec<WorkspaceSnapshot>, crate::ProfileError>;
    fn delete_workspace(&self, id: WorkspaceId) -> Result<(), crate::ProfileError>;
}
