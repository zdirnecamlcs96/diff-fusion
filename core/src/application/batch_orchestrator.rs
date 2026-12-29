//! The batch orchestrator: collect → link → decide → apply →
//! confirm over many records, with the same per-record rules as
//! [`crate::application::orchestrator::Orchestrator`]. Mirrors
//! `sdk/typescript/src/application/batchOrchestrator.ts`.
//!
//! A run holds the lease for its entity type and fences every
//! store write with it (`spec/tla/BatchLease.tla`). Every decision is
//! committed before either vendor is written; a write that fails afterwards
//! stays pending and the next run confirms or retries it
//! (`spec/tla/SyncCycle.tla`). Creates follow `spec/tla/CreateLink.tla`.
//!
//! Unresolved conflicts block the record (`BlockEntity`) and are counted in
//! `escalated`; they are not written to an escalation queue. A blocked
//! record is looked at again on every later `ChangedSince` run until its
//! conflict is gone (`spec/tla/BlockedRecord.tla`).

use crate::application::decide::{DecideInput, decide};
use crate::application::orchestrator::{echo_check, new_pending, payload_for, same, same_content};
use crate::application::policy::{MergeContext, PolicyDocument, PolicyMap};
use crate::domain::compare::json_equal;
use crate::domain::error::SyncError;
use crate::domain::idempotency::idempotency_key;
use crate::ports::ancestor::{
    AncestorKey, AncestorStore, AncestorStoreError, CasEntry, Checkpoint, Fence, Link, LinkEntry,
    LinkStatus, Pending, SyncState,
};
use crate::ports::batch_system::{BatchSystemPort, Cursor, FetchedRecord, UpsertItem};
use crate::ports::system::{ExternalRef, UpsertOutcome, UpsertPayload};
use async_trait::async_trait;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// What a run looks at: the changes since the stored cursors, or a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchInput {
    ChangedSince,
    Ids(Vec<String>),
}

/// What to do when a linked record is deleted on one side.
/// In every case its link becomes a `Deleted` tombstone and it is never
/// re-created. `Propagate` also deletes it on the other side
/// ([`BatchSystemPort::delete_many`]); `Escalate` counts it in `escalated`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeletePolicy {
    Propagate,
    Ignore,
    #[default]
    Escalate,
}

/// Retries for `RateLimited` and transient errors.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RetryPolicy {
    pub attempts: u32,
    pub base_ms: u64,
    pub cap_ms: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self { attempts: 3, base_ms: 500, cap_ms: 30_000 }
    }
}

/// Requests per second and burst size for one system.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RateLimit {
    pub requests_per_second: f64,
    pub burst: f64,
}

/// The time source the batch orchestrator and the rate limiter share.
#[async_trait]
pub trait BatchClock: Send + Sync {
    fn now_ms(&self) -> u64;
    async fn sleep(&self, ms: u64);
}

/// Wall clock. `sleep` blocks the thread: the library has no async
/// runtime. Under an async runtime, supply a clock that uses its sleep.
pub struct SystemClock;

#[async_trait]
impl BatchClock for SystemClock {
    fn now_ms(&self) -> u64 {
        crate::application::orchestrator::now_ms()
    }
    async fn sleep(&self, ms: u64) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

/// `RateLimiter` port: called before every request to a
/// system.
#[async_trait]
pub trait RateLimiter: Send + Sync {
    async fn acquire(&self, system: &str, cost: u32);
}

/// One token bucket per system with a configured limit; other systems are
/// not limited. A request takes its tokens at once (the balance may go
/// negative) and then waits until the balance is back to zero.
pub struct TokenBucketRateLimiter {
    limits: HashMap<String, RateLimit>,
    clock: Arc<dyn BatchClock>,
    /// system -> (tokens, at_ms)
    buckets: Mutex<HashMap<String, (f64, u64)>>,
}

impl TokenBucketRateLimiter {
    pub fn new(limits: HashMap<String, RateLimit>, clock: Arc<dyn BatchClock>) -> Self {
        Self { limits, clock, buckets: Mutex::new(HashMap::new()) }
    }
}

#[async_trait]
impl RateLimiter for TokenBucketRateLimiter {
    async fn acquire(&self, system: &str, cost: u32) {
        let Some(limit) = self.limits.get(system) else { return };
        let wait = {
            let now = self.clock.now_ms();
            let mut buckets = self.buckets.lock().expect("poisoned");
            let (tokens, at) = buckets.entry(system.to_string()).or_insert((limit.burst, now));
            let refill = now.saturating_sub(*at) as f64 * limit.requests_per_second / 1000.0;
            *tokens = (*tokens + refill).min(limit.burst) - f64::from(cost);
            *at = now;
            if *tokens < 0.0 { (-*tokens * 1000.0 / limit.requests_per_second).ceil() as u64 } else { 0 }
        };
        if wait > 0 {
            self.clock.sleep(wait).await;
        }
    }
}

/// `Held`: another runner holds the lease; the run did nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseOutcome {
    Acquired,
    Held,
}

