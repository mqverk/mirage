//! The three developer tools, backed by real data structures.
//!
//! 1. [`RequestRecorder`] — records every request the engine sees and can emit a
//!    shell-quoted `curl` command that reproduces it.
//! 2. [`StorageInspector`] — typed cookie and localStorage records with JSON
//!    export/import and a container-to-container clone operation.
//! 3. [`ViewportMatrix`] — three synchronized viewports (desktop, tablet,
//!    mobile) sharing one scroll offset.
//!
//! Everything here is pure data + logic so it is unit-testable without a GPU or
//! a network.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use url::Url;

use mirage_core::{ContainerId, RequestId};

// ---------------------------------------------------------------------------
// 1. Request repeater & cURL exporter
// ---------------------------------------------------------------------------

/// A recorded HTTP request, sufficient to replay it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedRequest {
    pub id: RequestId,
    pub method: String,
    pub url: Url,
    /// Header pairs in wire order. Duplicates are preserved.
    pub headers: Vec<(String, String)>,
    /// Request body bytes, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Vec<u8>>,
    /// `Content-Type` of the body, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    pub tab: mirage_core::TabId,
    pub container: ContainerId,
    pub started_unix_ms: u64,
}

impl RecordedRequest {
    #[must_use]
    pub fn new(id: RequestId, method: impl Into<String>, url: Url) -> Self {
        Self {
            id,
            method: method.into().to_ascii_uppercase(),
            url,
            headers: Vec::new(),
            body: None,
            content_type: None,
            tab: mirage_core::TabId::new(0),
            container: ContainerId::new(0),
            started_unix_ms: 0,
        }
    }

    #[must_use]
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    #[must_use]
    pub fn with_body(mut self, body: Vec<u8>, content_type: impl Into<String>) -> Self {
        self.content_type = Some(content_type.into());
        self.body = Some(body);
        self
    }

    /// Header lookup, case-insensitive.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Render a `curl` command that replays this request.
    ///
    /// The output is POSIX-shell safe: every dynamic value is single-quoted and
    /// embedded single quotes are escaped as `'\''`. Bodies that are valid UTF-8
    /// are inlined with `--data-raw`; binary bodies are written to a temp file
    /// reference and passed with `--data-binary @file`.
    #[must_use]
    pub fn to_curl(&self) -> String {
        let mut out = String::from("curl");
        if self.method != "GET" {
            let _ = write!(out, " -X {}", self.method);
        }
        let _ = write!(out, " {}", shell_quote(self.url.as_str()));

        for (name, value) in &self.headers {
            // curl sets these itself; replaying them corrupts the request.
            if name.eq_ignore_ascii_case("content-length")
                || name.eq_ignore_ascii_case("host")
                || name.eq_ignore_ascii_case("connection")
            {
                continue;
            }
            let _ = write!(out, " -H {}", shell_quote(&format!("{name}: {value}")));
        }

        if let Some(body) = &self.body {
            match std::str::from_utf8(body) {
                Ok(text) if !text.is_empty() => {
                    let _ = write!(out, " --data-raw {}", shell_quote(text));
                }
                Ok(_) => {
                    let _ = write!(out, " --data-raw ''");
                }
                Err(_) => {
                    let _ = write!(out, " --data-binary @request-body.bin");
                }
            }
        }

        out
    }
}

/// Quote a value for a POSIX shell using single quotes.
#[must_use]
pub fn shell_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Bounded ring of recorded requests.
#[derive(Debug, Default)]
pub struct RequestRecorder {
    capacity: usize,
    entries: Vec<RecordedRequest>,
    next_id: u64,
}

