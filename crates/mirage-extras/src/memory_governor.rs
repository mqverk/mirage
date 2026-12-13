//! Real RAM-budget enforcement and tab hibernation.
//!
//! The governor reads the browser process' actual resident set size from
//! `/proc/self/statm`, combines it with per-tab estimates supplied by the
//! engine, and produces an eviction plan that frees least-recently-used tabs
//! until the process is back under [`HibernationPolicy::ram_budget_bytes`].
//!
//! Hibernation is a two-state machine per tab (`Active` <-> `Hibernated`).
//! Suspending a tab stores a [`SuspendRecord`] derived from the engine's
//! [`TabSnapshot`] plus an opaque form-state blob, so waking restores the URL,
//! scroll offset and form contents without a reload.

use crate::error::{ExtrasError, ExtrasResult};
use mirage_core::{HibernationPolicy, TabId, TabSnapshot};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Fallback page size when `/proc/self/auxv` cannot be read.
const FALLBACK_PAGE_SIZE: u64 = 4096;

/// `AT_PAGESZ` from `elf.h`; the auxv entry that carries the page size.
const AT_PAGESZ: u64 = 6;

/// Read the kernel page size from `/proc/self/auxv`.
///
/// auxv is an array of `(u64 tag, u64 value)` pairs terminated by `AT_NULL`.
/// Reading it avoids hard-coding 4 KiB on architectures that use 16 KiB pages.
#[must_use]
pub fn page_size_bytes() -> u64 {
    let Ok(raw) = std::fs::read("/proc/self/auxv") else {
        return FALLBACK_PAGE_SIZE;
    };
    let mut chunks = raw.chunks_exact(16);
    while let Some(chunk) = chunks.next() {
        let tag = u64::from_ne_bytes(chunk[0..8].try_into().unwrap_or([0; 8]));
        let value = u64::from_ne_bytes(chunk[8..16].try_into().unwrap_or([0; 8]));
        if tag == AT_PAGESZ && value > 0 {
            return value;
        }
        if tag == 0 {
            break;
        }
    }
    FALLBACK_PAGE_SIZE
}

/// Resident set size of the current process, in bytes.
///
/// `/proc/self/statm` field 2 is the resident page count.
pub fn read_process_rss_bytes() -> std::io::Result<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm")?;
    let resident_pages: u64 = statm
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "statm: missing field")
        })?
        .parse()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    Ok(resident_pages.saturating_mul(page_size_bytes()))
}

/// Lifecycle of a single tab as far as the governor is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TabLifecycle {
    Active,
    Hibernated,
}

/// Everything needed to restore a suspended tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuspendRecord {
    pub tab: TabId,
    pub url: Option<String>,
    pub title: String,
    pub scroll_y: u32,
    pub form_state: String,
    pub suspended_at_unix: u64,
}

impl SuspendRecord {
    /// Build a suspend record from the engine's snapshot plus a form blob.
    #[must_use]
    pub fn from_snapshot(snapshot: &TabSnapshot, form_state: String) -> Self {
        Self {
            tab: snapshot.tab,
            url: snapshot.url.as_ref().map(ToString::to_string),
            title: snapshot.title.clone(),
            scroll_y: snapshot.scroll_y,
            form_state,
            suspended_at_unix: unix_now(),
        }
    }
}

/// Per-tab bookkeeping held by the governor.
#[derive(Debug, Clone)]
pub struct TabRecord {
    pub tab: TabId,
    pub estimated_rss: u64,
    pub last_active: Instant,
    pub pinned: bool,
    pub audible: bool,
    pub lifecycle: TabLifecycle,
    pub suspend: Option<SuspendRecord>,
}

/// The outcome of an eviction calculation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvictionPlan {
    /// Process RSS the plan was computed against.
    pub total_rss: u64,
    pub budget: u64,
    /// Bytes the selected victims are expected to release.
    pub reclaimable: u64,
    /// Victims in the order they should be hibernated (LRU first).
    pub victims: Vec<TabId>,
}

impl EvictionPlan {
    #[must_use]
    pub fn projected_rss(&self) -> u64 {
        self.total_rss.saturating_sub(self.reclaimable)
    }

    #[must_use]
    pub fn is_within_budget(&self) -> bool {
        self.projected_rss() <= self.budget
    }
}

/// Tracks tab memory and drives hibernation decisions.
#[derive(Debug)]
pub struct MemoryGovernor {
    policy: HibernationPolicy,
    tabs: BTreeMap<TabId, TabRecord>,
}