/// Requests a run sent to each side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ApiCalls {
    pub a: u64,
    pub b: u64,
}

/// What one run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchReport {
    pub lease: LeaseOutcome,
    pub seen: usize,
    pub noop: usize,
    pub synced: usize,
    pub escalated: usize,
    /// Records left pending or not synced; the next run retries them.
    pub failed: Vec<String>,
    pub api_calls: ApiCalls,
    pub duration_ms: u64,
}

type DependsOn = Box<dyn Fn(&str, &str, &Value) -> Vec<AncestorKey> + Send + Sync>;
type Hook = Box<dyn Fn() -> Result<(), SyncError> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    A,
    B,
}

const SIDES: [Side; 2] = [Side::A, Side::B];
const DECIDE_CHUNK: usize = 1000;

impl Side {
    fn other(self) -> Side {
        match self {
            Side::A => Side::B,
            Side::B => Side::A,
        }
    }
    fn i(self) -> usize {
        self as usize
    }
    fn pending_create(self) -> LinkStatus {
        match self {
            Side::A => LinkStatus::PendingCreateA,
            Side::B => LinkStatus::PendingCreateB,
        }
    }
}

/// Per-run state shared by the helpers.
struct RunCx<'a> {
    calls: [AtomicU64; 2],
    limiter: Option<&'a dyn RateLimiter>,
    lease: String,
    token: u64,
}

#[derive(Default)]
struct Counts {
    seen: usize,
    noop: usize,
    synced: usize,
    escalated: usize,
    failed: Vec<String>,
}

struct Committed {
    cid: String,
    key: AncestorKey,
    expected_seq: Option<u64>,
    next: SyncState,
    views: [FetchedRecord; 2],
    push: [Option<Pending>; 2],
    idle: bool,
}

struct Create {
    cid: String,
    i: usize,
    to: Side,
    source: FetchedRecord,
    parents: Vec<AncestorKey>,
}

#[derive(Default)]
struct Created {
    synced: usize,
    failed: Vec<String>,
    links: Vec<LinkEntry>,
    states: Vec<CasEntry>,
}

pub struct BatchOrchestrator<A, B> {
    side_a: A,
    side_b: B,
    store: Arc<dyn AncestorStore>,
    policies: PolicyMap,
    clock: Arc<dyn BatchClock>,
    random: Box<dyn Fn() -> f64 + Send + Sync>,
    rate_limits: Option<HashMap<String, RateLimit>>,
    limiter: Option<Arc<dyn RateLimiter>>,
    retry: RetryPolicy,
    lease_ttl_ms: u64,
    delete_policy: DeletePolicy,
    depends_on: Option<DependsOn>,
    after_commit: Option<Hook>,
}

impl<A: BatchSystemPort, B: BatchSystemPort> BatchOrchestrator<A, B> {
    pub fn new(side_a: A, side_b: B, store: Arc<dyn AncestorStore>, policies: PolicyDocument) -> Self {
        Self {
            side_a,
            side_b,
            store,
            policies: policies.build(),
            clock: Arc::new(SystemClock),
            random: Box::new(default_random),
            rate_limits: None,
            limiter: None,
            retry: RetryPolicy::default(),
            lease_ttl_ms: 60_000,
            delete_policy: DeletePolicy::default(),
            depends_on: None,
            after_commit: None,
        }
    }

    pub fn with_clock(mut self, clock: Arc<dyn BatchClock>) -> Self {
        self.clock = clock;
        self
    }

    /// Jitter source in [0, 1).
    pub fn with_random(mut self, f: impl Fn() -> f64 + Send + Sync + 'static) -> Self {
        self.random = Box::new(f);
        self
    }

    /// Token buckets per system type; ignored when a rate limiter is set.
    pub fn with_rate_limits(mut self, limits: HashMap<String, RateLimit>) -> Self {
        self.rate_limits = Some(limits);
        self
    }

    pub fn with_rate_limiter(mut self, limiter: Arc<dyn RateLimiter>) -> Self {
        self.limiter = Some(limiter);
        self
    }

    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    pub fn with_lease_ttl_ms(mut self, ms: u64) -> Self {
        self.lease_ttl_ms = ms;
        self
    }

    pub fn with_delete_policy(mut self, policy: DeletePolicy) -> Self {
        self.delete_policy = policy;
        self
    }

    /// Records that must exist on the target side before this one is
    /// created there.
    pub fn with_depends_on(
        mut self,
        f: impl Fn(&str, &str, &Value) -> Vec<AncestorKey> + Send + Sync + 'static,
    ) -> Self {
        self.depends_on = Some(Box::new(f));
        self
    }