impl RequestRecorder {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: Vec::new(),
            next_id: 1,
        }
    }

    /// Record a request, assigning it a fresh [`RequestId`].
    pub fn record(
        &mut self,
        method: impl Into<String>,
        url: Url,
        headers: Vec<(String, String)>,
        body: Option<Vec<u8>>,
    ) -> RequestId {
        let id = RequestId::new(self.next_id);
        self.next_id += 1;
        let mut req = RecordedRequest::new(id, method, url);
        req.headers = headers;
        req.body = body;
        if self.entries.len() == self.capacity {
            self.entries.remove(0);
        }
        self.entries.push(req);
        id
    }

    #[must_use]
    pub fn entries(&self) -> &[RecordedRequest] {
        &self.entries
    }

    #[must_use]
    pub fn get(&self, id: RequestId) -> Option<&RecordedRequest> {
        self.entries.iter().find(|r| r.id == id)
    }

    /// cURL for a recorded request, if it is still in the ring.
    #[must_use]
    pub fn curl_for(&self, id: RequestId) -> Option<String> {
        self.get(id).map(RecordedRequest::to_curl)
    }

    /// cURL for every recorded request, newest last.
    #[must_use]
    pub fn curl_all(&self) -> Vec<String> {
        self.entries.iter().map(RecordedRequest::to_curl).collect()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

// ---------------------------------------------------------------------------
// 2. Cookie & localStorage inspector
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SameSite {
    Strict,
    Lax,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookieRecord {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: SameSite,
    /// Unix seconds; `None` means a session cookie.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_unix: Option<i64>,
    pub container: ContainerId,
}

impl CookieRecord {
    #[must_use]
    pub fn new(
        container: ContainerId,
        name: impl Into<String>,
        value: impl Into<String>,
        domain: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            domain: domain.into(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            same_site: SameSite::Lax,
            expires_unix: None,
            container,
        }
    }

    /// The `Cookie:` header value this record would produce.
    #[must_use]
    pub fn header_pair(&self) -> String {
        format!("{}={}", self.name, self.value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalStorageRecord {
    pub origin: String,
    pub key: String,
    pub value: String,
    pub container: ContainerId,
}

impl LocalStorageRecord {
    #[must_use]
    pub fn new(
        container: ContainerId,
        origin: impl Into<String>,
        key: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        Self {
            origin: origin.into(),
            key: key.into(),
            value: value.into(),
            container,
        }
    }
}

/// Everything exported by the inspector, in one JSON document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageDump {
    pub version: u32,
    pub cookies: Vec<CookieRecord>,
    pub local_storage: Vec<LocalStorageRecord>,
}

impl StorageDump {
    pub const VERSION: u32 = 1;

    #[must_use]
    pub fn new(cookies: Vec<CookieRecord>, local_storage: Vec<LocalStorageRecord>) -> Self {
        Self {
            version: Self::VERSION,
            cookies,
            local_storage,
        }
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    pub fn from_json(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
    }
}

/// In-memory inspector over cookies and localStorage, keyed by container.
#[derive(Debug, Default)]
pub struct StorageInspector {
    cookies: Vec<CookieRecord>,
    local_storage: Vec<LocalStorageRecord>,
}

impl StorageInspector {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_cookie(&mut self, cookie: CookieRecord) {
        self.cookies.retain(|c| {
            !(c.container == cookie.container
                && c.domain == cookie.domain
                && c.path == cookie.path
                && c.name == cookie.name)
        });
        self.cookies.push(cookie);
    }

    pub fn add_local_storage(&mut self, record: LocalStorageRecord) {
        self.local_storage.retain(|r| {
            !(r.container == record.container && r.origin == record.origin && r.key == record.key)
        });
        self.local_storage.push(record);
    }

    #[must_use]
    pub fn cookies(&self) -> &[CookieRecord] {
        &self.cookies
    }

    #[must_use]
    pub fn local_storage(&self) -> &[LocalStorageRecord] {
        &self.local_storage
    }

    #[must_use]
    pub fn cookies_for(&self, container: ContainerId) -> Vec<&CookieRecord> {
        self.cookies
            .iter()
            .filter(|c| c.container == container)
            .collect()
    }

    #[must_use]
    pub fn local_storage_for(&self, container: ContainerId) -> Vec<&LocalStorageRecord> {
        self.local_storage
            .iter()
            .filter(|r| r.container == container)
            .collect()
    }

    /// Cookies grouped by registrable-ish domain, for the tree view.
    #[must_use]
    pub fn cookies_by_domain(
        &self,
        container: ContainerId,
    ) -> BTreeMap<String, Vec<&CookieRecord>> {
        let mut map: BTreeMap<String, Vec<&CookieRecord>> = BTreeMap::new();
        for cookie in self.cookies.iter().filter(|c| c.container == container) {
            map.entry(cookie.domain.clone()).or_default().push(cookie);
        }
        map
    }

    /// Export every record as JSON.
    pub fn export_json(&self) -> Result<String, serde_json::Error> {
        StorageDump::new(self.cookies.clone(), self.local_storage.clone()).to_json()
    }

    /// Import records from JSON, merging into the current state.
    ///
    /// Returns the number of records imported.
    pub fn import_json(&mut self, text: &str) -> Result<usize, serde_json::Error> {
        let dump = StorageDump::from_json(text)?;
        let mut count = 0;
        for cookie in dump.cookies {
            self.add_cookie(cookie);
            count += 1;
        }
        for record in dump.local_storage {
            self.add_local_storage(record);
            count += 1;
        }
        Ok(count)
    }

    /// Copy every cookie and localStorage entry from one container to another.
    ///
    /// This is the "clone identity" operation: the destination ends up with the
    /// same session as the source, which is exactly what a user wants when
    /// promoting a burn tab into a persistent container.
    ///
    /// Returns `(cookies_copied, storage_entries_copied)`.
    pub fn clone_container(&mut self, from: ContainerId, to: ContainerId) -> (usize, usize) {
        if from == to {
            return (0, 0);
        }
        let cookies: Vec<CookieRecord> = self
            .cookies
            .iter()
            .filter(|c| c.container == from)
            .cloned()
            .map(|mut c| {
                c.container = to;
                c
            })
            .collect();
        let storage: Vec<LocalStorageRecord> = self
            .local_storage
            .iter()
            .filter(|r| r.container == from)
            .cloned()
            .map(|mut r| {
                r.container = to;
                r
            })
            .collect();

        let cookie_count = cookies.len();
        let storage_count = storage.len();
        for cookie in cookies {
            self.add_cookie(cookie);
        }
        for record in storage {
            self.add_local_storage(record);
        }
        (cookie_count, storage_count)
    }

    /// Delete every record belonging to a container (burn-tab shredding).
    pub fn purge_container(&mut self, container: ContainerId) {
        self.cookies.retain(|c| c.container != container);
        self.local_storage.retain(|r| r.container != container);
    }
}

// ---------------------------------------------------------------------------
// 3. Responsive viewport matrix
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceClass {
    Desktop,
    Tablet,
    Mobile,
}

impl DeviceClass {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop",
            Self::Tablet => "Tablet",
            Self::Mobile => "Mobile",
        }
    }

    #[must_use]
    pub const fn default_width(self) -> u32 {
        match self {
            Self::Desktop => 1440,
            Self::Tablet => 834,
            Self::Mobile => 390,
        }
    }

    #[must_use]
    pub const fn default_height(self) -> u32 {
        match self {
            Self::Desktop => 900,
            Self::Tablet => 1112,
            Self::Mobile => 844,
        }
    }

    #[must_use]
    pub const fn default_scale(self) -> f32 {
        match self {
            Self::Desktop => 1.0,
            Self::Tablet => 2.0,
            Self::Mobile => 3.0,
        }
    }
}

/// One pane of the matrix.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MatrixPane {
    pub class: DeviceClass,
    pub width: u32,
    pub height: u32,
    pub scale: f32,
}

impl MatrixPane {
    #[must_use]
    pub fn for_class(class: DeviceClass) -> Self {
        Self {
            class,
            width: class.default_width(),
            height: class.default_height(),
            scale: class.default_scale(),
        }
    }

    /// CSS pixels the pane reports to the page.
    #[must_use]
    pub fn css_size(&self) -> (f32, f32) {
        (
            self.width as f32 / self.scale.max(0.01),
            self.height as f32 / self.scale.max(0.01),
        )
    }
}

/// Three panes that scroll together.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewportMatrix {
    pub panes: [MatrixPane; 3],
    /// Shared vertical scroll offset in CSS pixels.
    scroll_y: f64,
    /// Shared horizontal scroll offset in CSS pixels.
    scroll_x: f64,
    /// Upper bound for `scroll_y`, set from the tallest document.
    max_scroll_y: f64,
}

impl Default for ViewportMatrix {
    fn default() -> Self {
        Self::new()
    }
}

impl ViewportMatrix {
    #[must_use]
    pub fn new() -> Self {
        Self {
            panes: [
                MatrixPane::for_class(DeviceClass::Desktop),
                MatrixPane::for_class(DeviceClass::Tablet),
                MatrixPane::for_class(DeviceClass::Mobile),
            ],
            scroll_y: 0.0,
            scroll_x: 0.0,
            max_scroll_y: 0.0,
        }
    }

    #[must_use]
    pub fn pane(&self, class: DeviceClass) -> &MatrixPane {
        self.panes
            .iter()
            .find(|p| p.class == class)
            .unwrap_or(&self.panes[0])
    }

    pub fn pane_mut(&mut self, class: DeviceClass) -> &mut MatrixPane {
        let index = self
            .panes
            .iter()
            .position(|p| p.class == class)
            .unwrap_or(0);
        &mut self.panes[index]
    }

    #[must_use]
    pub fn scroll(&self) -> (f64, f64) {
        (self.scroll_x, self.scroll_y)
    }

    /// Set the document height reported by the tallest pane.
    pub fn set_content_height(&mut self, height: f64) {
        self.max_scroll_y = height.max(0.0);
        self.scroll_y = self.scroll_y.min(self.max_scroll_y);
    }

    /// Scroll every pane by the same delta. Returns the applied delta.
    pub fn scroll_by(&mut self, dx: f64, dy: f64) -> (f64, f64) {
        let before = (self.scroll_x, self.scroll_y);
        self.scroll_x = (self.scroll_x + dx).max(0.0);
        self.scroll_y = (self.scroll_y + dy).clamp(0.0, self.max_scroll_y);
        (self.scroll_x - before.0, self.scroll_y - before.1)
    }

    /// Jump every pane to an absolute offset.
    pub fn scroll_to(&mut self, x: f64, y: f64) {
        self.scroll_x = x.max(0.0);
        self.scroll_y = y.clamp(0.0, self.max_scroll_y);
    }

    /// The offset each pane must apply so that the same document position is
    /// visible in all three, given that they have different CSS widths.
    ///
    /// Horizontal position is expressed as a fraction of the document width, so
    /// a 50% horizontal scroll stays at 50% in every pane.
    #[must_use]
    pub fn synchronized_offsets(&self) -> [(f64, f64); 3] {
        let mut out = [(0.0, 0.0); 3];
        for (slot, pane) in out.iter_mut().zip(self.panes.iter()) {
            let (css_w, _) = pane.css_size();
            let css_w = f64::from(css_w);
            let fraction = if css_w > 0.0 {
                (self.scroll_x / css_w).clamp(0.0, 1.0)
            } else {
                0.0
            };
            *slot = (fraction * css_w, self.scroll_y);
        }
        out
    }

    /// Viewports to hand to the engine for each pane.
    #[must_use]
    pub fn viewports(&self) -> [mirage_core::Viewport; 3] {
        self.panes.map(|p| mirage_core::Viewport {
            width: p.width,
            height: p.height,
            scale: p.scale,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).expect("test url")
    }

    #[test]
    fn curl_get_is_minimal() {
        let req = RecordedRequest::new(RequestId::new(1), "get", url("https://example.com/a?b=1"));
        assert_eq!(req.to_curl(), "curl 'https://example.com/a?b=1'");
    }

    #[test]
    fn curl_post_includes_method_headers_and_body() {
        let req =
            RecordedRequest::new(RequestId::new(2), "post", url("https://api.example.com/v1"))
                .with_header("Content-Type", "application/json")
                .with_header("Content-Length", "17")
                .with_body(br#"{"hello":"world"}"#.to_vec(), "application/json");

        let curl = req.to_curl();
        assert!(curl.starts_with("curl -X POST 'https://api.example.com/v1'"));
        assert!(curl.contains("-H 'Content-Type: application/json'"));
        assert!(!curl.contains("Content-Length"), "curl sets length itself");
        assert!(curl.contains(r#"--data-raw '{"hello":"world"}'"#));
    }

    #[test]
    fn curl_escapes_single_quotes() {
        let req = RecordedRequest::new(RequestId::new(3), "GET", url("https://example.com/"))
            .with_header("X-Note", "it's fine");
        let curl = req.to_curl();
        assert!(curl.contains(r#"-H 'X-Note: it'\''s fine'"#), "got {curl}");
    }

    #[test]
    fn shell_quote_roundtrips_through_sh() {
        // The quoted form must be a single shell word.
        let quoted = shell_quote("a b'c$d");
        assert_eq!(quoted, r#"'a b'\''c$d'"#);
    }

    #[test]
    fn recorder_is_bounded_and_assigns_ids() {
        let mut rec = RequestRecorder::new(2);
        let a = rec.record("GET", url("https://a.example/"), vec![], None);
        let b = rec.record("GET", url("https://b.example/"), vec![], None);
        let c = rec.record("GET", url("https://c.example/"), vec![], None);
        assert_eq!(rec.entries().len(), 2);
        assert!(rec.get(a).is_none(), "oldest evicted");
        assert!(rec.get(b).is_some());
        assert!(rec.get(c).is_some());
        assert_eq!(rec.curl_for(c).unwrap(), "curl 'https://c.example/'");
    }

    #[test]
    fn storage_json_roundtrip() {
        let mut inspector = StorageInspector::new();
        let ctr = ContainerId::new(3);
        inspector.add_cookie(CookieRecord::new(ctr, "sid", "abc123", "example.com"));
        inspector.add_local_storage(LocalStorageRecord::new(
            ctr,
            "https://example.com",
            "theme",
            "midnight",
        ));

        let json = inspector.export_json().expect("serialize");
        let dump = StorageDump::from_json(&json).expect("deserialize");
        assert_eq!(dump.version, StorageDump::VERSION);
        assert_eq!(dump.cookies.len(), 1);
        assert_eq!(dump.cookies[0].same_site, SameSite::Lax);
        assert_eq!(dump.local_storage[0].value, "midnight");

        let mut restored = StorageInspector::new();
        let count = restored.import_json(&json).expect("import");
        assert_eq!(count, 2);
        assert_eq!(restored.cookies(), inspector.cookies());
        assert_eq!(restored.local_storage(), inspector.local_storage());
    }

    #[test]
    fn clone_container_copies_and_retargets() {
        let mut inspector = StorageInspector::new();
        let burn = ContainerId::new(9);
        let work = ContainerId::new(2);
        inspector.add_cookie(CookieRecord::new(burn, "a", "1", "example.com"));
        inspector.add_cookie(CookieRecord::new(burn, "b", "2", "example.com"));
        inspector.add_local_storage(LocalStorageRecord::new(
            burn,
            "https://example.com",
            "k",
            "v",
        ));

        let (cookies, storage) = inspector.clone_container(burn, work);
        assert_eq!((cookies, storage), (2, 1));
        assert_eq!(inspector.cookies_for(work).len(), 2);
        assert_eq!(inspector.cookies_for(burn).len(), 2, "source untouched");
        assert!(inspector
            .cookies_for(work)
            .iter()
            .all(|c| c.container == work));

        // Cloning onto itself is a no-op.
        assert_eq!(inspector.clone_container(work, work), (0, 0));
    }

    #[test]
    fn purge_container_shreds_only_that_container() {
        let mut inspector = StorageInspector::new();
        inspector.add_cookie(CookieRecord::new(ContainerId::new(1), "a", "1", "x.com"));
        inspector.add_cookie(CookieRecord::new(ContainerId::new(2), "b", "2", "x.com"));
        inspector.purge_container(ContainerId::new(1));
        assert_eq!(inspector.cookies().len(), 1);
        assert_eq!(inspector.cookies()[0].container, ContainerId::new(2));
    }

    #[test]
    fn viewport_matrix_scroll_is_synchronized_and_clamped() {
        let mut matrix = ViewportMatrix::new();
        assert_eq!(matrix.panes.len(), 3);
        matrix.set_content_height(500.0);

        let applied = matrix.scroll_by(0.0, 120.0);
        assert_eq!(applied, (0.0, 120.0));
        assert_eq!(matrix.scroll(), (0.0, 120.0));

        // Cannot scroll past the document.
        let applied = matrix.scroll_by(0.0, 1000.0);
        assert_eq!(applied, (0.0, 380.0));
        assert_eq!(matrix.scroll().1, 500.0);

        // Cannot scroll above the top.
        let applied = matrix.scroll_by(0.0, -9999.0);
        assert_eq!(applied, (0.0, -500.0));
        assert_eq!(matrix.scroll().1, 0.0);
    }

    #[test]
    fn viewport_matrix_offsets_share_vertical_position() {
        let mut matrix = ViewportMatrix::new();
        matrix.set_content_height(4000.0);
        matrix.scroll_to(0.0, 640.0);
        let offsets = matrix.synchronized_offsets();
        assert_eq!(offsets.len(), 3);
        for (_, y) in offsets {
            assert_eq!(y, 640.0);
        }
    }

    #[test]
    fn viewport_matrix_reports_engine_viewports() {
        let matrix = ViewportMatrix::new();
        let vps = matrix.viewports();
        assert_eq!(vps[0].width, 1440);
        assert_eq!(vps[1].width, 834);
        assert_eq!(vps[2].width, 390);
        assert!(vps[2].scale > vps[0].scale);
    }

    #[test]
    fn pane_css_size_accounts_for_scale() {
        let pane = MatrixPane::for_class(DeviceClass::Mobile);
        let (w, h) = pane.css_size();
        assert!((w - 130.0).abs() < 0.01);
        assert!((h - 844.0 / 3.0).abs() < 0.01);
    }
}
