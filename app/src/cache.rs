//! PR data kept between visits (stale-while-revalidate) and its copy on disk.
//!
//! The view shows what is cached at once and refetches in the background. Every request for a
//! (PR, part) gets a sequence number; a response is kept only when it is newer than the one the
//! cache already holds, so a slow early response never overwrites a later one. Only successes are
//! cached. Diffs stay in memory only (as in the web client); the PR list and the detail + extras
//! of recently opened PRs are written to the app data directory.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::types::{PrCore, PrDetail, PrExtras, SearchedPr};

/// PRs held in memory.
pub const CAPACITY: usize = 32;
/// Diff bytes held across cached PRs; beyond it the least recently used diffs go first.
pub const DIFF_BUDGET: usize = 48 * 1024 * 1024;
/// Opened PRs whose detail and extras are written to disk.
pub const PERSIST: usize = 20;
/// Opening a PR doesn't refetch a part fetched this recently.
pub const OPEN_FRESH: Duration = Duration::from_secs(5);
/// Hover/selection doesn't refetch a part fetched this recently.
pub const PREFETCH_FRESH: Duration = Duration::from_secs(30);
/// A request in flight longer than this is not joined (a new one starts instead).
pub const JOIN_MAX: Duration = Duration::from_secs(30);
/// PRs prefetched at once (three requests each); the rest wait in the queue.
pub const PREFETCH_PRS: usize = 2;
/// Queued prefetches beyond this are dropped, oldest intent first.
pub const PREFETCH_QUEUE: usize = 6;
/// On-disk format; a file with another version is ignored.
pub const FORMAT: u32 = 1;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Policy {
    /// Opening the PR: join a request in flight, skip one fetched in the last few seconds.
    Open,
    /// Intent (hover, selection): join, and skip anything fetched recently.
    Prefetch,
    /// An explicit refresh or a refresh after a write: always a new request.
    Force,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Begin {
    Started(u64),
    /// A request already in flight will deliver it.
    Joined,
    /// The cached value is recent enough.
    Fresh,
}

/// How a response compares with what is cached.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Landed {
    /// No newer response has been kept: apply it to the view (a success, or an error to show).
    pub newest: bool,
    /// Nothing else is in flight for this part.
    pub idle: bool,
}

#[derive(Default, Clone, Debug)]
struct Meta {
    /// When the cached value was fetched; `None` for one read from disk (always stale).
    at: Option<Instant>,
    seq: u64,
    /// Sequence number of the cached value.
    applied: u64,
    inflight: u32,
    /// Start of the newest request in flight.
    since: Option<Instant>,
}

#[derive(Default)]
pub struct Entry {
    pub core: Option<Arc<PrCore>>,
    pub extras: Option<PrExtras>,
    pub detail: Option<PrDetail>,
    meta: [Meta; 3],
    used: u64,
    /// When the PR was last opened (a tick); 0 if only prefetched. Orders what goes to disk.
    opened: u64,
}

/// A cached part: its slot in an [`Entry`].
pub trait Part: Clone {
    const IDX: usize;
    fn slot(e: &mut Entry) -> &mut Option<Self>;
}

impl Part for Arc<PrCore> {
    const IDX: usize = 0;
    fn slot(e: &mut Entry) -> &mut Option<Self> {
        &mut e.core
    }
}

impl Part for PrExtras {
    const IDX: usize = 1;
    fn slot(e: &mut Entry) -> &mut Option<Self> {
        &mut e.extras
    }
}

impl Part for PrDetail {
    const IDX: usize = 2;
    fn slot(e: &mut Entry) -> &mut Option<Self> {
        &mut e.detail
    }
}

#[derive(Default)]
pub struct PrCache {
    entries: HashMap<String, Entry>,
    tick: u64,
    /// URLs waiting to be prefetched, most wanted first.
    pub queue: VecDeque<String>,
    /// URLs being prefetched, with how many of their requests are still out.
    pub prefetching: HashMap<String, u8>,
}