    /// Test hook run after the decisions are committed; an error ends the
    /// run there (a crash between decide and apply).
    pub fn with_after_commit(mut self, f: impl Fn() -> Result<(), SyncError> + Send + Sync + 'static) -> Self {
        self.after_commit = Some(Box::new(f));
        self
    }

    pub async fn run_batch(&self, et: &str, input: BatchInput) -> Result<BatchReport, SyncError> {
        let start = self.clock.now_ms();
        let bucket = match (&self.limiter, &self.rate_limits) {
            (None, Some(limits)) => Some(TokenBucketRateLimiter::new(limits.clone(), self.clock.clone())),
            _ => None,
        };
        let limiter = self.limiter.as_deref().or(bucket.as_ref().map(|b| b as &dyn RateLimiter));
        let lease = format!("batch:{et}");

        // TLA+: Acquire (BatchLease). No lease, no reads and no writes.
        let token = self.store.acquire_lease(&lease, self.lease_ttl_ms, self.clock.now_ms()).map_err(store_err)?;
        let cx = RunCx {
            calls: [AtomicU64::new(0), AtomicU64::new(0)],
            limiter,
            lease: lease.clone(),
            token: token.unwrap_or(0),
        };
        let (lease_outcome, counts) = match token {
            None => (LeaseOutcome::Held, Counts::default()),
            Some(token) => {
                let result = self.run(&cx, et, input).await;
                // TLA+: Release (BatchLease)
                let released = self.store.release_lease(&lease, token).map_err(store_err);
                let counts = result?;
                released?;
                (LeaseOutcome::Acquired, counts)
            }
        };
        Ok(BatchReport {
            lease: lease_outcome,
            seen: counts.seen,
            noop: counts.noop,
            synced: counts.synced,
            escalated: counts.escalated,
            failed: counts.failed,
            api_calls: ApiCalls {
                a: cx.calls[0].load(Ordering::Relaxed),
                b: cx.calls[1].load(Ordering::Relaxed),
            },
            duration_ms: self.clock.now_ms().saturating_sub(start),
        })
    }

