//! Servo 0.9 embedding, WebRender compositing and DevTools overlays for Mirage.
//!
//! Owned by Agent 1 (`agent-engine-ui`). Implements [`mirage_core::BrowserEngine`].
//!
//! # Modules
//!
//! * [`servo_engine`] — the real Servo embedding. [`ServoEngine`] is the
//!   `Send + Sync` handle the UI holds; [`ServoHost`] owns the `!Send` Servo
//!   objects and is driven from the window thread.
//! * [`compositor`] — the wgpu surface that page frames are blitted into.
//! * [`devtools`] — request repeater/cURL exporter, cookie & localStorage
//!   inspector, responsive viewport matrix.
//!
//! # Why frames are read back
//!
//! Servo 0.9.0 can present straight to a window through
//! `WindowRenderingContext`, but that path owns the window's GL surface. Mirage
//! needs the same surface for its wgpu/egui chrome and for split view, so the
//! engine paints each tab into an offscreen context and hands the pixels to
//! [`compositor::Compositor`]. The cost is one readback per painted frame; the
//! benefit is that the shell owns compositing, which is what makes the Liquid
//! Glass material able to sample page content.

#![deny(missing_debug_implementations)]

pub mod compositor;
pub mod devtools;
pub mod servo_engine;

pub use compositor::{Compositor, CompositorError, PageQuad};
pub use devtools::{
    shell_quote, CookieRecord, DeviceClass, LocalStorageRecord, MatrixPane, RecordedRequest,
    RequestRecorder, SameSite, StorageDump, StorageInspector, ViewportMatrix,
};
pub use servo_engine::{
    default_tab_request, security_for, Frame, HostMode, ServoEngine, ServoHost,
};

use std::sync::Arc;

use url::Url;

use mirage_core::{
    BlockReason, FilterDecision, FilterStats, HygieneConfig, MatrixRule, PrivacyError,
    RequestFilter, RequestMeta,
};

/// A [`RequestFilter`] that performs URL hygiene and nothing else.
///
/// `mirage-privacy` owns the real adblock/tracker engine. Until that crate
/// lands, the binary needs *some* filter so the engine's privacy hook is
/// exercised; this one is not a no-op — it upgrades `http` to `https` and strips
/// the tracking parameters listed in [`HygieneConfig`], which is exactly the
/// `UrlHygiene` half of the contract.
#[derive(Debug)]
pub struct HygieneFilter {
    config: HygieneConfig,
    stats: parking_lot::Mutex<FilterStats>,
}

impl Default for HygieneFilter {
    fn default() -> Self {
        Self::new(HygieneConfig::default())
    }
}

impl HygieneFilter {
    #[must_use]
    pub fn new(config: HygieneConfig) -> Self {
        Self {
            config,
            stats: parking_lot::Mutex::new(FilterStats::default()),
        }
    }

    /// Strip configured tracking parameters from a URL.
    #[must_use]
    pub fn strip_params(&self, url: &Url) -> Option<Url> {
        if !self.config.strip_tracking_params {
            return None;
        }
        let pairs: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(k, _)| {
                !self
                    .config
                    .extra_params
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(k))
            })
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        if pairs.len() == url.query_pairs().count() {
            return None;
        }
        let mut cleaned = url.clone();
        {
            let mut qp = cleaned.query_pairs_mut();
            qp.clear();
            for (k, v) in &pairs {
                qp.append_pair(k, v);
            }
        }
        Some(cleaned)
    }
}

impl RequestFilter for HygieneFilter {
    fn decide(&self, request: &RequestMeta) -> FilterDecision {
        if self.config.https_only && request.url.scheme() == "http" {
            let mut upgraded = request.url.clone();
            if upgraded.set_scheme("https").is_ok() {
                self.stats.lock().rewritten += 1;
                return FilterDecision::Rewrite(upgraded);
            }
        }
        if let Some(cleaned) = self.strip_params(&request.url) {
            self.stats.lock().rewritten += 1;
            return FilterDecision::Rewrite(cleaned);
        }
        FilterDecision::Allow
    }

    fn stats(&self) -> FilterStats {
        self.stats.lock().clone()
    }