impl MemoryGovernor {
    #[must_use]
    pub fn new(policy: HibernationPolicy) -> Self {
        Self {
            policy,
            tabs: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn policy(&self) -> &HibernationPolicy {
        &self.policy
    }

    pub fn set_policy(&mut self, policy: HibernationPolicy) {
        self.policy = policy;
    }

    /// Register or refresh a tab, marking it active now.
    pub fn register(&mut self, tab: TabId, estimated_rss: u64, pinned: bool, audible: bool) {
        self.register_at(tab, estimated_rss, pinned, audible, Instant::now());
    }

    /// Register a tab with an explicit last-active instant (session restore).
    pub fn register_at(
        &mut self,
        tab: TabId,
        estimated_rss: u64,
        pinned: bool,
        audible: bool,
        last_active: Instant,
    ) {
        let suspend = self.tabs.get(&tab).and_then(|r| r.suspend.clone());
        self.tabs.insert(
            tab,
            TabRecord {
                tab,
                estimated_rss,
                last_active,
                pinned,
                audible,
                lifecycle: TabLifecycle::Active,
                suspend,
            },
        );
    }

    /// Record user activity on a tab.
    pub fn touch(&mut self, tab: TabId) {
        if let Some(record) = self.tabs.get_mut(&tab) {
            record.last_active = Instant::now();
        }
    }

    pub fn set_estimated_rss(&mut self, tab: TabId, bytes: u64) {
        if let Some(record) = self.tabs.get_mut(&tab) {
            record.estimated_rss = bytes;
        }
    }

    pub fn set_pinned(&mut self, tab: TabId, pinned: bool) {
        if let Some(record) = self.tabs.get_mut(&tab) {
            record.pinned = pinned;
        }
    }

    pub fn set_audible(&mut self, tab: TabId, audible: bool) {
        if let Some(record) = self.tabs.get_mut(&tab) {
            record.audible = audible;
        }
    }

    pub fn remove(&mut self, tab: TabId) -> Option<TabRecord> {
        self.tabs.remove(&tab)
    }

    #[must_use]
    pub fn get(&self, tab: TabId) -> Option<&TabRecord> {
        self.tabs.get(&tab)
    }

    #[must_use]
    pub fn is_hibernated(&self, tab: TabId) -> bool {
        self.tabs
            .get(&tab)
            .is_some_and(|r| r.lifecycle == TabLifecycle::Hibernated)
    }

    /// Sum of estimates for tabs that are currently resident.
    #[must_use]
    pub fn total_estimated_rss(&self) -> u64 {
        self.tabs
            .values()
            .filter(|r| r.lifecycle == TabLifecycle::Active)
            .map(|r| r.estimated_rss)
            .sum()
    }

    /// Whether policy allows this tab to be suspended at all.
    #[must_use]
    pub fn is_eligible(&self, record: &TabRecord) -> bool {
        if record.lifecycle != TabLifecycle::Active {
            return false;
        }
        if self.policy.keep_pinned && record.pinned {
            return false;
        }
        if self.policy.keep_audible && record.audible {
            return false;
        }
        true
    }

    /// Compute the eviction plan for a measured process RSS.
    ///
    /// Tabs idle for at least `idle_after` are preferred; if that is not
    /// enough to reach the budget, remaining eligible tabs are evicted in LRU
    /// order as well. Pinned/audible tabs are never selected while the policy
    /// says to keep them.
    #[must_use]
    pub fn plan_eviction(&self, process_rss: u64) -> EvictionPlan {
        let budget = self.policy.ram_budget_bytes;
        let mut plan = EvictionPlan {
            total_rss: process_rss,
            budget,
            reclaimable: 0,
            victims: Vec::new(),
        };
        if process_rss <= budget {
            return plan;
        }

        let now = Instant::now();
        let mut idle: Vec<&TabRecord> = Vec::new();
        let mut rest: Vec<&TabRecord> = Vec::new();
        for record in self.tabs.values().filter(|r| self.is_eligible(r)) {
            if now.saturating_duration_since(record.last_active) >= self.policy.idle_after {
                idle.push(record);
            } else {
                rest.push(record);
            }
        }
        idle.sort_by_key(|r| r.last_active);
        rest.sort_by_key(|r| r.last_active);

        for record in idle.into_iter().chain(rest) {
            if plan.projected_rss() <= budget {
                break;
            }
            plan.victims.push(record.tab);
            plan.reclaimable = plan.reclaimable.saturating_add(record.estimated_rss);
        }
        plan
    }

    /// Convenience: measure the real process RSS and plan against it.
    pub fn plan_eviction_from_process(&self) -> std::io::Result<EvictionPlan> {
        Ok(self.plan_eviction(read_process_rss_bytes()?))
    }

    /// Suspend a tab, preserving its snapshot and form blob.
    ///
    /// Returns the record that was stored. Suspending an already-hibernated
    /// tab is an error rather than a silent no-op.
    pub fn hibernate(
        &mut self,
        snapshot: &TabSnapshot,
        form_state: String,
    ) -> ExtrasResult<SuspendRecord> {
        let record = self.tabs.get_mut(&snapshot.tab).ok_or_else(|| {
            ExtrasError::Config(format!("tab {} is not registered", snapshot.tab))
        })?;
        if record.lifecycle == TabLifecycle::Hibernated {
            return Err(ExtrasError::Config(format!(
                "tab {} is already hibernated",
                snapshot.tab
            )));
        }
        let suspend = SuspendRecord::from_snapshot(snapshot, form_state);
        record.lifecycle = TabLifecycle::Hibernated;
        record.suspend = Some(suspend.clone());
        Ok(suspend)
    }

    /// Wake a hibernated tab and return the record needed to restore it.
    pub fn wake(&mut self, tab: TabId) -> ExtrasResult<SuspendRecord> {
        let record = self
            .tabs
            .get_mut(&tab)
            .ok_or_else(|| ExtrasError::Config(format!("tab {tab} is not registered")))?;
        if record.lifecycle != TabLifecycle::Hibernated {
            return Err(ExtrasError::Config(format!("tab {tab} is not hibernated")));
        }
        let suspend = record
            .suspend
            .take()
            .ok_or_else(|| ExtrasError::Config(format!("tab {tab} has no suspend record")))?;
        record.lifecycle = TabLifecycle::Active;
        record.last_active = Instant::now();
        Ok(suspend)
    }

    /// Apply a plan: hibernate every victim using snapshots supplied by the
    /// caller. Missing snapshots abort before any state is mutated.
    pub fn apply_plan(
        &mut self,
        plan: &EvictionPlan,
        snapshots: &BTreeMap<TabId, TabSnapshot>,
        form_state: &BTreeMap<TabId, String>,
    ) -> ExtrasResult<Vec<SuspendRecord>> {
        for tab in &plan.victims {
            if !snapshots.contains_key(tab) {
                return Err(ExtrasError::Config(format!(
                    "no snapshot supplied for eviction victim {tab}"
                )));
            }
        }
        let mut out = Vec::with_capacity(plan.victims.len());
        for tab in &plan.victims {
            let snapshot = &snapshots[tab];
            let form = form_state.get(tab).cloned().unwrap_or_default();
            out.push(self.hibernate(snapshot, form)?);
        }
        Ok(out)
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mirage_core::{ContainerId, TabId};
    use std::time::Duration;

    fn policy(budget: u64, idle_after: Duration) -> HibernationPolicy {
        HibernationPolicy {
            ram_budget_bytes: budget,
            idle_after,
            keep_pinned: true,
            keep_audible: true,
        }
    }

    fn snapshot(tab: TabId, url: &str, scroll: u32) -> TabSnapshot {
        TabSnapshot {
            tab,
            container: ContainerId::new(1),
            url: Some(url.parse().unwrap()),
            title: format!("Tab {tab}"),
            scroll_y: scroll,
            pinned: false,
            muted: false,
        }
    }

    #[test]
    fn page_size_is_plausible() {
        let ps = page_size_bytes();
        assert!(ps.is_power_of_two(), "page size {ps} not a power of two");
        assert!((1024..=65536).contains(&ps));
    }

    #[test]
    fn process_rss_is_readable_and_nonzero() {
        let rss = read_process_rss_bytes().expect("statm must be readable on Linux");
        assert!(rss > 0, "rss should be non-zero");
    }

    #[test]
    fn under_budget_evicts_nothing() {
        let mut gov = MemoryGovernor::new(policy(1000, Duration::from_secs(60)));
        gov.register(TabId::new(1), 100, false, false);
        let plan = gov.plan_eviction(900);
        assert!(plan.victims.is_empty());
        assert!(plan.is_within_budget());
    }

    #[test]
    fn evicts_lru_until_under_budget() {
        let mut gov = MemoryGovernor::new(policy(1000, Duration::from_secs(60)));
        let now = Instant::now();
        gov.register_at(
            TabId::new(1),
            300,
            false,
            false,
            now - Duration::from_secs(900),
        );
        gov.register_at(
            TabId::new(2),
            200,
            false,
            false,
            now - Duration::from_secs(600),
        );
        gov.register_at(
            TabId::new(3),
            100,
            false,
            false,
            now - Duration::from_secs(10),
        );
        let plan = gov.plan_eviction(1500);
        // 1500 -> 1200 -> 1000: two oldest idle tabs.
        assert_eq!(plan.victims, vec![TabId::new(1), TabId::new(2)]);
        assert_eq!(plan.reclaimable, 500);
        assert!(plan.is_within_budget());
    }

    #[test]
    fn pinned_and_audible_are_never_evicted() {
        let mut gov = MemoryGovernor::new(policy(100, Duration::from_secs(1)));
        let old = Instant::now() - Duration::from_secs(3600);
        gov.register_at(TabId::new(1), 500, true, false, old);
        gov.register_at(TabId::new(2), 500, false, true, old);
        let plan = gov.plan_eviction(2000);
        assert!(plan.victims.is_empty());
        assert!(!plan.is_within_budget());
    }

    #[test]
    fn idle_tabs_are_preferred_over_recent_ones() {
        let mut gov = MemoryGovernor::new(policy(1000, Duration::from_secs(300)));
        let now = Instant::now();
        // Recent tab is older in LRU terms than the idle one? No: idle tab is
        // older, but we assert the idle set is consumed first even when a
        // recent tab is larger and would free more.
        gov.register_at(
            TabId::new(1),
            100,
            false,
            false,
            now - Duration::from_secs(1000),
        );
        gov.register_at(
            TabId::new(2),
            900,
            false,
            false,
            now - Duration::from_secs(5),
        );
        let plan = gov.plan_eviction(1500);
        assert_eq!(plan.victims.first(), Some(&TabId::new(1)));
        assert_eq!(plan.victims, vec![TabId::new(1), TabId::new(2)]);
    }

    #[test]
    fn policy_can_allow_pinned_eviction() {
        let mut p = policy(100, Duration::from_secs(1));
        p.keep_pinned = false;
        let mut gov = MemoryGovernor::new(p);
        gov.register_at(
            TabId::new(1),
            500,
            true,
            false,
            Instant::now() - Duration::from_secs(3600),
        );
        let plan = gov.plan_eviction(2000);
        assert_eq!(plan.victims, vec![TabId::new(1)]);
    }

    #[test]
    fn hibernate_and_wake_round_trip() {
        let mut gov = MemoryGovernor::new(policy(1000, Duration::from_secs(60)));
        let tab = TabId::new(7);
        gov.register(tab, 400, false, false);
        let snap = snapshot(tab, "https://example.com/a", 512);
        let rec = gov.hibernate(&snap, "q=hello".into()).unwrap();
        assert_eq!(rec.url.as_deref(), Some("https://example.com/a"));
        assert_eq!(rec.scroll_y, 512);
        assert_eq!(rec.form_state, "q=hello");
        assert!(gov.is_hibernated(tab));
        assert_eq!(gov.total_estimated_rss(), 0);

        let restored = gov.wake(tab).unwrap();
        assert_eq!(restored, rec);
        assert!(!gov.is_hibernated(tab));
        assert_eq!(gov.total_estimated_rss(), 400);
    }

    #[test]
    fn double_hibernate_and_wake_active_are_errors() {
        let mut gov = MemoryGovernor::new(policy(1000, Duration::from_secs(60)));
        let tab = TabId::new(8);
        gov.register(tab, 10, false, false);
        let snap = snapshot(tab, "https://example.com", 0);
        gov.hibernate(&snap, String::new()).unwrap();
        assert!(matches!(
            gov.hibernate(&snap, String::new()),
            Err(ExtrasError::Config(_))
        ));
        gov.wake(tab).unwrap();
        assert!(matches!(gov.wake(tab), Err(ExtrasError::Config(_))));
    }

    #[test]
    fn apply_plan_requires_all_snapshots() {
        let mut gov = MemoryGovernor::new(policy(100, Duration::from_secs(1)));
        let tab = TabId::new(9);
        gov.register_at(
            tab,
            500,
            false,
            false,
            Instant::now() - Duration::from_secs(100),
        );
        let plan = gov.plan_eviction(2000);
        assert_eq!(plan.victims, vec![tab]);
        let err = gov.apply_plan(&plan, &BTreeMap::new(), &BTreeMap::new());
        assert!(err.is_err());
        assert!(!gov.is_hibernated(tab), "failed plan must not mutate state");

        let mut snaps = BTreeMap::new();
        snaps.insert(tab, snapshot(tab, "https://example.com", 3));
        let records = gov.apply_plan(&plan, &snaps, &BTreeMap::new()).unwrap();
        assert_eq!(records.len(), 1);
        assert!(gov.is_hibernated(tab));
    }
}