    async fn run(&self, cx: &RunCx<'_>, et: &str, input: BatchInput) -> Result<Counts, SyncError> {
        let checkpoint_name = format!("batch:{et}");
        let mut failed = BTreeSet::new();
        let mut retry_next = BTreeSet::new();

        // ---- 1. Collect ----
        let mut views: [HashMap<String, FetchedRecord>; 2] = Default::default();
        // Records a side reported deleted, or does not have.
        let mut gone: [HashSet<String>; 2] = Default::default();
        let (ids, cursors): (Vec<String>, Option<[Option<Cursor>; 2]>) = match input {
            BatchInput::ChangedSince => {
                let cp = self.store.get_checkpoint(&checkpoint_name).map_err(store_err)?.unwrap_or_default();
                let ca = self.list_all(cx, et, Side::A, cp.a, &mut views[0], &mut gone[0]).await?;
                let cb = self.list_all(cx, et, Side::B, cp.b, &mut views[1], &mut gone[1]).await?;
                let mut ids: BTreeSet<String> = BTreeSet::new();
                for s in 0..2 {
                    ids.extend(views[s].keys().cloned());
                    ids.extend(gone[s].iter().cloned());
                }
                ids.extend(cp.retry);
                (ids.into_iter().collect(), Some([ca, cb]))
            }
            BatchInput::Ids(list) => (list.into_iter().collect::<BTreeSet<_>>().into_iter().collect(), None),
        };
        // TLA+: ReadA / ReadB, for records the listing did not return.
        for s in SIDES {
            let (v, g) = (&mut views[s.i()], &mut gone[s.i()]);
            failed.extend(self.fetch_missing(cx, et, s, &ids, v, g).await);
        }
        self.renew(cx)?;
        let keys: Vec<AncestorKey> = ids.iter().map(|c| AncestorKey::new(et, c.clone())).collect();
        let links = self.store.get_links(&keys).map_err(store_err)?;

        let mut counts = Counts { seen: ids.len(), ..Counts::default() };
        // ---- 2. Link ----
        let mut link_writes: BTreeMap<String, LinkEntry> = BTreeMap::new();
        let set_link = |writes: &mut BTreeMap<String, LinkEntry>, i: usize, a_id, b_id, status| {
            let seq = links[i].as_ref().map(|l| l.seq);
            writes.insert(
                ids[i].clone(),
                LinkEntry {
                    key: keys[i].clone(),
                    expected_seq: seq,
                    link: Link { a_id, b_id, status, seq: seq.unwrap_or(0) + 1 },
                },
            );
        };
        let mut creates: Vec<Create> = Vec::new();
        let mut deletes: Vec<(usize, FetchedRecord, Side)> = Vec::new();
        let mut committed: Vec<Committed> = Vec::new();
        let ctx = MergeContext::new(self.side_a.system_type(), self.side_b.system_type());
        let first_ctx = MergeContext { first_sync: true, ..ctx.clone() };
        let now_ms = self.clock.now_ms();
        // At most DECIDE_CHUNK unchanged records are copied at a time.
        for start in (0..ids.len()).step_by(DECIDE_CHUNK) {
            // TLA+: ReadState. Read after the listing, because the listing
            // decides which states to read. SyncCycle_StateLast shows this is
            // unsafe if another cycle commits in between; the lease rules that
            // out: only the lease holder commits states of this entity type.
            let end = ids.len().min(start + DECIDE_CHUNK);
            let stored = self.store.get_many(&keys[start..end]).map_err(store_err)?;
            let mut work: Vec<(usize, SyncState, [FetchedRecord; 2])> = Vec::new();
            for (i, cid) in ids.iter().enumerate().skip(start).take(DECIDE_CHUNK) {
                if failed.contains(cid) {
                    continue;
                }
                let link = links[i].as_ref();
                let (va, vb) = (views[0].remove(cid), views[1].remove(cid));
                if link.is_some_and(|l| l.status == LinkStatus::Deleted) || (va.is_none() && vb.is_none()) {
                    // A tombstone is never re-created; a record gone from both
                    // sides is done.
                    if let Some(l) = link.filter(|l| l.status != LinkStatus::Deleted) {
                        set_link(&mut link_writes, i, l.a_id.clone(), l.b_id.clone(), LinkStatus::Deleted);
                    }
                    counts.noop += 1;
                    continue;
                }
                let (va, vb) = match (va, vb) {
                    (Some(va), Some(vb)) => (va, vb),
                    (va, vb) => {
                        let (s, source) = match (va, vb) {
                            (Some(v), _) => (Side::A, v),
                            (_, Some(v)) => (Side::B, v),
                            _ => unreachable!("handled above"),
                        };
                        let known = link.is_some_and(|l| l.status == LinkStatus::Linked)
                            || (link.is_none() && stored[i - start].is_some());
                        if known {
                            deletes.push((i, source, s));
                        } else {
                            let to = s.other();
                            if link.map(|l| l.status) != Some(to.pending_create()) {
                                // Record the create before
                                // calling the vendor.
                                let id = Some(source.ext_ref.external_id.clone());
                                let (a_id, b_id) = if s == Side::A { (id, None) } else { (None, id) };
                                set_link(&mut link_writes, i, a_id, b_id, to.pending_create());
                            }
                            let parents = self.depends_on.as_ref().map_or_else(Vec::new, |f| f(et, cid, &source.canonical));
                            creates.push(Create { cid: cid.clone(), i, to, source, parents });
                        }
                        continue;
                    }
                };
                if link.map(|l| l.status) != Some(LinkStatus::Linked) {
                    // Found on both sides (or a create that landed): link it.
                    let (a_id, b_id) = (Some(va.ext_ref.external_id.clone()), Some(vb.ext_ref.external_id.clone()));
                    set_link(&mut link_writes, i, a_id, b_id, LinkStatus::Linked);
                }
                // TLA+: EchoCheck
                let mut state = stored[i - start].clone().unwrap_or_else(|| SyncState::new(va.canonical.clone(), now_ms));
                for (s, v) in [(Side::A, &va), (Side::B, &vb)] {
                    let (base, holds, pending) = match s {
                        Side::A => (&mut state.base_a, &mut state.holds_agreed_a, &mut state.pending_a),
                        Side::B => (&mut state.base_b, &mut state.holds_agreed_b, &mut state.pending_b),
                    };
                    for _ in 0..pending.len() {
                        self.request(cx, s).await; // one was_applied call each
                    }
                    let agreed = state.agreed.clone();
                    echo_check(self.port(s), et, cid, &v.canonical, &v.ext_ref, &agreed, base, holds, pending).await?;
                }
                work.push((i, state, [va, vb]));
            }

            // ---- 3. Decide ----
            for (i, state, v) in work {
                let cid = &ids[i];
                let old = stored[i - start].as_ref();
                let input = DecideInput {
                    canonical_id: cid.clone(),
                    agreed: state.agreed.clone(),
                    base_a: state.base_a.clone(),
                    a: v[0].canonical.clone(),
                    base_b: state.base_b.clone(),
                    b: v[1].canonical.clone(),
                };
                let out = decide(&input, &self.policies, if old.is_none() { &first_ctx } else { &ctx });
                let Some(merged) = out.agreed_new else {
                    counts.escalated += 1;
                    retry_next.insert(cid.clone());
                    continue;
                };
                // TLA+: CommitDecision. Same rule as Orchestrator::run_cycle_at.
                let holds = |view: &Value, base: &Value, held: bool| {
                    same(view, &merged) || (json_equal(&merged, &state.agreed) && same(view, base) && held)
                };
                let holds_a = holds(&v[0].canonical, &state.base_a, state.holds_agreed_a);
                let holds_b = holds(&v[1].canonical, &state.base_b, state.holds_agreed_b);
                let mut next = state.clone();
                next.holds_agreed_a = holds_a;
                next.holds_agreed_b = holds_b;
                next.agreed = merged.clone();
                next.base_a = v[0].canonical.clone();
                next.base_b = v[1].canonical.clone();
                next.version_a = v[0].ext_ref.version.clone();
                next.version_b = v[1].ext_ref.version.clone();
                let push = [
                    (!holds_a).then(|| new_pending(&self.side_a, cid, &merged, &v[0].ext_ref)),
                    (!holds_b).then(|| new_pending(&self.side_b, cid, &merged, &v[1].ext_ref)),
                ];
                if let Some(p) = &push[0] {
                    next.pending_a.push(p.clone());
                }
                if let Some(p) = &push[1] {
                    next.pending_b.push(p.clone());
                }
                if old.is_some_and(|old| same_content(old, &next)) {
                    counts.noop += 1;
                    continue;
                }
                // A record with no state gets one even when idle, so later runs
                // diff against what both sides held. A newly linked record
                // counts as synced.
                let idle = old.is_none()
                    && out.changelog.changes.is_empty()
                    && next.is_settled()
                    && !link_writes.contains_key(cid);
                if idle {
                    counts.noop += 1;
                }
                next.seq = old.map_or(0, |o| o.seq) + 1;
                next.updated_at_ms = now_ms;
                committed.push(Committed {
                    cid: cid.clone(),
                    key: keys[i].clone(),
                    expected_seq: old.map(|o| o.seq),
                    next,
                    views: v,
                    push,
                    idle,
                });
            }
        }

        // Compare-and-swap on seq, fenced by the lease: links first, then
        // the decisions. A record that loses a CAS is dropped from this run
        // and retried by the next.
        self.renew(cx)?;
        let mut lost: HashSet<String> = HashSet::new();
        let link_entries: Vec<LinkEntry> = link_writes.into_values().collect();
        let cids: Vec<String> = link_entries.iter().map(|e| e.key.canonical_id.clone()).collect();
        let results = self.store.compare_and_put_links(link_entries, &self.fence(cx)).map_err(store_err)?;
        for (cid, r) in cids.into_iter().zip(results) {
            if r.is_err() {
                retry_next.insert(cid.clone());
                lost.insert(cid);
            }
        }
        let to_commit: Vec<Committed> = committed.into_iter().filter(|c| !lost.contains(&c.cid)).collect();
        let entries =
            to_commit.iter().map(|c| CasEntry { key: c.key.clone(), expected_seq: c.expected_seq, state: c.next.clone() }).collect();
        let results = self.store.compare_and_put_many(entries, Some(&self.fence(cx))).map_err(store_err)?;
        let mut live = Vec::new();
        for (c, r) in to_commit.into_iter().zip(results) {
            if r.is_ok() {
                live.push(c);
            } else {
                retry_next.insert(c.cid);
            }
        }
        if let Some(hook) = &self.after_commit {
            hook()?;
        }

        // ---- 4. Apply. TLA+: PushA / PushB ----
        self.renew(cx)?;
        let mut outcomes: [HashMap<String, UpsertOutcome>; 2] = Default::default();
        for s in SIDES {
            let todo: Vec<&Committed> = live.iter().filter(|c| c.push[s.i()].is_some()).collect();
            let port = self.port(s);
            let items: Vec<UpsertItem> = todo
                .iter()
                .map(|c| {
                    let p = c.push[s.i()].as_ref().expect("filtered");
                    UpsertItem {
                        canonical_id: c.cid.clone(),
                        payload: payload_for(port, &c.views[s.i()].canonical, &p.value),
                        expect_version: p.expect_version.clone(),
                        idempotency_key: p.idempotency_key,
                    }
                })
                .collect();
            let results = self
                .chunked(cx, s, &items, |chunk| async move { port.upsert_many(et, &chunk).await }, retryable)
                .await;
            for (c, r) in todo.iter().zip(results) {
                if let Ok(out) = r {
                    outcomes[s.i()].insert(c.cid.clone(), out);
                }
            }
        }

        // ---- 5. Confirm. TLA+: Confirm ----
        let mut confirms = Vec::new();
        for c in live {
            let committed_seq = c.next.seq;
            let mut done = c.next;
            let (mut ok, mut any) = (true, false);
            for s in SIDES {
                let Some(p) = &c.push[s.i()] else { continue };
                let Some(out) = outcomes[s.i()].get(&c.cid) else {
                    ok = false;
                    continue;
                };
                any = true;
                let saved = out.confirmed.clone().unwrap_or_else(|| self.port(s).normalize(&p.value));
                let (base, holds, pending) = match s {
                    Side::A => (&mut done.base_a, &mut done.holds_agreed_a, &mut done.pending_a),
                    Side::B => (&mut done.base_b, &mut done.holds_agreed_b, &mut done.pending_b),
                };
                *base = saved;
                *holds = true;
                pending.retain(|q| q.idempotency_key != p.idempotency_key);
            }
            if ok {
                counts.synced += usize::from(!c.idle);
            } else {
                failed.insert(c.cid.clone());
            }
            if any {
                done.seq += 1;
                confirms.push(CasEntry { key: c.key.clone(), expected_seq: Some(committed_seq), state: done });
            }
        }
        self.renew(cx)?;
        // A lost CAS here means another writer moved first; the next run's
        // echo check confirms the write through its idempotency key.
        self.store.compare_and_put_many(confirms, Some(&self.fence(cx))).map_err(store_err)?;

        // ---- Deletes. Propagate deletes first and tombstones
        // after, so a failed delete is found again by the next run. ----
        let tombstone = |i: usize| {
            let l = links[i].as_ref();
            LinkEntry {
                key: keys[i].clone(),
                expected_seq: l.map(|l| l.seq),
                link: Link {
                    a_id: l.and_then(|l| l.a_id.clone()),
                    b_id: l.and_then(|l| l.b_id.clone()),
                    status: LinkStatus::Deleted,
                    seq: l.map_or(0, |l| l.seq) + 1,
                },
            }
        };
        let mut tombstones = Vec::new();
        match self.delete_policy {
            DeletePolicy::Propagate => {
                for s in SIDES {
                    let todo: Vec<&(usize, FetchedRecord, Side)> = deletes.iter().filter(|d| d.2 == s).collect();
                    if todo.is_empty() {
                        continue;
                    }
                    let refs: Vec<ExternalRef> = todo.iter().map(|d| d.1.ext_ref.clone()).collect();
                    let port = self.port(s);
                    let results =
                        self.chunked(cx, s, &refs, |chunk| async move { port.delete_many(et, &chunk).await }, retryable).await;
                    for (d, r) in todo.iter().zip(results) {
                        if r.is_ok() {
                            tombstones.push(tombstone(d.0));
                            counts.synced += 1;
                        } else {
                            failed.insert(ids[d.0].clone());
                        }
                    }
                }
            }
            policy => {
                for d in &deletes {
                    tombstones.push(tombstone(d.0));
                    if policy == DeletePolicy::Escalate {
                        counts.escalated += 1;
                    } else {
                        counts.noop += 1;
                    }
                }
            }
        }

        // ---- Creates, parents before children ----
        let creates: Vec<Create> = creates.into_iter().filter(|c| !lost.contains(&c.cid)).collect();
        let created = self.run_creates(cx, et, creates, &links).await?;
        counts.synced += created.synced;
        failed.extend(created.failed);
        self.renew(cx)?;
        tombstones.extend(created.links);
        self.store.compare_and_put_links(tombstones, &self.fence(cx)).map_err(store_err)?;
        self.store.compare_and_put_many(created.states, Some(&self.fence(cx))).map_err(store_err)?;

        // ---- 6. Advance cursors, after the decisions are committed.
        // Records still pending are retried next run. ----
        if let Some([a, b]) = cursors {
            retry_next.extend(failed.iter().cloned());
            let checkpoint = Checkpoint { a, b, retry: retry_next.into_iter().collect() };
            self.store.put_checkpoint(&checkpoint_name, &checkpoint, &self.fence(cx)).map_err(store_err)?;
        }
        counts.failed = failed.into_iter().collect();
        Ok(counts)
    }