    fn set_matrix_rule(&self, _rule: MatrixRule) -> Result<(), PrivacyError> {
        Err(unsupported("the request matrix"))
    }

    fn matrix_rules(&self) -> Vec<MatrixRule> {
        Vec::new()
    }

    fn reload_lists(&self) -> Result<usize, PrivacyError> {
        Err(unsupported("filter lists"))
    }

    fn add_user_rule(&self, _rule: &str) -> Result<(), PrivacyError> {
        Err(unsupported("user rules"))
    }

    fn cosmetic_selectors(&self, _host: &str) -> Vec<String> {
        Vec::new()
    }
}

/// `PrivacyError` has no "unsupported" variant, so report the missing subsystem
/// as an invalid rule with an explicit message rather than silently succeeding.
fn unsupported(what: &str) -> PrivacyError {
    PrivacyError::InvalidRule(format!(
        "{what} are owned by mirage-privacy, which is not linked into this build"
    ))
}

/// Build a filter suitable for running the engine today.
#[must_use]
pub fn default_filter() -> Arc<dyn RequestFilter> {
    Arc::new(HygieneFilter::default())
}

/// The block reason a filter reported, for display in the UI.
#[must_use]
pub fn describe_block(reason: BlockReason) -> &'static str {
    match reason {
        BlockReason::Adblock => "blocked by an ad filter list",
        BlockReason::Tracker => "blocked as a known tracker",
        BlockReason::RequestMatrix => "blocked by the per-site request matrix",
        BlockReason::WebRtc => "blocked: WebRTC is disabled for this container",
        BlockReason::UrlHygiene => "blocked by URL hygiene rules",
        BlockReason::UserRule => "blocked by a user rule",
        BlockReason::HttpsUpgrade => "blocked: could not upgrade to HTTPS",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mirage_core::{ContainerId, RequestId, ResourceType, TabId};

    fn meta(url: &str) -> RequestMeta {
        let url = Url::parse(url).expect("test url");
        RequestMeta {
            id: RequestId::new(1),
            host: url.host_str().unwrap_or_default().to_string(),
            url,
            method: "GET".to_string(),
            resource_type: ResourceType::Document,
            is_third_party: false,
            container: ContainerId::new(1),
            tab: TabId::new(1),
            initiator: None,
        }
    }

    #[test]
    fn hygiene_filter_upgrades_http() {
        let filter = HygieneFilter::default();
        match filter.decide(&meta("http://example.com/page")) {
            FilterDecision::Rewrite(url) => assert_eq!(url.scheme(), "https"),
            other => panic!("expected rewrite, got {other:?}"),
        }
    }

    #[test]
    fn hygiene_filter_strips_tracking_params() {
        let filter = HygieneFilter::default();
        match filter.decide(&meta("https://example.com/p?utm_source=x&id=7&fbclid=y")) {
            FilterDecision::Rewrite(url) => {
                assert_eq!(url.query(), Some("id=7"));
            }
            other => panic!("expected rewrite, got {other:?}"),
        }
    }

    #[test]
    fn hygiene_filter_allows_clean_urls() {
        let filter = HygieneFilter::default();
        assert_eq!(
            filter.decide(&meta("https://example.com/p?id=7")),
            FilterDecision::Allow
        );
    }

    #[test]
    fn hygiene_filter_counts_rewrites() {
        let filter = HygieneFilter::default();
        let _ = filter.decide(&meta("http://a.example/"));
        let _ = filter.decide(&meta("https://b.example/?utm_medium=x"));
        assert_eq!(filter.stats().rewritten, 2);
    }

    #[test]
    fn matrix_rules_report_the_owning_crate() {
        let filter = HygieneFilter::default();
        let err = filter.set_matrix_rule(MatrixRule {
            domain: "example.com".into(),
            allow: vec![],
            deny: vec![],
        });
        assert!(err.is_err());
        assert!(filter.matrix_rules().is_empty());
    }

    #[test]
    fn block_reasons_have_human_text() {
        assert!(describe_block(BlockReason::Tracker).contains("tracker"));
        assert!(describe_block(BlockReason::WebRtc).contains("WebRTC"));
    }
}