impl PrCache {
    fn bump(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }

    fn entry(&mut self, url: &str) -> &mut Entry {
        let tick = self.bump();
        let e = self.entries.entry(url.to_owned()).or_default();
        e.used = tick;
        e
    }

    pub fn get(&self, url: &str) -> Option<&Entry> {
        self.entries.get(url)
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_opened(&self, url: &str) -> bool {
        self.entries.get(url).is_some_and(|e| e.opened > 0)
    }

    /// Records that the PR was opened (for LRU and for what is written to disk).
    pub fn opened(&mut self, url: &str) {
        let tick = self.bump();
        let e = self.entry(url);
        e.opened = tick;
    }

    /// Whether `policy` would start a request for this part now.
    pub fn wants<T: Part>(&self, url: &str, policy: Policy, now: Instant) -> bool {
        let m = self.entries.get(url).map(|e| e.meta[T::IDX].clone()).unwrap_or_default();
        decide(&m, policy, now) == Begin::Started(0)
    }

    /// Starts (or joins, or skips) a request for one part of `url`.
    pub fn begin<T: Part>(&mut self, url: &str, policy: Policy, now: Instant) -> Begin {
        let e = self.entry(url);
        let m = &mut e.meta[T::IDX];
        match decide(m, policy, now) {
            Begin::Started(_) => {
                m.seq += 1;
                m.inflight += 1;
                m.since = Some(now);
                Begin::Started(m.seq)
            }
            other => other,
        }
    }

    /// Takes in the response to request `seq`; a success is kept if it is the newest yet.
    pub fn land<T: Part>(&mut self, url: &str, seq: u64, r: &Result<T, String>, now: Instant, pinned: Option<&str>) -> Landed {
        let e = self.entry(url);
        let m = &mut e.meta[T::IDX];
        m.inflight = m.inflight.saturating_sub(1);
        if m.inflight == 0 {
            m.since = None;
        }
        let newest = seq > m.applied;
        if let (true, Ok(v)) = (newest, r) {
            m.applied = seq;
            m.at = Some(now);
            *T::slot(e) = Some(v.clone());
        }
        let landed = Landed { newest, idle: e.meta[T::IDX].inflight == 0 };
        self.evict(pinned);
        landed
    }

    /// Whether this part of `url` is in flight.
    #[cfg(test)]
    pub fn busy<T: Part>(&self, url: &str) -> bool {
        self.entries.get(url).is_some_and(|e| e.meta[T::IDX].inflight > 0)
    }

    /// Drops least recently used PRs beyond [`CAPACITY`], then diffs beyond [`DIFF_BUDGET`].
    /// The open PR and anything with a request in flight stay.
    pub fn evict(&mut self, pinned: Option<&str>) {
        let keep = |url: &str, e: &Entry| pinned == Some(url) || e.meta.iter().any(|m| m.inflight > 0);
        let mut order: Vec<(u64, String)> = self.entries.iter().filter(|(u, e)| !keep(u, e)).map(|(u, e)| (e.used, u.clone())).collect();
        order.sort();
        let mut order = order.into_iter();
        while self.entries.len() > CAPACITY {
            let Some((_, url)) = order.next() else { break };
            self.entries.remove(&url);
        }
        let mut bytes: usize = self.entries.values().filter_map(|e| e.core.as_ref()).map(|c| c.diff.len()).sum();
        for (_, url) in order {
            if bytes <= DIFF_BUDGET {
                break;
            }
            if let Some(e) = self.entries.get_mut(&url)
                && let Some(c) = e.core.take()
            {
                bytes -= c.diff.len();
                // Not fresh any more (refetched on open), but later responses still order after it.
                e.meta[0] = Meta { seq: e.meta[0].seq, applied: e.meta[0].applied, ..Default::default() };
            }
        }
    }

    /// Detail and extras of the most recently opened PRs, newest first, for disk.
    pub fn snapshot(&self) -> Vec<DiskPr> {
        let mut opened: Vec<(&String, &Entry)> = self.entries.iter().filter(|(_, e)| e.opened > 0 && (e.extras.is_some() || e.detail.is_some())).collect();
        opened.sort_by_key(|(_, e)| std::cmp::Reverse(e.opened));
        opened.into_iter().take(PERSIST).map(|(url, e)| DiskPr { url: url.clone(), extras: e.extras.clone(), detail: e.detail.clone() }).collect()
    }

    /// Seeds PRs read from disk (newest first). They count as stale; what is already in memory wins.
    pub fn restore(&mut self, prs: Vec<DiskPr>) {
        for p in prs.into_iter().rev() {
            if self.entries.contains_key(&p.url) {
                continue;
            }
            let tick = self.bump();
            let e = self.entries.entry(p.url).or_default();
            (e.used, e.opened) = (tick, tick);
            e.extras = p.extras;
            e.detail = p.detail;
        }
        self.evict(None);
    }

    /// Adds `url` to the prefetch queue (`front` for direct intent) unless it is already going.
    pub fn enqueue(&mut self, url: String, front: bool) {
        if self.prefetching.contains_key(&url) {
            return;
        }
        self.queue.retain(|u| *u != url);
        if front {
            self.queue.push_front(url);
        } else {
            self.queue.push_back(url);
        }
        self.queue.truncate(PREFETCH_QUEUE);
    }
}

fn decide(m: &Meta, policy: Policy, now: Instant) -> Begin {
    let fresh_for = match policy {
        Policy::Force => return Begin::Started(0),
        Policy::Open => OPEN_FRESH,
        Policy::Prefetch => PREFETCH_FRESH,
    };
    if m.inflight > 0 && m.since.is_some_and(|t| now.saturating_duration_since(t) < JOIN_MAX) {
        return Begin::Joined;
    }
    if m.at.is_some_and(|t| now.saturating_duration_since(t) < fresh_for) {
        return Begin::Fresh;
    }
    Begin::Started(0)
}

// ---------------------------------------------------------------------------------------------
// Disk
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiskPr {
    pub url: String,
    pub extras: Option<PrExtras>,
    pub detail: Option<PrDetail>,
}

#[derive(Serialize, Deserialize)]
struct DiskList {
    version: u32,
    prs: Vec<SearchedPr>,
}

#[derive(Serialize, Deserialize)]
struct DiskCache {
    version: u32,
    prs: Vec<DiskPr>,
}

/// What [`save`] writes: the PR list (if loaded) and recently opened PRs.
pub struct Snapshot {
    pub generation: u64,
    pub list: Option<Vec<SearchedPr>>,
    pub prs: Vec<DiskPr>,
}

pub fn list_path(dir: &Path) -> PathBuf {
    dir.join("pr-list.json")
}

pub fn prs_path(dir: &Path) -> PathBuf {
    dir.join("pr-cache.json")
}

/// Reads both files; a missing, unreadable, corrupt or other-version file reads as nothing.
pub fn load(dir: &Path) -> (Option<Vec<SearchedPr>>, Vec<DiskPr>) {
    let read = |p: PathBuf| std::fs::read(p).ok();
    let list = read(list_path(dir)).and_then(|b| serde_json::from_slice::<DiskList>(&b).ok()).filter(|d| d.version == FORMAT).map(|d| d.prs);
    let prs = read(prs_path(dir)).and_then(|b| serde_json::from_slice::<DiskCache>(&b).ok()).filter(|d| d.version == FORMAT).map(|d| d.prs).unwrap_or_default();
    (list, prs)
}

/// Writes a snapshot (call off the UI thread). Saves run one at a time and an older snapshot
/// never replaces a newer one.
pub fn save(dir: &Path, snap: Snapshot) -> std::io::Result<()> {
    static LAST: std::sync::Mutex<Option<HashMap<PathBuf, u64>>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let last = last.get_or_insert_with(HashMap::new).entry(dir.to_owned()).or_insert(0);
    if snap.generation < *last {
        return Ok(());
    }
    *last = snap.generation;
    if let Some(prs) = snap.list {
        write_atomic(&list_path(dir), &serde_json::to_vec(&DiskList { version: FORMAT, prs })?)?;
    }
    write_atomic(&prs_path(dir), &serde_json::to_vec(&DiskCache { version: FORMAT, prs: snap.prs })?)
}

/// Temp file in the same directory, then rename, so a crash never leaves half a file.
/// The open tabs, in strip order, and which one was shown.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedTabs {
    pub tabs: Vec<SavedTab>,
    pub active: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedTab {
    pub url: String,
    pub preview: bool,
}

pub fn tabs_path(dir: &Path) -> PathBuf {
    dir.join("tabs.json")
}

pub fn load_tabs(dir: &Path) -> SavedTabs {
    std::fs::read(tabs_path(dir)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn save_tabs(dir: &Path, tabs: &SavedTabs) -> std::io::Result<()> {
    write_atomic(&tabs_path(dir), &serde_json::to_vec(tabs)?)
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn core(diff_len: usize) -> Arc<PrCore> {
        Arc::new(PrCore { diff: "x".repeat(diff_len), head_sha: "abc".into(), ..Default::default() })
    }

    #[test]
    fn open_joins_inflight_and_skips_fresh() {
        let mut c = PrCache::default();
        let t0 = Instant::now();
        let u = "https://github.com/a/b/pull/1";
        // A hover starts the fetch; opening the PR joins it instead of repeating it.
        let Begin::Started(seq) = c.begin::<PrExtras>(u, Policy::Prefetch, t0) else { panic!() };
        assert_eq!(c.begin::<PrExtras>(u, Policy::Open, t0), Begin::Joined);
        assert_eq!(c.begin::<PrExtras>(u, Policy::Prefetch, t0), Begin::Joined);
        assert!(c.busy::<PrExtras>(u));
        let l = c.land::<PrExtras>(u, seq, &Ok(PrExtras::default()), t0, None);
        assert_eq!(l, Landed { newest: true, idle: true });
        // Just fetched: neither a hover nor an open refetches it.
        let t1 = t0 + Duration::from_secs(2);
        assert_eq!(c.begin::<PrExtras>(u, Policy::Prefetch, t1), Begin::Fresh);
        assert_eq!(c.begin::<PrExtras>(u, Policy::Open, t1), Begin::Fresh);
        assert!(!c.wants::<PrExtras>(u, Policy::Prefetch, t1));
        // A refresh always goes out.
        assert!(matches!(c.begin::<PrExtras>(u, Policy::Force, t1), Begin::Started(_)));
        // Past the windows: open refetches after 5 s, hover after 30 s.
        let mut c = PrCache::default();
        let Begin::Started(s) = c.begin::<PrDetail>(u, Policy::Open, t0) else { panic!() };
        c.land::<PrDetail>(u, s, &Ok(PrDetail::default()), t0, None);
        let t6 = t0 + Duration::from_secs(6);
        assert_eq!(c.begin::<PrDetail>(u, Policy::Prefetch, t6), Begin::Fresh);
        assert!(matches!(c.begin::<PrDetail>(u, Policy::Open, t6), Begin::Started(_)));
    }

    #[test]
    fn stuck_request_is_not_joined_forever() {
        let mut c = PrCache::default();
        let t0 = Instant::now();
        let u = "u";
        assert!(matches!(c.begin::<PrExtras>(u, Policy::Open, t0), Begin::Started(_)));
        assert_eq!(c.begin::<PrExtras>(u, Policy::Open, t0 + Duration::from_secs(5)), Begin::Joined);
        assert!(matches!(c.begin::<PrExtras>(u, Policy::Open, t0 + JOIN_MAX + Duration::from_secs(1)), Begin::Started(_)));
    }

    #[test]
    fn older_response_never_replaces_newer() {
        let mut c = PrCache::default();
        let t = Instant::now();
        let u = "u";
        let Begin::Started(a) = c.begin::<PrDetail>(u, Policy::Force, t) else { panic!() };
        let Begin::Started(b) = c.begin::<PrDetail>(u, Policy::Force, t) else { panic!() };
        let newer = PrDetail { url: "new".into(), ..Default::default() };
        let older = PrDetail { url: "old".into(), ..Default::default() };
        assert_eq!(c.land(u, b, &Ok(newer), t, None), Landed { newest: true, idle: false });
        assert_eq!(c.land(u, a, &Ok(older), t, None), Landed { newest: false, idle: true });
        assert_eq!(c.get(u).unwrap().detail.as_ref().unwrap().url, "new");
    }

    #[test]
    fn errors_are_never_cached() {
        let mut c = PrCache::default();
        let t = Instant::now();
        let Begin::Started(a) = c.begin::<PrExtras>("u", Policy::Open, t) else { panic!() };
        let l = c.land::<PrExtras>("u", a, &Err("boom".into()), t, None);
        assert!(l.newest && l.idle);
        assert!(c.get("u").unwrap().extras.is_none());
        // Not fresh either: the next open tries again.
        assert!(matches!(c.begin::<PrExtras>("u", Policy::Open, t), Begin::Started(_)));
        // A failure after a success keeps the success.
        let mut c = PrCache::default();
        let Begin::Started(a) = c.begin::<PrExtras>("u", Policy::Open, t) else { panic!() };
        c.land::<PrExtras>("u", a, &Ok(PrExtras::default()), t, None);
        let Begin::Started(b) = c.begin::<PrExtras>("u", Policy::Force, t) else { panic!() };
        c.land::<PrExtras>("u", b, &Err("boom".into()), t, None);
        assert!(c.get("u").unwrap().extras.is_some());
    }

    #[test]
    fn lru_is_bounded_and_keeps_open_and_inflight() {
        let mut c = PrCache::default();
        let t = Instant::now();
        let fill = |c: &mut PrCache, u: &str| {
            let Begin::Started(s) = c.begin::<PrExtras>(u, Policy::Open, t) else { panic!() };
            c.land::<PrExtras>(u, s, &Ok(PrExtras::default()), t, Some("open"));
        };
        fill(&mut c, "open");
        // In flight for the whole run.
        assert!(matches!(c.begin::<PrDetail>("busy", Policy::Open, t), Begin::Started(_)));
        for i in 0..CAPACITY * 2 {
            fill(&mut c, &format!("u{i}"));
        }
        assert_eq!(c.len(), CAPACITY);
        assert!(c.get("open").is_some() && c.get("busy").is_some());
        assert!(c.get("u0").is_none());
        assert!(c.get(&format!("u{}", CAPACITY * 2 - 1)).is_some());
        // Using an entry keeps it.
        c.opened("u40");
        for i in 100..120 {
            fill(&mut c, &format!("u{i}"));
        }
        assert!(c.get("u40").is_some());
    }

    #[test]
    fn diffs_are_bounded_by_bytes() {
        let mut c = PrCache::default();
        let t = Instant::now();
        let big = DIFF_BUDGET / 3 + 1;
        for u in ["a", "b", "c", "d"] {
            let Begin::Started(s) = c.begin::<Arc<PrCore>>(u, Policy::Open, t) else { panic!() };
            c.land(u, s, &Ok(core(big)), t, Some("a"));
        }
        let held: Vec<&str> = ["a", "b", "c", "d"].into_iter().filter(|u| c.get(u).is_some_and(|e| e.core.is_some())).collect();
        // The open PR keeps its diff; the oldest others are dropped until under budget.
        assert!(held.contains(&"a") && held.contains(&"d"));
        assert_eq!(held.len(), 2);
        // A dropped diff is refetched on open.
        assert!(matches!(c.begin::<Arc<PrCore>>("b", Policy::Open, t), Begin::Started(_)));
    }

    #[test]
    fn prefetch_queue_dedups_and_is_bounded() {
        let mut c = PrCache::default();
        for i in 0..10 {
            c.enqueue(format!("u{i}"), false);
        }
        assert_eq!(c.queue.len(), PREFETCH_QUEUE);
        c.enqueue("u3".into(), true);
        assert_eq!(c.queue.front().map(String::as_str), Some("u3"));
        assert_eq!(c.queue.iter().filter(|u| *u == "u3").count(), 1);
        c.prefetching.insert("x".into(), 3);
        c.enqueue("x".into(), true);
        assert!(!c.queue.contains(&"x".to_string()));
    }

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("br-cache-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn server_pr() -> Value {
        json!({
            "reviewDecision": "REVIEW_REQUIRED", "number": 42, "headRefOid": "deadbeef", "title": "Fix it", "url": "https://github.com/a/b/pull/42",
            "repository": { "name": "b", "nameWithOwner": "a/b" }, "author": { "login": "octo" }, "createdAt": "2026-01-01T00:00:00Z",
            "isDraft": true, "myReviewState": null, "isAuthor": false, "reviewRequested": true, "additions": 3, "deletions": 1,
            "ciStatus": { "passed": 2, "total": 3, "state": "PENDING" }
        })
    }

    fn server_extras() -> Value {
        json!({
            "comments": [{
                "id": 7, "node_id": "N7", "path": "a.rs", "line": 3, "original_line": 2, "side": "RIGHT", "body": "hm", "html_url": "h",
                "user": { "login": "octo", "avatar_url": "av" }, "created_at": "c", "in_reply_to_id": null,
                "canEdit": true, "isResolved": false, "threadId": "T1"
            }],
            "issueComments": [{ "id": 8, "body": "b", "html_url": "h", "user": { "login": "x", "avatar_url": "" }, "created_at": "c" }],
            "status": {
                "reviewDecision": null, "state": "OPEN", "draft": false, "mergeable": true, "title": "t", "body": "b", "author": "octo",
                "url": "u", "headRef": "feat", "checks": [{ "name": "ci", "status": "completed", "conclusion": "success" }]
            }
        })
    }

    fn server_detail() -> Value {
        json!({
            "url": "https://github.com/a/b/pull/42",
            "actor": { "status": "available", "data": { "id": "U1", "login": "me", "databaseId": 5 }, "message": null },
            "metadata": { "status": "available", "data": {
                "id": "PR1", "number": 42, "url": "u", "title": "t", "body": "b", "author": "octo", "state": "OPEN", "draft": true,
                "viewerDidAuthor": false, "head": { "name": "feat", "sha": "h1" }, "base": { "name": "main", "sha": "b1" }
            }, "message": null },
            "labels": { "status": "available", "data": [{ "name": "bug", "color": "f00" }], "message": null },
            "checks": { "status": "unavailable", "data": null, "message": "rate limited" },
            "reviews": { "status": "available", "data": [{ "id": "R1", "author": "x", "state": "APPROVED", "body": "", "submittedAt": "s" }], "message": null },
            "mergeCapabilities": { "status": "available", "data": {
                "allowedMethods": ["squash"], "mergeable": "MERGEABLE", "mergeStateStatus": "CLEAN", "reviewDecision": "APPROVED",
                "actions": [{ "action": { "kind": "merge", "method": "squash" }, "enabled": true, "reason": null }]
            }, "message": null },
            "stageCapabilities": { "status": "available", "data": { "canSetDraft": true }, "message": null }
        })
    }

    /// What the server sent comes back from disk unchanged: every field name (renames
    /// included) and value survives serialize → deserialize.
    #[test]
    fn persisted_values_round_trip_to_what_the_server_sent() {
        let pr: SearchedPr = serde_json::from_value(server_pr()).unwrap();
        assert_eq!(serde_json::to_value(&pr).unwrap(), server_pr());
        let x: PrExtras = serde_json::from_value(server_extras()).unwrap();
        assert_eq!(serde_json::to_value(&x).unwrap(), server_extras());
        let d: PrDetail = serde_json::from_value(server_detail()).unwrap();
        assert_eq!(serde_json::to_value(&d).unwrap(), server_detail());

        let dir = tmpdir("roundtrip");
        let prs = vec![DiskPr { url: "u1".into(), extras: Some(x), detail: Some(d) }];
        save(&dir, Snapshot { generation: 1, list: Some(vec![pr]), prs }).unwrap();
        let (list, prs) = load(&dir);
        assert_eq!(serde_json::to_value(&list.unwrap()[0]).unwrap(), server_pr());
        assert_eq!(serde_json::to_value(prs[0].extras.as_ref().unwrap()).unwrap(), server_extras());
        assert_eq!(serde_json::to_value(prs[0].detail.as_ref().unwrap()).unwrap(), server_detail());
        // No temp files left behind.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_corrupt_or_old_files_are_ignored() {
        let dir = tmpdir("corrupt");
        let (list, prs) = load(&dir);
        assert!(list.is_none() && prs.is_empty());
        std::fs::write(list_path(&dir), b"{\"version\":1,\"prs\":[{\"tit").unwrap();
        std::fs::write(prs_path(&dir), b"\x00\xffnot json").unwrap();
        let (list, prs) = load(&dir);
        assert!(list.is_none() && prs.is_empty());
        std::fs::write(list_path(&dir), serde_json::to_vec(&json!({ "version": FORMAT + 1, "prs": [server_pr()] })).unwrap()).unwrap();
        std::fs::write(prs_path(&dir), serde_json::to_vec(&json!([1, 2, 3])).unwrap()).unwrap();
        let (list, prs) = load(&dir);
        assert!(list.is_none() && prs.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn older_snapshot_never_overwrites_newer() {
        let dir = tmpdir("gen");
        let pr = |t: &str| SearchedPr { title: t.into(), ..Default::default() };
        save(&dir, Snapshot { generation: 10, list: Some(vec![pr("new")]), prs: vec![] }).unwrap();
        save(&dir, Snapshot { generation: 9, list: Some(vec![pr("old")]), prs: vec![] }).unwrap();
        assert_eq!(load(&dir).0.unwrap()[0].title, "new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_and_restore_keep_recently_opened_order() {
        let mut c = PrCache::default();
        let t = Instant::now();
        for i in 0..(PERSIST + 5) {
            let u = format!("u{i}");
            c.opened(&u);
            let Begin::Started(s) = c.begin::<PrExtras>(&u, Policy::Open, t) else { panic!() };
            c.land::<PrExtras>(&u, s, &Ok(PrExtras::default()), t, None);
        }
        // Prefetched only: not written.
        let Begin::Started(s) = c.begin::<PrExtras>("hover", Policy::Prefetch, t) else { panic!() };
        c.land::<PrExtras>("hover", s, &Ok(PrExtras::default()), t, None);
        let snap = c.snapshot();
        assert_eq!(snap.len(), PERSIST);
        assert_eq!(snap[0].url, format!("u{}", PERSIST + 4));
        assert!(snap.iter().all(|p| p.url != "hover"));
        let mut r = PrCache::default();
        r.restore(snap);
        assert_eq!(r.snapshot()[0].url, format!("u{}", PERSIST + 4));
        // Restored data is shown but stale: opening refetches it.
        assert!(r.get("u24").unwrap().extras.is_some());
        assert!(matches!(r.begin::<PrExtras>("u24", Policy::Open, t), Begin::Started(_)));
    }
}