    /// Create records in waves: each wave holds the creates whose parents
    /// are all `Linked`. A create is retried only on `RateLimited` (it was
    /// not applied); after a timeout the next run's lookup finds the record
    /// if it landed, so no duplicate is made.
    async fn run_creates(
        &self,
        cx: &RunCx<'_>,
        et: &str,
        creates: Vec<Create>,
        links: &[Option<Link>],
    ) -> Result<Created, SyncError> {
        let parent_keys: Vec<AncestorKey> = creates.iter().flat_map(|c| c.parents.clone()).collect();
        let parent_links = self.store.get_links(&parent_keys).map_err(store_err)?;
        let mut status: HashMap<AncestorKey, Option<LinkStatus>> =
            parent_keys.into_iter().zip(parent_links.into_iter().map(|l| l.map(|l| l.status))).collect();
        let mut out = Created::default();
        let now_ms = self.clock.now_ms();
        let mut waiting = creates;
        loop {
            let (ready, rest): (Vec<Create>, Vec<Create>) = waiting
                .into_iter()
                .partition(|c| c.parents.iter().all(|k| status.get(k).copied().flatten() == Some(LinkStatus::Linked)));
            waiting = rest;
            if ready.is_empty() {
                break;
            }
            for to in SIDES {
                let todo: Vec<&Create> = ready.iter().filter(|c| c.to == to).collect();
                let port = self.port(to);
                let items: Vec<UpsertItem> = todo
                    .iter()
                    .map(|c| UpsertItem {
                        canonical_id: c.cid.clone(),
                        payload: UpsertPayload::Full(c.source.canonical.clone()),
                        expect_version: None,
                        idempotency_key: idempotency_key(&c.cid, port.system_type(), "create", None, &c.source.canonical),
                    })
                    .collect();
                let results = self
                    .chunked(cx, to, &items, |chunk| async move { port.upsert_many(et, &chunk).await }, |e| {
                        matches!(e, SyncError::RateLimited { .. })
                    })
                    .await;
                for (c, r) in todo.into_iter().zip(results) {
                    let Ok(made) = r else {
                        out.failed.push(c.cid.clone());
                        continue;
                    };
                    let key = AncestorKey::new(et, c.cid.clone());
                    let saved = made.confirmed.clone().unwrap_or_else(|| port.normalize(&c.source.canonical));
                    let mut state = SyncState::new(c.source.canonical.clone(), now_ms);
                    let source_id = c.source.ext_ref.external_id.clone();
                    let made_id = made.ext_ref.external_id.clone();
                    let (a_id, b_id) = match to {
                        Side::A => {
                            state.base_a = saved;
                            state.version_a = made.ext_ref.version.clone();
                            state.version_b = c.source.ext_ref.version.clone();
                            (made_id, source_id)
                        }
                        Side::B => {
                            state.base_b = saved;
                            state.version_a = c.source.ext_ref.version.clone();
                            state.version_b = made.ext_ref.version.clone();
                            (source_id, made_id)
                        }
                    };
                    state.seq = 1;
                    // The PendingCreate row this run wrote (prev + 1), or the
                    // one a previous run left (prev).
                    let prev = links[c.i].as_ref().map_or(0, |l| l.seq);
                    let pending_seq = if links[c.i].as_ref().map(|l| l.status) == Some(to.pending_create()) {
                        prev
                    } else {
                        prev + 1
                    };
                    out.links.push(LinkEntry {
                        key: key.clone(),
                        expected_seq: Some(pending_seq),
                        link: Link { a_id: Some(a_id), b_id: Some(b_id), status: LinkStatus::Linked, seq: pending_seq + 1 },
                    });
                    out.states.push(CasEntry { key: key.clone(), expected_seq: None, state });
                    status.insert(key, Some(LinkStatus::Linked));
                    out.synced += 1;
                }
            }
        }
        out.failed.extend(waiting.into_iter().map(|c| c.cid));
        Ok(out)
    }

