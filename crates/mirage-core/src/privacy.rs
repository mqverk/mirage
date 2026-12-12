//! Request filtering: adblock, request matrix, URL hygiene, WebRTC policy.

use crate::{ContainerId, TabId};
use serde::{Deserialize, Serialize};
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ResourceType {
    Document,
    Script,
    Xhr,
    Frame,
    Image,
    Media,
    Stylesheet,
    Font,
    Websocket,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestMeta {
    pub id: crate::RequestId,
    pub url: Url,
    pub host: String,
    pub method: String,
    pub resource_type: ResourceType,
    pub is_third_party: bool,
    pub container: ContainerId,
    pub tab: TabId,
    pub initiator: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlockReason {
    Adblock,
    Tracker,
    RequestMatrix,
    WebRtc,
    UrlHygiene,
    UserRule,
    HttpsUpgrade,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FilterDecision {
    Allow,
    Block(BlockReason),
    /// Rewrite the URL before it leaves the browser (HTTPS upgrade, param strip).
    Rewrite(Url),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterStats {
    pub blocked_total: u64,
    pub blocked_by_list: u64,
    pub blocked_by_matrix: u64,
    pub blocked_webrtc: u64,
    pub rewritten: u64,
    pub per_host: Vec<(String, u64)>,
}

/// Per-domain toggles for the uMatrix-style request matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatrixRule {
    pub domain: String,
    pub allow: Vec<ResourceType>,
    pub deny: Vec<ResourceType>,
}

pub trait RequestFilter: Send + Sync {
    fn decide(&self, request: &RequestMeta) -> FilterDecision;
    fn stats(&self) -> FilterStats;
    fn set_matrix_rule(&self, rule: MatrixRule) -> Result<(), crate::PrivacyError>;
    fn matrix_rules(&self) -> Vec<MatrixRule>;
    fn reload_lists(&self) -> Result<usize, crate::PrivacyError>;
    fn add_user_rule(&self, rule: &str) -> Result<(), crate::PrivacyError>;
    /// Cosmetic filters (element hiding) for a host, as CSS selectors.
    fn cosmetic_selectors(&self, host: &str) -> Vec<String>;
}

/// URL hygiene configuration applied before navigation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HygieneConfig {
    pub strip_tracking_params: bool,
    pub https_only: bool,
    pub suppress_cookie_banners: bool,
    pub extra_params: Vec<String>,
}

impl Default for HygieneConfig {
    fn default() -> Self {
        Self {
            strip_tracking_params: true,
            https_only: true,
            suppress_cookie_banners: true,
            extra_params: vec![
                "utm_source".into(),
                "utm_medium".into(),
                "utm_campaign".into(),
                "utm_term".into(),
                "utm_content".into(),
                "fbclid".into(),
                "gclid".into(),
                "msclkid".into(),
                "igshid".into(),
                "si".into(),
                "mc_cid".into(),
                "mc_eid".into(),
            ],
        }
    }
}
