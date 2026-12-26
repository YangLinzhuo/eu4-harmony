//! Logs a rate-limited diagnostic warning in `core.log` when an event fires
//! through `CEventManager::TriggerEvent` (`0x6f4f40`) with an abnormally deep
//! or cyclic `CEventScope` (`ROOT` / `FROM` / `PREV`) chain.
//!
//! When a mod's events or `on_action`s recursively chain events (either
//! synchronously or across `CSelectEventOptionCommand`s), `CEventScope::Write`
//! (`0x6f7360`) and `CEventScope::ReadMember` (`0x6f7730`) serialize and
//! deserialize the full `ROOT`/`FROM`/`PREV` chain without a depth bound or
//! cycle check, eventually exhausting memory or overflowing the stack inside
//! `eu4.exe`. In Paradox's `exception.txt` the game frames appear as anonymous
//! `eu4.exe (+ 0)` entries while outer Harmony observer frames remain visible,
//! making the failing event invisible to mod authors.
//!
//! Observing `TriggerEvent` before `immediate` runs and before any command
//! serializes the scope catches runaway chains early and names the exact event
//! ID, numeric ID, target tag/province, and chain depths in `core.log`. Normal
//! events (short acyclic chains below [`WARN_DEPTH`]) read only the scope's
//! three link pointers and take no lock and allocate nothing.
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::{
    campaign::{
        functions::{TRIGGER_EVENT, TRIGGER_EVENT_BYTES},
        scope_fields, Tag,
    },
    Event,
};
use eu4_harmony_core_native::points::Point;
use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;

/// Minimum chain depth on any of `FROM` / `PREV` / `ROOT` that triggers a
/// diagnostic warning. Vanilla and overhaul event chains stay well below this.
const WARN_DEPTH: u32 = 32;
/// Hard bound on pointer-chasing per link kind so even cyclic or deeply nested
/// chains remain strictly O(1) work per `TriggerEvent` call.
const MAX_WALK: u32 = 256;
/// Maximum distinct events tracked between world resets.
const MAX_TRACKED_EVENTS: usize = 256;

/// How a single scope-link chain walk (`ROOT`, `FROM`, or `PREV`) ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChainEnd {
    /// Reached a self-pointer (`next == cur`) or null link within [`MAX_WALK`].
    Terminated,
    /// Reached [`MAX_WALK`] steps and the next link still continued.
    Capped,
    /// Detected a cycle (`next` revisited an earlier node via Floyd's algorithm).
    Cycle,
    /// Stopped because a pointer in the chain could not be read under SEH.
    Unreadable,
}

/// Measured length and termination status of one scope-link chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChainDepth {
    steps: u32,
    end: ChainEnd,
}

impl fmt::Display for ChainDepth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.end {
            ChainEnd::Terminated => write!(f, "={}", self.steps),
            ChainEnd::Capped => write!(f, ">={}", self.steps),
            ChainEnd::Cycle => write!(f, "=cycle({})", self.steps),
            ChainEnd::Unreadable => write!(f, "=unreadable({})", self.steps),
        }
    }
}

/// Measured depths across all three recursive `CEventScope` links.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScopeDepths {
    from: ChainDepth,
    prev: ChainDepth,
    root: ChainDepth,
}

impl ScopeDepths {
    fn max_steps(self) -> u32 {
        self.from.steps.max(self.prev.steps).max(self.root.steps)
    }

    fn has_cycle(self) -> bool {
        matches!(self.from.end, ChainEnd::Cycle) || matches!(self.prev.end, ChainEnd::Cycle) || matches!(self.root.end, ChainEnd::Cycle)
    }

    fn is_unusual(self) -> bool {
        self.has_cycle() || self.max_steps() >= WARN_DEPTH
    }
}