    fn port(&self, s: Side) -> &dyn BatchSystemPort {
        match s {
            Side::A => &self.side_a,
            Side::B => &self.side_b,
        }
    }

    fn fence(&self, cx: &RunCx<'_>) -> Fence {
        Fence { name: cx.lease.clone(), token: cx.token, now_ms: self.clock.now_ms() }
    }

    fn renew(&self, cx: &RunCx<'_>) -> Result<(), SyncError> {
        if self.store.renew_lease(&cx.lease, cx.token, self.lease_ttl_ms, self.clock.now_ms()).map_err(store_err)? {
            Ok(())
        } else {
            Err(store_err(AncestorStoreError::LeaseLost(cx.lease.clone())))
        }
    }

    /// Rate-limit and count one request.
    async fn request(&self, cx: &RunCx<'_>, s: Side) {
        if let Some(l) = cx.limiter {
            l.acquire(self.port(s).system_type(), 1).await;
        }
        cx.calls[s.i()].fetch_add(1, Ordering::Relaxed);
    }

    /// Page through a side's changes; returns the resume cursor.
    async fn list_all(
        &self,
        cx: &RunCx<'_>,
        et: &str,
        s: Side,
        from: Option<Cursor>,
        into: &mut HashMap<String, FetchedRecord>,
        gone: &mut HashSet<String>,
    ) -> Result<Option<Cursor>, SyncError> {
        let port = self.port(s);
        let mut cursor = from;
        let mut attempt = 0;
        loop {
            self.request(cx, s).await;
            let page = match port.list_changed_since(et, cursor.as_ref(), port.max_batch_size()).await {
                Ok(page) => page,
                Err(e) if retryable(&e) && attempt + 1 < self.retry.attempts => {
                    self.clock.sleep(self.delay_ms(attempt, &e)).await;
                    attempt += 1;
                    continue;
                }
                Err(e) => return Err(e),
            };
            attempt = 0;
            for r in page.items {
                let Some(cid) = r.canonical_id.clone() else { continue };
                if r.deleted {
                    into.remove(&cid);
                    gone.insert(cid);
                } else {
                    gone.remove(&cid);
                    into.insert(cid, r);
                }
            }
            cursor = page.next_cursor.or(cursor);
            if !page.has_more {
                return Ok(cursor);
            }
        }
    }

