//! The `BrowserEngine` contract.
//!
//! Exactly one implementation ships: `mirage-engine`'s Servo embedder. The
//! trait exists so the UI, the Android JNI layer and the test harness can be
//! written and tested against a stable surface, and so a headless test engine
//! can drive integration tests without a GPU.

use crate::{ContainerId, MediaCandidate, RequestMeta, TabId, WorkspaceId};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 800,
            scale: 1.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabRequest {
    pub container: ContainerId,
    pub workspace: WorkspaceId,
    pub url: Option<Url>,
    /// Burn tab: RAM-only, shredded on close.
    pub ephemeral: bool,
    pub viewport: Viewport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SecurityState {
    Secure,
    Insecure,
    Local,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConsoleLevel {
    Log,
    Info,
    Warn,
    Error,
    Debug,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabState {
    pub id: TabId,
    pub container: ContainerId,
    pub url: Option<Url>,
    pub title: String,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub security: SecurityState,
    pub blocked_requests: u32,
    pub hibernated: bool,
}

impl TabState {
    #[must_use]
    pub fn empty(id: TabId, container: ContainerId) -> Self {
        Self {
            id,
            container,
            url: None,
            title: String::new(),
            loading: false,
            can_go_back: false,
            can_go_forward: false,
            security: SecurityState::Unknown,
            blocked_requests: 0,
            hibernated: false,
        }
    }
}

/// Everything the engine tells the shell. The UI is a pure function of this
/// stream plus its own local interaction state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum EngineEvent {
    LoadStarted {
        tab: TabId,
        url: Url,
    },
    LoadCommitted {
        tab: TabId,
        url: Url,
    },
    LoadFinished {
        tab: TabId,
        url: Url,
        success: bool,
    },
    TitleChanged {
        tab: TabId,
        title: String,
    },
    HistoryChanged {
        tab: TabId,
        can_go_back: bool,
        can_go_forward: bool,
    },
    ConsoleMessage {
        tab: TabId,
        level: ConsoleLevel,
        message: String,
    },
    RequestSeen {
        tab: TabId,
        request: RequestMeta,
    },
    RequestBlocked {
        tab: TabId,
        request: RequestMeta,
        reason: crate::BlockReason,
    },
    MediaDetected {
        tab: TabId,
        candidate: MediaCandidate,
    },
    DownloadRequested {
        tab: TabId,
        url: Url,
        suggested_name: Option<String>,
    },
    /// Ambient tint sampled from the page's dominant colour, for the glass chrome.
    AmbientColor {
        tab: TabId,
        rgba: [u8; 4],
    },
    Crashed {
        tab: TabId,
        reason: String,
    },
    Closed {
        tab: TabId,
    },
}

/// The engine surface. Implementations must be `Send + Sync` and safe to call
/// from the UI thread; blocking work happens on the engine's own threads.
pub trait BrowserEngine: Send + Sync {
    fn create_tab(&self, request: TabRequest) -> Result<TabId, crate::EngineError>;
    fn close_tab(&self, tab: TabId) -> Result<(), crate::EngineError>;
    fn navigate(&self, tab: TabId, url: Url) -> Result<(), crate::EngineError>;
    fn reload(&self, tab: TabId, bypass_cache: bool) -> Result<(), crate::EngineError>;
    fn go_back(&self, tab: TabId) -> Result<(), crate::EngineError>;
    fn go_forward(&self, tab: TabId) -> Result<(), crate::EngineError>;
    fn stop(&self, tab: TabId) -> Result<(), crate::EngineError>;
    fn set_viewport(&self, tab: TabId, viewport: Viewport) -> Result<(), crate::EngineError>;
    fn set_visible(&self, tab: TabId, visible: bool) -> Result<(), crate::EngineError>;
    /// Hibernate: freeze the tab, keep a DOM snapshot for restore.
    fn hibernate(&self, tab: TabId) -> Result<(), crate::EngineError>;
    fn wake(&self, tab: TabId) -> Result<(), crate::EngineError>;
    fn eval(&self, tab: TabId, script: &str) -> Result<(), crate::EngineError>;
    fn state(&self, tab: TabId) -> Result<TabState, crate::EngineError>;
    fn tabs(&self) -> Vec<TabState>;
    /// Subscribe to the event stream. Each call returns an independent receiver.
    fn events(&self) -> broadcast::Receiver<EngineEvent>;
    /// Shut the engine down, joining all threads.
    fn shutdown(&self);
}