/// Walks a single scope-link chain starting from `start` whose first step is
/// `first_next`, using Floyd's tortoise-and-hare cycle detection capped at
/// `max_walk` steps.
fn walk_chain<F>(start: usize, first_next: usize, max_walk: u32, mut read_next: F) -> ChainDepth
where
    F: FnMut(usize) -> Option<usize>,
{
    if first_next == 0 || first_next == start {
        return ChainDepth { steps: 0, end: ChainEnd::Terminated };
    }
    if max_walk == 0 {
        return ChainDepth { steps: 0, end: ChainEnd::Capped };
    }
    let mut cur = first_next;
    let mut slow = start;
    let mut steps = 1u32;

    while steps < max_walk {
        let Some(next) = read_next(cur) else {
            return ChainDepth { steps, end: ChainEnd::Unreadable };
        };
        if next == 0 || next == cur {
            return ChainDepth { steps, end: ChainEnd::Terminated };
        }
        cur = next;
        steps += 1;
        if steps == 2 {
            // `slow` is still at `start`, whose next pointer was already read.
            slow = first_next;
        } else if steps.is_multiple_of(2) {
            let Some(slow_next) = read_next(slow) else {
                return ChainDepth { steps, end: ChainEnd::Unreadable };
            };
            slow = slow_next;
        }
        if cur == slow {
            return ChainDepth { steps, end: ChainEnd::Cycle };
        }
    }

    match read_next(cur) {
        None => ChainDepth { steps, end: ChainEnd::Unreadable },
        Some(next) if next == 0 || next == cur => ChainDepth { steps, end: ChainEnd::Terminated },
        Some(_) => ChainDepth { steps, end: ChainEnd::Capped },
    }
}

fn read_link(m: &Memory, addr: usize, offset: usize) -> Option<usize> {
    addr.checked_add(offset).and_then(|at| m.ptr(at).ok())
}

/// Measures `FROM`, `PREV`, and `ROOT` chain depths for the `CEventScope` at
/// `scope`. Reads the three contiguous link pointers (`+0x10..+0x28`) in a
/// single SEH call so the common depth-0 case finishes immediately.
fn measure_scope(m: &Memory, scope: usize) -> Option<ScopeDepths> {
    let links_at = scope.checked_add(scope_fields::ROOT)?;
    let mut raw = [0u8; 24];
    m.read_into(links_at, &mut raw).ok()?;
    let first_root = usize::from_le_bytes(raw[0..8].try_into().ok()?);
    let first_from = usize::from_le_bytes(raw[8..16].try_into().ok()?);
    let first_prev = usize::from_le_bytes(raw[16..24].try_into().ok()?);

    let from = walk_chain(scope, first_from, MAX_WALK, |addr| read_link(m, addr, scope_fields::FROM));
    let prev = walk_chain(scope, first_prev, MAX_WALK, |addr| read_link(m, addr, scope_fields::PREV));
    let root = walk_chain(scope, first_root, MAX_WALK, |addr| read_link(m, addr, scope_fields::ROOT));
    Some(ScopeDepths { from, prev, root })
}

/// Target label extracted from a `CEventScope` (country tag or province ID).
#[derive(Clone, Debug, PartialEq, Eq)]
enum ScopeTarget {
    Country([u8; 3]),
    Province(i32),
    None,
}

impl fmt::Display for ScopeTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Country(bytes) => {
                let s = std::str::from_utf8(&bytes).unwrap_or("???");
                f.write_str(s)
            }
            Self::Province(id) => write!(f, "province {id}"),
            Self::None => f.write_str("---"),
        }
    }
}

/// Parses a raw EU4 `CCountryTag` (`u64`) into its three ASCII letters when
/// its validity byte (bit 56) is set.
fn parse_tag(raw: u64) -> Option<[u8; 3]> {
    let tag = Tag(raw);
    if !tag.valid() {
        return None;
    }
    let letters = tag.letters();
    if letters.iter().all(|b| b.is_ascii_graphic()) {
        Some(letters)
    } else {
        None
    }
}

/// Selects the target label matching `0x6f5070` (`override` tag when byte
/// `+0x4b` is nonzero, else primary tag at `+0x2c`, else province at `+0x28`).
fn resolve_target(primary_tag: u64, override_tag: u64, override_valid: u8, province: i32) -> ScopeTarget {
    let raw = if override_valid != 0 { override_tag } else { primary_tag };
    if let Some(tag) = parse_tag(raw) {
        ScopeTarget::Country(tag)
    } else if province > 0 {
        ScopeTarget::Province(province)
    } else {
        ScopeTarget::None
    }
}