    /// Read `ids` that are in neither `into` nor `gone` on side `s`; adds
    /// the ones the side does not have to `gone`. Returns those that failed.
    async fn fetch_missing(
        &self,
        cx: &RunCx<'_>,
        et: &str,
        s: Side,
        ids: &[String],
        into: &mut HashMap<String, FetchedRecord>,
        gone: &mut HashSet<String>,
    ) -> Vec<String> {
        let port = self.port(s);
        let missing: Vec<String> = ids.iter().filter(|id| !into.contains_key(*id) && !gone.contains(*id)).cloned().collect();
        let refs = self
            .chunked(cx, s, &missing, |chunk| async move { port.find_many_by_canonical_id(et, &chunk).await }, retryable)
            .await;
        let mut found: Vec<(String, ExternalRef)> = Vec::new();
        let mut failed = Vec::new();
        for (cid, r) in missing.into_iter().zip(refs) {
            match r {
                Err(_) => failed.push(cid),
                Ok(Some(r)) => found.push((cid, r)),
                Ok(None) => {
                    gone.insert(cid);
                }
            }
        }
        let refs: Vec<ExternalRef> = found.iter().map(|(_, r)| r.clone()).collect();
        let fetched =
            self.chunked(cx, s, &refs, |chunk| async move { port.fetch_many(et, &chunk).await }, retryable).await;
        for ((cid, _), r) in found.into_iter().zip(fetched) {
            match r {
                Ok(rec) => {
                    into.insert(cid, rec);
                }
                Err(_) => failed.push(cid),
            }
        }
        failed
    }

    /// Split `inputs` into `max_batch_size` chunks and retry items that
    /// failed with an error `retry_on` accepts. Results are
    /// positional.
    // Known limit: chunks run one at a time (the TS orchestrator runs 4 per
    // side); add bounded concurrency when a real Rust adapter needs it.
    async fn chunked<I, T, F, Fut>(
        &self,
        cx: &RunCx<'_>,
        s: Side,
        inputs: &[I],
        call: F,
        retry_on: fn(&SyncError) -> bool,
    ) -> Vec<Result<T, SyncError>>
    where
        I: Clone,
        F: Fn(Vec<I>) -> Fut,
        Fut: Future<Output = Vec<Result<T, SyncError>>>,
    {
        let size = self.port(s).max_batch_size().max(1);
        let mut out: Vec<Option<Result<T, SyncError>>> = (0..inputs.len()).map(|_| None).collect();
        for start in (0..inputs.len()).step_by(size) {
            let mut todo: Vec<usize> = (start..(start + size).min(inputs.len())).collect();
            let mut attempt = 0;
            while !todo.is_empty() {
                self.request(cx, s).await;
                let results = call(todo.iter().map(|&k| inputs[k].clone()).collect()).await;
                let mut again = Vec::new();
                let mut wait = 0;
                for (k, r) in todo.iter().copied().zip(results) {
                    if let Err(e) = &r
                        && retry_on(e)
                        && attempt + 1 < self.retry.attempts
                    {
                        again.push(k);
                        wait = wait.max(self.delay_ms(attempt, e));
                    }
                    out[k] = Some(r);
                }
                if !again.is_empty() {
                    self.clock.sleep(wait).await;
                }
                todo = again;
                attempt += 1;
            }
        }
        out.into_iter()
            .map(|r| r.unwrap_or_else(|| Err(SyncError::transient("the adapter returned too few results"))))
            .collect()
    }

    /// Exponential backoff with jitter; at least the vendor's retry-after.
    fn delay_ms(&self, attempt: u32, e: &SyncError) -> u64 {
        let backoff = self.retry.cap_ms.min(self.retry.base_ms.saturating_mul(1 << attempt.min(30))) as f64;
        let jittered = (backoff / 2.0 + (self.random)() * backoff / 2.0).round() as u64;
        match e {
            SyncError::RateLimited { retry_after_ms: Some(ms) } => jittered.max(*ms),
            _ => jittered,
        }
    }
}

fn retryable(e: &SyncError) -> bool {
    matches!(e, SyncError::Transient(_) | SyncError::RateLimited { .. })
}

fn store_err(e: AncestorStoreError) -> SyncError {
    SyncError::transient(e.to_string())
}

/// Jitter without a `rand` dependency: the clock's sub-second nanos.
fn default_random() -> f64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    f64::from(nanos) / 1e9
}