fn read_scope_target(m: &Memory, scope: usize) -> ScopeTarget {
    let override_valid = scope.checked_add(scope_fields::OVERRIDE_VALID).and_then(|at| m.u8(at).ok()).unwrap_or(0);
    let primary_tag = scope.checked_add(scope_fields::TAG).and_then(|at| m.u64(at).ok()).unwrap_or(0);
    let override_tag = scope.checked_add(scope_fields::OVERRIDE_TAG).and_then(|at| m.u64(at).ok()).unwrap_or(0);
    let province = scope.checked_add(scope_fields::PROVINCE).and_then(|at| m.i32(at).ok()).unwrap_or(0);
    resolve_target(primary_tag, override_tag, override_valid, province)
}

fn read_event_name(m: &Memory, event: Event) -> String {
    match event.name().key(m).ok() {
        Some(name) if !name.is_empty() => name,
        _ => "<unknown>".to_string(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LoggedMilestone {
    last_depth: u32,
    logged_cycle: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LogDecision {
    Log,
    Suppress,
    LogCapReached,
}

/// Rate-limits warnings per event numeric ID using doubling depth milestones
/// (`32`, `64`, `128`, `256`) and immediate cycle reporting, bounded to
/// [`MAX_TRACKED_EVENTS`] distinct events per session.
struct LogTracker {
    seen: HashMap<u32, LoggedMilestone>,
    cap_logged: bool,
}

impl LogTracker {
    fn new() -> Self {
        Self { seen: HashMap::new(), cap_logged: false }
    }

    fn check(&mut self, event_number: u32, depths: ScopeDepths) -> LogDecision {
        if !depths.is_unusual() {
            return LogDecision::Suppress;
        }
        let max_steps = depths.max_steps();
        let has_cycle = depths.has_cycle();

        if let Some(entry) = self.seen.get_mut(&event_number) {
            if has_cycle && !entry.logged_cycle {
                entry.logged_cycle = true;
                entry.last_depth = entry.last_depth.max(max_steps);
                return LogDecision::Log;
            }
            let next_milestone = entry.last_depth.max(WARN_DEPTH).saturating_mul(2);
            if max_steps >= next_milestone {
                entry.last_depth = max_steps;
                return LogDecision::Log;
            }
            return LogDecision::Suppress;
        }

        if self.seen.len() >= MAX_TRACKED_EVENTS {
            if !self.cap_logged {
                self.cap_logged = true;
                return LogDecision::LogCapReached;
            }
            return LogDecision::Suppress;
        }

        self.seen.insert(event_number, LoggedMilestone { last_depth: max_steps, logged_cycle: has_cycle });
        LogDecision::Log
    }
}

static TRACKER: Mutex<Option<LogTracker>> = Mutex::new(None);

fn record_and_log(m: &Memory, event: Event, scope_addr: usize, depths: ScopeDepths) {
    let event_number = event.number(m).unwrap_or(0);
    let decision = {
        let mut guard = TRACKER.lock().unwrap_or_else(|e| e.into_inner());
        guard.get_or_insert_with(LogTracker::new).check(event_number, depths)
    };
    match decision {
        LogDecision::Suppress => {}
        LogDecision::LogCapReached => {
            log!("repair: event scope depth tracker reached {MAX_TRACKED_EVENTS} distinct events; suppressing further new event warnings until world reset");
        }
        LogDecision::Log => {
            let name = read_event_name(m, event);
            let target = read_scope_target(m, scope_addr);
            let kind = if depths.has_cycle() && depths.max_steps() < WARN_DEPTH { "cyclic" } else { "deep" };
            log!(
                "repair: {kind} event scope on event \"{name}\" (#{event_number}) for {target}: from{}, prev{}, root{}",
                depths.from,
                depths.prev,
                depths.root
            );
        }
    }
}

fn before_trigger_event(call: &mut Call) {
    let Some(event) = Event::from_addr(call.arg(1)) else {
        return;
    };
    let scope_addr = call.arg(2);
    if scope_addr == 0 {
        return;
    }
    let m = call.memory();
    let Some(depths) = measure_scope(&m, scope_addr) else {
        return;
    };
    if depths.is_unusual() {
        record_and_log(&m, event, scope_addr, depths);
    }
}

fn on_world_reset(_m: &Memory, _world: usize) {
    let mut guard = TRACKER.lock().unwrap_or_else(|e| e.into_inner());
    *guard = None;
}

pub(super) const REPAIR: super::Repair = super::Repair { points, world_reset: Some(on_world_reset), ..super::Repair::NONE };

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::observe(TRIGGER_EVENT, TRIGGER_EVENT_BYTES, "trigger event scope depth", 3, Some(before_trigger_event), None),
        Point::keep(0x6f4fa9usize, "44 8b 4e 14", "event numeric id").uses(&[Event::NUMBER]),
        Point::keep(
            0x6f5070usize,
            "49 8d 47 2c 49 8d 5f 44 45 38 6f 4b 48 0f 44 d8 48 8b 1b 48 89 5c 24 78 48 8b c3 48 c1 e8 38 84 c0 75 1e 49 63 47 28",
            "event scope country tag and province",
        )
        .uses(&[scope_fields::TAG, scope_fields::OVERRIDE_TAG, scope_fields::OVERRIDE_VALID, scope_fields::PROVINCE]),
        Point::keep(0x6f7609usize, "48 8b 5e 10 48 3b de 74 19 ba 98 2d 00 00", "event scope root link").uses(&[scope_fields::ROOT]),
        Point::keep(0x6f762busize, "48 8b 5e 18 48 3b de 74 19 ba 92 29 00 00", "event scope from link").uses(&[scope_fields::FROM]),
        Point::keep(0x6f764dusize, "48 8b 5e 20 48 3b de 74 19 ba 99 2d 00 00", "event scope prev link").uses(&[scope_fields::PREV]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCOPE_SIZE: usize = 0xd0;

    fn make_tag(s: &[u8; 3]) -> u64 {
        u64::from_le_bytes([s[0], s[1], s[2], 0, 1, 0, 0, 1])
    }

    fn write_usize(buf: &mut [u8], offset: usize, value: usize) {
        buf[offset..offset + std::mem::size_of::<usize>()].copy_from_slice(&value.to_le_bytes());
    }

    fn write_u64(buf: &mut [u8], offset: usize, value: u64) {
        buf[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn write_i32(buf: &mut [u8], offset: usize, value: i32) {
        buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn chain_from_edges(edges: &[usize]) -> ChainDepth {
        walk_chain(0, edges[0], MAX_WALK, |addr| edges.get(addr).copied())
    }

    #[test]
    fn walk_chain_handles_self_null_zero_cap_and_linear_chains() {
        // Self-loop at start (standard EU4 unset link).
        assert_eq!(walk_chain(100, 100, MAX_WALK, |_| unreachable!()), ChainDepth { steps: 0, end: ChainEnd::Terminated });
        // Null link at start.
        assert_eq!(walk_chain(100, 0, MAX_WALK, |_| unreachable!()), ChainDepth { steps: 0, end: ChainEnd::Terminated });
        // Zero cap on non-trivial link returns Capped immediately.
        assert_eq!(walk_chain(100, 200, 0, |_| unreachable!()), ChainDepth { steps: 0, end: ChainEnd::Capped });
        // Mid-chain null terminator: 1 -> 2 -> 0.
        assert_eq!(walk_chain(1, 2, MAX_WALK, |a| Some(if a == 2 { 0 } else { unreachable!() })), ChainDepth { steps: 1, end: ChainEnd::Terminated });
        // Linear chain of length 5 ending in self-loop: 1 -> 2 -> 3 -> 4 -> 5 -> 6 -> 6.
        // Also confirms `start` (1) is never re-read when `slow` advances at step 2.
        let mut links: HashMap<usize, usize> = HashMap::new();
        for i in 2usize..=5 {
            links.insert(i, i + 1);
        }
        links.insert(6, 6);
        assert_eq!(walk_chain(1, 2, MAX_WALK, |a| links.get(&a).copied()), ChainDepth { steps: 5, end: ChainEnd::Terminated });
    }

    #[test]
    fn walk_chain_caps_deep_acyclic_chains_at_max_walk() {
        // Exactly MAX_WALK steps terminating at node MAX_WALK + 1.
        let exact = walk_chain(1, 2, MAX_WALK, |a| Some(if a <= MAX_WALK as usize { a + 1 } else { a }));
        assert_eq!(exact, ChainDepth { steps: MAX_WALK, end: ChainEnd::Terminated });

        // Longer than MAX_WALK steps.
        let deeper = walk_chain(1, 2, MAX_WALK, |a| Some(a + 1));
        assert_eq!(deeper, ChainDepth { steps: MAX_WALK, end: ChainEnd::Capped });

        // Unreadable right at the MAX_WALK boundary.
        let bad_at_cap = walk_chain(1, 2, MAX_WALK, |a| (a <= MAX_WALK as usize).then_some(a + 1));
        assert_eq!(bad_at_cap, ChainDepth { steps: MAX_WALK, end: ChainEnd::Unreadable });
    }

    #[test]
    fn walk_chain_detects_cycles_and_unreadable_pointers() {
        // 2-node cycle: 1 -> 2 -> 1.
        let two_cycle = walk_chain(1, 2, MAX_WALK, |a| Some(if a == 1 { 2 } else { 1 }));
        assert_eq!(two_cycle.end, ChainEnd::Cycle);
        assert!(two_cycle.steps <= 4);

        // Rho-shaped cycle: 1 -> 2 -> 3 -> 4 -> 2.
        let rho = walk_chain(1, 2, MAX_WALK, |a| {
            Some(match a {
                1 => 2,
                2 => 3,
                3 => 4,
                _ => 2,
            })
        });
        assert_eq!(rho.end, ChainEnd::Cycle);

        // Unreadable pointer at steps == 1.
        let bad_first = walk_chain(1, 2, MAX_WALK, |_| None);
        assert_eq!(bad_first, ChainDepth { steps: 1, end: ChainEnd::Unreadable });

        // Unreadable pointer after 2 valid steps.
        let bad = chain_from_edges(&[1, 2]);
        assert_eq!(bad, ChainDepth { steps: 2, end: ChainEnd::Unreadable });
    }

    #[test]
    fn chain_depth_formats_all_end_variants() {
        assert_eq!(ChainDepth { steps: 32, end: ChainEnd::Terminated }.to_string(), "=32");
        assert_eq!(ChainDepth { steps: 256, end: ChainEnd::Capped }.to_string(), ">=256");
        assert_eq!(ChainDepth { steps: 3, end: ChainEnd::Cycle }.to_string(), "=cycle(3)");
        assert_eq!(ChainDepth { steps: 2, end: ChainEnd::Unreadable }.to_string(), "=unreadable(2)");
    }

    #[test]
    fn scope_target_prefers_override_then_primary_then_province() {
        let fra = make_tag(b"FRA");
        let skl = make_tag(b"SKL");
        let empty = 0x002d_2d2d_u64; // byte 7 == 0
        let control_tag = u64::from_le_bytes([b'A', 0x00, b'B', 0, 1, 0, 0, 1]);

        assert_eq!(resolve_target(fra, skl, 1, 183).to_string(), "SKL");
        assert_eq!(resolve_target(fra, skl, 0, 183).to_string(), "FRA");
        // When override_valid != 0 and override tag is invalid, 0x6f5070 falls back to province, not primary tag.
        assert_eq!(resolve_target(fra, empty, 1, 183).to_string(), "province 183");
        assert_eq!(resolve_target(empty, empty, 0, 183).to_string(), "province 183");
        assert_eq!(resolve_target(control_tag, empty, 0, 0).to_string(), "---");
        assert_eq!(resolve_target(empty, empty, 0, -1).to_string(), "---");
        assert_eq!(resolve_target(empty, empty, 0, 0).to_string(), "---");
    }

    #[test]
    fn measure_scope_and_read_target_work_on_synthetic_memory_scopes() {
        let m = Memory { base: 0 };
        let mut nodes = vec![[0u8; SCOPE_SIZE]; 4];
        let addrs: Vec<usize> = nodes.iter().map(|n| n.as_ptr() as usize).collect();

        // Build a 3-step FROM chain (0 -> 1 -> 2 -> 3 -> 3), 1-step ROOT (0 -> 3 -> 3),
        // and self-loop PREV on node 0.
        for (i, node) in nodes.iter_mut().enumerate() {
            let self_addr = addrs[i];
            let next_from = if i + 1 < addrs.len() { addrs[i + 1] } else { self_addr };
            write_usize(node, scope_fields::ROOT, addrs[3]);
            write_usize(node, scope_fields::FROM, next_from);
            write_usize(node, scope_fields::PREV, self_addr);
        }
        write_u64(&mut nodes[0], scope_fields::TAG, make_tag(b"FRA"));
        write_u64(&mut nodes[0], scope_fields::OVERRIDE_TAG, make_tag(b"SKL"));
        nodes[0][scope_fields::OVERRIDE_VALID] = 1;
        write_i32(&mut nodes[0], scope_fields::PROVINCE, 183);

        let depths = measure_scope(&m, addrs[0]).expect("synthetic scope must be readable");
        assert_eq!(depths.from, ChainDepth { steps: 3, end: ChainEnd::Terminated });
        assert_eq!(depths.prev, ChainDepth { steps: 0, end: ChainEnd::Terminated });
        assert_eq!(depths.root, ChainDepth { steps: 1, end: ChainEnd::Terminated });
        assert_eq!(read_scope_target(&m, addrs[0]).to_string(), "SKL");

        // Corrupt a link with usize::MAX - 4: must not overflow/panic and must report Unreadable.
        write_usize(&mut nodes[2], scope_fields::FROM, usize::MAX - 4);
        let corrupted = measure_scope(&m, addrs[0]).expect("head scope still readable");
        assert_eq!(corrupted.from, ChainDepth { steps: 3, end: ChainEnd::Unreadable });

        // Overflowing head address returns None cleanly.
        assert!(measure_scope(&m, usize::MAX - 4).is_none());
    }

    #[test]
    fn tracker_rate_limits_with_doubling_milestones_cycles_and_reset() {
        let mut tracker = LogTracker::new();
        let depth = |from: u32, end: ChainEnd| ScopeDepths {
            from: ChainDepth { steps: from, end },
            prev: ChainDepth { steps: 0, end: ChainEnd::Terminated },
            root: ChainDepth { steps: 1, end: ChainEnd::Terminated },
        };

        // Below threshold: suppressed.
        assert_eq!(tracker.check(10, depth(31, ChainEnd::Terminated)), LogDecision::Suppress);
        // First hit at threshold: logged.
        assert_eq!(tracker.check(10, depth(32, ChainEnd::Terminated)), LogDecision::Log);
        // Small increments before doubling: suppressed.
        assert_eq!(tracker.check(10, depth(33, ChainEnd::Terminated)), LogDecision::Suppress);
        assert_eq!(tracker.check(10, depth(63, ChainEnd::Terminated)), LogDecision::Suppress);
        // Doubled milestone: logged.
        assert_eq!(tracker.check(10, depth(64, ChainEnd::Terminated)), LogDecision::Log);
        assert_eq!(tracker.check(10, depth(127, ChainEnd::Terminated)), LogDecision::Suppress);
        assert_eq!(tracker.check(10, depth(128, ChainEnd::Terminated)), LogDecision::Log);
        // Cycle reported immediately once even if depth is lower.
        assert_eq!(tracker.check(10, depth(3, ChainEnd::Cycle)), LogDecision::Log);
        assert_eq!(tracker.check(10, depth(3, ChainEnd::Cycle)), LogDecision::Suppress);

        // Shallow cycle first, then later depth 32 (suppressed until 64) and 64 (logged).
        assert_eq!(tracker.check(20, depth(3, ChainEnd::Cycle)), LogDecision::Log);
        assert_eq!(tracker.check(20, depth(32, ChainEnd::Terminated)), LogDecision::Suppress);
        assert_eq!(tracker.check(20, depth(64, ChainEnd::Terminated)), LogDecision::Log);

        // Fresh tracker (as after world reset) allows fresh reporting in the next session.
        let mut next_session = LogTracker::new();
        assert_eq!(next_session.check(10, depth(32, ChainEnd::Terminated)), LogDecision::Log);
    }

    #[test]
    fn tracker_caps_distinct_events_and_keeps_milestones_for_tracked_ones() {
        let mut tracker = LogTracker::new();
        let depth = |from: u32| ScopeDepths {
            from: ChainDepth { steps: from, end: ChainEnd::Terminated },
            prev: ChainDepth { steps: 0, end: ChainEnd::Terminated },
            root: ChainDepth { steps: 0, end: ChainEnd::Terminated },
        };
        for id in 0..MAX_TRACKED_EVENTS as u32 {
            assert_eq!(tracker.check(id, depth(WARN_DEPTH)), LogDecision::Log);
        }
        assert_eq!(tracker.check(9999, depth(WARN_DEPTH)), LogDecision::LogCapReached);
        assert_eq!(tracker.check(10000, depth(WARN_DEPTH)), LogDecision::Suppress);
        // Already-tracked events continue reporting doubling milestones past the cap.
        assert_eq!(tracker.check(0, depth(WARN_DEPTH * 2)), LogDecision::Log);
    }
}
