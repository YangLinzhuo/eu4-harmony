//! The crossings (GLOSSARY): where the simulation thread changes what the OS
//! main thread's concurrent L1/prepared drawing reads and cannot wait for the
//! next full frame's preparation (what can is [`super::deferred`]). Each is
//! caught where the game's code enters it, some at the bottom whatever path
//! led there (a scene of the renderer's begun, a mesh object let go that is
//! not deferred): in a day the simulation thread takes the presentation lock
//! there, and the prepared frame is marked changed so L1 drawing holds back
//! until the next full update finishes what the crossing began.
use super::sim::SimCrossing;
use super::{drawing_on, on_sim_work, sim_holds, GATE};
use eu4_harmony_core_base::{called_by_game, current_thread_role, ThreadRole};
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::objects::{Renderer, TextureManager};
use eu4_harmony_core_native::points::Point;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

/// Per-crossing counters aggregated over a logging window or dev session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CrossingStat {
    into: usize,
    times: u64,
    held_us: u64,
    /// Hits that occurred while a different crossing was already holding back
    /// L1 presentation, so their hold-back duration was attributed to that
    /// earlier crossing.
    masked: u64,
}

impl CrossingStat {
    fn rva(&self, base: usize) -> usize {
        self.into.wrapping_sub(base)
    }

    fn format(&self, base: usize) -> String {
        let rva = self.rva(base);
        let held_ms = self.held_us as f64 / 1000.0;
        if self.masked > 0 {
            format!("{rva:#x} {}x {held_ms:.0} ms ({} masked)", self.times, self.masked)
        } else {
            format!("{rva:#x} {}x {held_ms:.0} ms", self.times)
        }
    }
}

/// Summary drained from [`CrossingsTracker`] for the periodic drawing log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CrossingsLog {
    pub(super) taken: u64,
    /// Top 3 crossings by total hold-back duration (tie-broken by frequency,
    /// then RVA).
    pub(super) held_longest: String,
    /// Remaining crossings omitted from `held_longest` (when more than 3
    /// distinct crossings fired in the window), sorted by frequency descending
    /// so masked high-frequency crossings never disappear behind the top-3
    /// hold-back cutoff.
    pub(super) other_by_count: String,
}

fn add_stat(list: &mut Vec<CrossingStat>, into: usize, times: u64, held_us: u64, masked: u64) {
    match list.iter_mut().find(|c| c.into == into) {
        Some(c) => {
            c.times += times;
            c.held_us += held_us;
            c.masked += masked;
        }
        None => list.push(CrossingStat { into, times, held_us, masked }),
    }
}

fn format_by_frequency(stats: &mut [CrossingStat], base: usize) -> String {
    stats.sort_by_key(|c| (std::cmp::Reverse(c.times), std::cmp::Reverse(c.held_us), c.rva(base)));
    stats.iter().map(|c| c.format(base)).collect::<Vec<_>>().join(", ")
}

/// Tracks crossings that invalidate the prepared frame until the next update
/// and aggregates crossing counts, hold-back durations, and masked hits for
/// the log.
struct CrossingsTracker {
    changed: AtomicBool,
    held_back_by: Mutex<Option<(usize, Instant)>>,
    taken: AtomicU64,
    by_crossing: Mutex<Vec<CrossingStat>>,
    #[cfg(feature = "dev")]
    seen_for_dev: Mutex<Vec<CrossingStat>>,
}

impl CrossingsTracker {
    const fn new() -> Self {
        Self {
            changed: AtomicBool::new(false),
            held_back_by: Mutex::new(None),
            taken: AtomicU64::new(0),
            by_crossing: Mutex::new(Vec::new()),
            #[cfg(feature = "dev")]
            seen_for_dev: Mutex::new(Vec::new()),
        }
    }

    fn record_crossing(&self, into: usize, now: Instant, took_lock: bool) {
        let masked = if !self.changed.swap(true, Ordering::AcqRel) {
            *self.held_back_by.lock().unwrap_or_else(|e| e.into_inner()) = Some((into, now));
            0
        } else {
            let holder = self.held_back_by.lock().unwrap_or_else(|e| e.into_inner()).map(|(h, _)| h);
            u64::from(holder.is_some_and(|h| h != into))
        };
        self.count(into, 1, 0, masked);
        if took_lock {
            self.taken.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Runs a simulation-thread crossing through [`super::sim::TwoThreadGate`],
    /// taking the presentation lock and recording hold-back while simulation
    /// concurrency is active.
    fn record_sim_crossing(&self, drawing_on: bool, on_sim: bool, into: usize, now: Instant, gate: &super::sim::TwoThreadGate) -> bool {
        if !on_sim || !drawing_on {
            return false;
        }
        let took = match gate.sim_cross_presentation() {
            SimCrossing::Acquired => true,
            SimCrossing::AlreadyHeld => false,
            SimCrossing::NotInJob => return false,
        };
        self.record_crossing(into, now, took);
        true
    }

    /// Runs a simulation-thread renderer call: skips work when simulation
    /// already holds the presentation lock, and otherwise records a crossing.
    fn renderer_call(&self, drawing_on: bool, on_sim: bool, into: usize, now: Instant, gate: &super::sim::TwoThreadGate) -> bool {
        if !on_sim || !drawing_on || gate.sim_holds_presentation() {
            return false;
        }
        self.record_sim_crossing(drawing_on, on_sim, into, now, gate)
    }

    fn record_lock_order(&self, into: usize, took_lock: bool) {
        self.count(into, 1, 0, 0);
        if took_lock {
            self.taken.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn holding_back(&self) -> Option<usize> {
        self.changed.load(Ordering::Acquire).then(|| self.held_back_by.lock().unwrap_or_else(|e| e.into_inner()).map_or(0, |(into, _)| into))
    }

    fn frame_prepared(&self, now: Instant) {
        self.changed.store(false, Ordering::Release);
        let held = self.held_back_by.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some((into, at)) = held {
            self.count(into, 0, now.saturating_duration_since(at).as_micros() as u64, 0);
        }
    }

    fn clear(&self) {
        self.changed.store(false, Ordering::Release);
        self.held_back_by.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    fn count(&self, into: usize, times: u64, held_us: u64, masked: u64) {
        let mut by = self.by_crossing.lock().unwrap_or_else(|e| e.into_inner());
        add_stat(&mut by, into, times, held_us, masked);
        #[cfg(feature = "dev")]
        if (times > 0 || held_us > 0 || masked > 0) && LOG_RENDERER_FALLBACKS.load(Ordering::Acquire) {
            let mut seen = self.seen_for_dev.lock().unwrap_or_else(|e| e.into_inner());
            add_stat(&mut seen, into, times, held_us, masked);
        }
    }

    #[cfg(feature = "dev")]
    fn take_seen_for_dev(&self, base: usize) -> String {
        let mut seen = std::mem::take(&mut *self.seen_for_dev.lock().unwrap_or_else(|e| e.into_inner()));
        format_by_frequency(&mut seen, base)
    }

    fn logged(&self, base: usize) -> CrossingsLog {
        let mut by = std::mem::take(&mut *self.by_crossing.lock().unwrap_or_else(|e| e.into_inner()));
        by.sort_by_key(|c| (std::cmp::Reverse(c.held_us), std::cmp::Reverse(c.times), c.rva(base)));
        let split = by.len().min(3);
        let held_longest = by[..split].iter().map(|c| c.format(base)).collect::<Vec<_>>().join(", ");
        let other_by_count = if by.len() > split { format_by_frequency(&mut by[split..], base) } else { String::new() };
        CrossingsLog { taken: self.taken.swap(0, Ordering::Relaxed), held_longest, other_by_count }
    }
}

/// Lock-free fixed-capacity set of game locks taken by the drawing thread,
/// consulted without taking a Rust mutex inside `EnterCriticalSection` or
/// `AcquireSRWLockExclusive`.
struct LockOrder<const N: usize> {
    locks: [AtomicUsize; N],
    known: AtomicUsize,
    overflow_logged: AtomicBool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LockAction {
    None,
    #[cfg(feature = "dev")]
    Learned,
    WarnOverflow,
    TakePresentationFirst,
}

impl<const N: usize> LockOrder<N> {
    const fn new() -> Self {
        Self { locks: [const { AtomicUsize::new(0) }; N], known: AtomicUsize::new(0), overflow_logged: AtomicBool::new(false) }
    }

    /// Retains only locks whose addresses fall inside `[start, end)` (e.g.
    /// static globals in the game image) or appear in `persistent` (long-lived
    /// heap-allocated critical sections such as the texture manager lock),
    /// seeding any non-zero `persistent` lock that was not yet recorded.
    /// Must be called only when the drawing thread is idle and cannot append.
    fn retain_range(&self, start: usize, end: usize, persistent: &[usize]) {
        let count = self.known.load(Ordering::Acquire).min(N);
        let mut kept = 0usize;
        for i in 0..count {
            let addr = self.locks[i].load(Ordering::Relaxed);
            if (addr >= start && addr < end) || persistent.contains(&addr) {
                self.locks[kept].store(addr, Ordering::Relaxed);
                kept += 1;
            }
        }
        for &addr in persistent {
            if addr != 0 && kept < N && !self.locks[..kept].iter().any(|l| l.load(Ordering::Relaxed) == addr) {
                self.locks[kept].store(addr, Ordering::Relaxed);
                kept += 1;
            }
        }
        self.known.store(kept, Ordering::Release);
        self.overflow_logged.store(false, Ordering::Relaxed);
    }

    fn observe(&self, lock: usize, on_drawing: bool, on_main_unheld: bool) -> LockAction {
        if !on_drawing && !on_main_unheld {
            return LockAction::None;
        }
        let count = self.known.load(Ordering::Acquire).min(N);
        let known = self.locks[..count].iter().any(|l| l.load(Ordering::Relaxed) == lock);
        if on_drawing {
            if !known && count < N {
                self.locks[count].store(lock, Ordering::Relaxed);
                self.known.store(count + 1, Ordering::Release);
                #[cfg(feature = "dev")]
                return LockAction::Learned;
            } else if !known && !self.overflow_logged.swap(true, Ordering::Relaxed) {
                return LockAction::WarnOverflow;
            }
            LockAction::None
        } else if known {
            LockAction::TakePresentationFirst
        } else {
            LockAction::None
        }
    }
}

/// The static MSVC UCRT `__acrt_lock_table` (`0x233cd30..0x233cf60`, 14
/// `CRITICAL_SECTION` slots of `0x28` bytes each), initialized in
/// `__acrt_initialize_locks` (`0x1a5f44c`) and entered/left through
/// `__acrt_lock` (`0x1a5f494`) / `__acrt_unlock` (`0x1a5f4e8`). All 29 callers
/// in `eu4.exe` live inside CRT internals (`0x1a472d0..0x1a742a0`: heap,
/// signal, locale, mbcp, time, lowio, stdio, env, atexit) — none ever reaches
/// EU4 graphics, the renderer table, or any Harmony crossing while the
/// simulation thread is running. Notably, slot 4 (`0x233cdd0`) is the
/// `_Lockit(0)` locale/facet lock and slot 6 (`0x233ce20`) is
/// `__acrt_time_lock` (taken by `_localtime64` during timestamped log writes).
/// Because every slot is a strict leaf lock that can never nest a
/// presentation-lock acquisition, the entire table is exempt from `LOCK_ORDER`
/// (docs/game/interface/stream-locks.md).
const UCRT_LOCKS_START: usize = 0x233cd30;
const UCRT_LOCK_STRIDE: usize = 0x28;
const UCRT_LOCK_COUNT: usize = 14;
const UCRT_LOCKS_END: usize = UCRT_LOCKS_START + UCRT_LOCK_STRIDE * UCRT_LOCK_COUNT;
/// Slot 4 of the UCRT lock table (`0x233cdd0`), also entered directly via
/// `0x1a5f504` (`0x1a0c750`, `_Lockit(0)` ctor) and left via `0x1a5f520`
/// (`0x1a0c7c8`, `_Lockit(0)` dtor).
const STREAM_LOCALE_LOCK: usize = 0x233cdd0;
/// SDL2's static table of open `SDL_AudioDevice*` slots (`0x2334b10`, 16
/// entries, indexed by `SDL_LockAudioDevice_REAL` at `0x1741cb0`), and the
/// `mixer_lock` (`LPCRITICAL_SECTION`) offset (`+0xf0`) locked by
/// `0x1741490` -> `SDL_LockMutex` (`0x1755a30`) -> `EnterCriticalSection`.
/// Both main-thread drawing (`0x8183b0` -> `0x6e7a50` -> `0x6e84c0` ->
/// `0x16a7d00`) and simulation audio playback lock this mutex solely to
/// mutate audio slot arrays/floats; it never nests a renderer or crossing call
/// and is therefore a strict leaf lock exempt from `LOCK_ORDER`.
const SDL_AUDIO_DEVICES: usize = 0x2334b10;
const SDL_AUDIO_DEVICE_SLOTS: usize = 16;
const SDL_AUDIO_DEVICE_MIXER_LOCK: usize = 0xf0;
/// Pointer to the heap-allocated `CRITICAL_SECTION` guarding PhysFS
/// (`0x19f76f5` -> `0x1a05e60` -> `EnterCriticalSection`). Every PhysFS call
/// under this lock performs pure archive/file I/O and never reaches EU4
/// graphics, the renderer table, or any Harmony crossing, so it is a strict
/// leaf lock exempt from `LOCK_ORDER`.
use eu4_harmony_core_native::objects::application::globals::PHYSFS_STATE_LOCK as PHYSFS_LOCK;
/// Pointer to the heap-allocated `CRITICAL_SECTION` guarding `CShaderCache`
/// (`0x16c6240`, `0x16c6a50`, `0x16c6df0`).
const SHADER_CACHE_LOCK: usize = 0x242b820;

/// Lock-free cache of heap-allocated leaf `CRITICAL_SECTION` addresses exempt
/// from `LOCK_ORDER` (`*PHYSFS_LOCK` and active SDL audio device `mixer_lock`s),
/// refreshed on the OS main thread whenever simulation is quiesced.
const EXEMPT_HEAP_CAPACITY: usize = 4;
struct ExemptHeapLocks([AtomicUsize; EXEMPT_HEAP_CAPACITY]);

impl ExemptHeapLocks {
    const fn new() -> Self {
        Self([const { AtomicUsize::new(0) }; EXEMPT_HEAP_CAPACITY])
    }

    fn refresh(&self, locks: &[usize]) {
        for (slot, &addr) in self.0.iter().zip(locks.iter().chain(std::iter::repeat(&0))) {
            slot.store(addr, Ordering::Release);
        }
    }

    fn contains(&self, lock: usize) -> bool {
        lock != 0 && self.0.iter().any(|slot| slot.load(Ordering::Acquire) == lock)
    }
}

static EXEMPT_HEAP_LOCKS: ExemptHeapLocks = ExemptHeapLocks::new();

fn is_ucrt_leaf_lock(lock: usize, base: usize) -> bool {
    match (base.checked_add(UCRT_LOCKS_START), base.checked_add(UCRT_LOCKS_END)) {
        (Some(start), Some(end)) => (start..end).contains(&lock),
        _ => false,
    }
}

fn is_exempt_leaf_lock(lock: usize, base: usize, exempt_heap: &ExemptHeapLocks) -> bool {
    is_ucrt_leaf_lock(lock, base) || exempt_heap.contains(lock)
}

pub(super) fn points() -> Vec<Point> {
    [
        Point::observe(PLACE_RESET, "48 8b c4 48 89 58 10 48", "a unit's place worked out again", 2, Some(place_reset), None),
        // test dl, dl; je; call; mov rcx, [rbx + 0x70]; test rcx, rcx; je;
        // mov rax, [rcx]; lea edx, [rdi + 1]; call [rax]; mov [rbx + 0x70], rdi
        Point::keep(0x14488c3, "84 d2 74 24 e8 64 f3 ff ff 48 8b 4b 70 48 85 c9 74 0c 48 8b 01 8d 57 01 ff 10 48 89 7b 70", "a unit's place's model let go")
            .uses(&[PLACE_MODEL]),
        Point::observe(
            Renderer::SCENE_BEGINS,
            "48 89 5c 24 08 57 48 83 ec 20 48 8b f9",
            "the renderer begins a scene",
            1,
            Some(scene_begins),
            Some(scene_began),
        ),
        Point::observe(
            Renderer::SCENE_ENDS,
            "48 83 ec 28 48 8b 49 08 48 8b 01 ff 90 50 01 00",
            "the renderer ends a scene",
            1,
            None,
            Some(scene_ended),
        ),
        // mov qword ptr [rdi + 0x108], 0: the vertex declaration it keeps
        // forgotten.
        Point::keep(0x16d4e2f, "48 c7 87 08 01 00 00 00 00 00 00", "a scene forgets the renderer's vertex declaration").uses(&[RENDERER_DECLARATION]),
        Point::observe(UNIT_DESTROYED, "48 89 5c 24 18 55 56 57 41 54 41 55 41 56 41 57", "a unit's destructor", 1, Some(unit_destroyed), None),
        // mov rbx, [rcx + 0x1a8]; ...; mov rcx, [rbx + 0x70]; test rcx, rcx; je
        Point::keep(0xd3b147, "48 8b 99 a8 01 00 00 45 33 ed 48 85 db 74 35 48 8b 4b 70 48 85 c9 74 0d", "a unit's place's model let go with the unit")
            .uses(&[UNIT_PLACE, PLACE_MODEL]),
        Point::keep(
            0x1a5f44c,
            "40 53 48 83 ec 20 33 db 48 8d 15 d5 d8 8d 00 45 33 c0 48 8d 0c 9b 48 8d 0c ca ba a0 0f 00 00 e8 b0 d7 00 00 85 c0 74 11 ff 05 e6 da 8d 00 ff c3 83 fb 0e 72 d3",
            "UCRT lock table initializer",
        )
        .uses(&[UCRT_LOCKS_START, UCRT_LOCKS_END, UCRT_LOCK_COUNT]),
        Point::keep(0x1a5f494, "48 63 c1 48 8d 0c 80 48 8d 05 8e d8 8d 00 48 8d 0c c8 48 ff 25 a3 72 10 00", "UCRT lock table EnterCriticalSection")
            .uses(&[UCRT_LOCKS_START, ENTER_SECTION]),
        Point::keep(0x1a5f4e8, "48 63 c1 48 8d 0c 80 48 8d 05 3a d8 8d 00 48 8d 0c c8 48 ff 25 57 72 10 00", "UCRT lock table LeaveCriticalSection")
            .uses(&[UCRT_LOCKS_START]),
        Point::keep(0x1a5f504, "48 83 ec 28 e8 43 db 00 00 48 8d 0d bc d8 8d 00 48 83 c4 28 48 ff 25 31 72 10 00", "lock-zero EnterCriticalSection")
            .uses(&[STREAM_LOCALE_LOCK]),
        Point::keep(0x1a5f520, "48 8d 0d a9 d8 8d 00 48 ff 25 2a 72 10 00", "lock-zero LeaveCriticalSection").uses(&[STREAM_LOCALE_LOCK]),
        Point::keep(0x16c627d, "48 8b 0d 9c 55 d6 00 ff 15 c6 04 4a 00", "shader cache lock EnterCriticalSection").uses(&[SHADER_CACHE_LOCK]),
        Point::keep(0x19f76f5, "48 8b 0d 3c 1b 94 00 e8 5f e7 00 00", "PhysFS mutex acquire").uses(&[PHYSFS_LOCK]),
        Point::keep(0x1741cb0, "ff c9 83 f9 10 73 19 8b c1 48 8d 0d 50 2e bf 00 48 8b 0c c1", "SDL audio device table lookup")
            .uses(&[SDL_AUDIO_DEVICE_SLOTS, SDL_AUDIO_DEVICES]),
        Point::keep(0x17414b0, "48 8b 8b f0 00 00 00 48 83 c4 20 5b e9 6f 45 01 00", "SDL audio device mixer_lock acquire")
            .uses(&[SDL_AUDIO_DEVICE_MIXER_LOCK]),
        Point::replace_hook(ANIM_DESTROYED, "48 85 c9 0f 84 9d 00 00 00 53 48 83 ec 20", "an animation instance destroyed", &ANIM_DESTROYED_HOOK),
        Point::replace_hook(ANIM_UPDATED_NOW, "48 85 c9 0f 84 5b 21 00 00 48 89 4c 24 08", "an animation instance updated immediately", &ANIM_UPDATED_NOW_HOOK),
        Point::replace_hook(PARTICLE_DESTROYED, "48 85 c9 0f 84 a6 00 00 00 53 48 83 ec 20", "a particle instance destroyed", &PARTICLE_DESTROYED_HOOK),
        Point::replace_hook(PARTICLE_STOPPED, "48 8b 51 08 45 33 d2 48 8b 41 10", "a particle instance's emitters stopped", &PARTICLE_STOPPED_HOOK),
    ]
    .into_iter()
    .chain(CROSSINGS_AT.iter().map(|&(rva, bytes, what, argc)| Point::observe(rva, bytes, what, argc, Some(crossed), None)))
    .chain(RENDERER_TABLE.iter().enumerate().filter(|&(_, &function)| function != 0).map(|(i, &function)| {
        let method = Point::method(RENDERER_TABLE_AT, 8 * i, function, "a function of the graphics back end's table");
        method.redirected(renderer_entries as *const () as usize + RENDERER_ENTRY_LEN * i, &RENDERER_ORIGINALS[i])
    }))
    .chain([
        Point::import(ENTER_SECTION, "KERNEL32.dll", "EnterCriticalSection", "the game enters a critical section")
            .redirected(section_entered as *const () as usize, &ORIGINAL_ENTER_SECTION),
        Point::import(ACQUIRE_SRW, "KERNEL32.dll", "AcquireSRWLockExclusive", "the game takes a slim lock")
            .redirected(srw_taken as *const () as usize, &ORIGINAL_ACQUIRE_SRW),
    ])
    .collect()
}

/// Every function RVA guarded directly by crossing observers in this module
/// (`CROSSINGS_AT`, `PLACE_RESET`, `UNIT_DESTROYED`, and the 3D animation /
/// particle mutation hooks).
pub(super) fn guarded_rvas() -> Vec<u32> {
    CROSSINGS_AT
        .iter()
        .map(|&(rva, _, _, _)| rva as u32)
        .chain([PLACE_RESET as u32, UNIT_DESTROYED as u32, ANIM_DESTROYED as u32, ANIM_UPDATED_NOW as u32, PARTICLE_DESTROYED as u32, PARTICLE_STOPPED as u32])
        .collect()
}

/// The crossings the day reaches, at their entries (docs/game/interface/frame-lifecycle.md,
/// "Where the day reaches the interface and the graphics", "The crossings a
/// late day reaches"): the RVA, its first bytes, what it is, the arguments it
/// reads.
const CROSSINGS_AT: [(usize, &str, &str, u32); 13] = [
    (0x8c1430, "4c 89 44 24 18", "a message's popup", 3),
    (0x10a03f0, "48 89 5c 24 18", "a window made", 5),
    (0x1347a50, "48 89 5c 24 10", "the map's markers of a province", 3),
    (0xded0f0, "48 89 5c 24 18", "the new age's window", 1),
    (0xde6300, "48 89 5c 24 10", "a combat's result drawn into a texture", 2),
    (0xe428b0, "48 89 5c 24 08", "a country's window to the player", 4),
    (0x123f800, "48 89 5c 24 10", "an item of the message list", 4),
    (0x1240490, "48 8b c4 48 89 58 10", "a row added to the message log", 4),
    (0x78f040, "48 89 5c 24 08", "canal map graphics updated", 1),
    (0x158bf50, "40 53 48 83 ec 20 48 8b d9 b9 f0 00 00 00 e8 71 73 4a 00", "a mesh instance created", 1),
    (0x169e5e0, "48 89 5c 24 10 48 89 6c 24 18 48 89 74 24 20", "an animation instance created", 2),
    (0x16a08f0, "48 89 5c 24 10 48 89 4c 24 08 55 56 57", "an animation instance changed", 3),
    (0x1588560, "48 89 5c 24 08 55 56 57 41 56 41 57", "a particle instance created", 1),
];

/// Animation and particle mutators whose prologues either branch on a null
/// pointer or omit unwind info, guarded with passthrough `replace_hook!`s so
/// concurrent L1 skeletal/particle stepping never races simulation mutations.
const ANIM_DESTROYED: usize = 0x169e6d0;
const ANIM_UPDATED_NOW: usize = 0x169e780;
const PARTICLE_DESTROYED: usize = 0x16b79a0;
const PARTICLE_STOPPED: usize = 0x16b8060;

replace_hook! {
    ANIM_DESTROYED_HOOK(ctx) => {
        if ctx.rcx != 0 {
            crossing(eu4_harmony_core_native::hooked_memory().at(ANIM_DESTROYED));
        }
        Replace::Original
    }
}

replace_hook! {
    ANIM_UPDATED_NOW_HOOK(ctx) => {
        if ctx.rcx != 0 {
            crossing(eu4_harmony_core_native::hooked_memory().at(ANIM_UPDATED_NOW));
        }
        Replace::Original
    }
}

replace_hook! {
    PARTICLE_DESTROYED_HOOK(ctx) => {
        if ctx.rcx != 0 {
            crossing(eu4_harmony_core_native::hooked_memory().at(PARTICLE_DESTROYED));
        }
        Replace::Original
    }
}

replace_hook! {
    PARTICLE_STOPPED_HOOK(_ctx) => {
        crossing(eu4_harmony_core_native::hooked_memory().at(PARTICLE_STOPPED));
        Replace::Original
    }
}

fn crossed(call: &mut Call) {
    crossing(call.observed().unwrap_or(0));
}

/// A unit's place on the map, kept beside the unit at its `+0x1a8`, and the
/// model the map's markers made for it (`+0x70`), which the drawing draws.
const UNIT_PLACE: usize = 0x1a8;
const PLACE_MODEL: usize = 0x70;
/// A unit's place worked out again from the unit (`0x1448880`): with its
/// second argument set, it first lets the place's model go. The unit's
/// constructor calls it so for a place just made, with no model yet; the
/// map's markers, for a unit moved at once. Only the model let go is a
/// crossing: the rest is the place's own, which the drawing does not read.
const PLACE_RESET: usize = 0x1448880;
/// A unit's destructor (`0xd3b130`), which lets its place's model go
/// before anything else.
const UNIT_DESTROYED: usize = 0xd3b130;

/// The renderer's BeginScene (`0x16d4e00`, its table's `[0x1fd1290]`): the
/// one renderer of the game's, which both threads draw through, forgets the
/// vertex declaration it keeps (`+0x108`) as a scene begins, and the drawing
/// reads it as it draws a mesh's part (`0x16d4fa0`). A scene the main thread
/// begins in a day (drawing into a texture) is a crossing, whatever led
/// there; the drawing thread's own scenes are its frames. One the main
/// thread begins with the lock held is not ([`renderer_called`]).
const RENDERER_DECLARATION: usize = 0x108;

fn log_unexpected_scene(role: ThreadRole) {
    if drawing_on() && super::staged::is_active() && !OTHER_SCENE_LOGGED.swap(true, Ordering::Relaxed) {
        let ctx = eu4_harmony_core_base::stack::Context::capture();
        let mut frames = [0u64; 24];
        eu4_harmony_core_base::stack::walk(&ctx.0, &mut frames);
        let stack = eu4_harmony_core_base::stack::describe(&frames);
        log!(
            "drawing: {} (thread {}) began a scene of the renderer while the main thread may be drawing: {stack}",
            role.label(),
            eu4_harmony_core_base::thread_id()
        );
    }
}

/// Whether the OS main thread is currently inside an active Direct3D 9
/// `BeginScene..EndScene` pair started through `0x16d4e00` / `0x16d4e50`.
static MAIN_IN_SCENE: AtomicBool = AtomicBool::new(false);

pub(super) fn in_main_scene() -> bool {
    MAIN_IN_SCENE.load(Ordering::Acquire)
}

fn scene_begins(call: &mut Call) {
    match current_thread_role() {
        ThreadRole::Main => {}
        role @ (ThreadRole::Simulation | ThreadRole::SimParallelWorker) => {
            if drawing_on() && GATE.is_sim_running() {
                renderer_crossing(call.observed().unwrap_or(0));
            } else {
                log_unexpected_scene(role);
            }
        }
        role @ (ThreadRole::MainParallelWorker | ThreadRole::Background) => {
            log_unexpected_scene(role);
        }
    }
}

fn scene_began(call: &mut Call) {
    if call.result().is_some_and(|r| (r & 0xff) != 0) && current_thread_role() == ThreadRole::Main {
        MAIN_IN_SCENE.store(true, Ordering::Release);
    }
}

fn scene_ended(call: &mut Call) {
    if !call.faulted() && current_thread_role() == ThreadRole::Main {
        MAIN_IN_SCENE.store(false, Ordering::Release);
    }
}

/// The graphics back end's table of functions (`0x1fd10f8`, 81 of them;
/// docs/game/program/architecture.md, "The graphics back end"): the one way the
/// game reaches Direct3D, through the one renderer both threads draw with. No
/// code outside the back end calls Direct3D or D3DX, and the functions it
/// holds are called directly only where they do nothing (those that answer
/// a constant) (docs/game/interface/frame-lifecycle.md,
/// "The graphics back end, the one way in"). So the main thread in a day
/// reaching any of them is a crossing, whatever path led there: a text drawn
/// into a texture of its own read and set the render target before its
/// scene began, and the drawing thread drew part of its frame into the text
/// ("A text drawn into its texture in a day"). Each slot is sent to an entry
/// of [`renderer_entries`], which tells [`renderer_called`] and goes on to
/// the slot's function.
const RENDERER_TABLE_AT: usize = 0x1fd10f8;
/// The table's functions by slot; 0 for the five slots whose functions read
/// and write nothing, left as they are: they answer a constant (true, false,
/// 0, nothing) or the address of their argument's `+0x20`, shared with code
/// elsewhere and named there, and are called far more than the others (the
/// main thread called the one that answers 0 some 250,000 times a second).
const RENDERER_TABLE: [usize; 81] = [
    0x16d75c0, 0x16d8b50, 0x16d7250, 0x16d73d0, 0x16d5d90, 0x16d5d30, 0x16d5c30, 0, 0x16d5220, 0x16d5a20, 0x16d51f0, 0x16d7180, 0x16da460, 0x16d6980,
    0x16d4f00, 0x16d4e70, 0x16d6990, 0x16d6fc0, 0x16d65d0, 0x16d6640, 0x16d6890, 0x16d5e00, 0x16d5f20, 0x16d79b0, 0x16d76d0, 0x16d7760, 0x16d7930, 0x16d22e0,
    0x16d73e0, 0x16d70d0, 0x16d71b0, 0x16d8560, 0x16d50e0, 0, 0x16d4e90, 0x16d5f10, 0x16d7110, 0, 0x16dab80, 0x16d8e60, 0x16d8e50, 0x16d8990, 0, 0x16d8080, 0,
    0x16d7dd0, 0x16d4c50, 0x16d8eb0, 0x16d7030, 0x16d4da0, 0x16d8820, 0x16d4e00, 0x16d4e50, 0x16d8ea0, 0x16d8d30, 0, 0x16d8d70, 0, 0, 0x16d4c10, 0x16d8ed0,
    0x16d8e20, 0x16d96f0, 0x16d4b20, 0x16d4a40, 0x16d4db0, 0x16d4bb0, 0x16d8d20, 0x16d66f0, 0x16d7de0, 0x16d7f30, 0x16d80f0, 0x16d4fa0, 0x16d9750, 0x16d7770,
    0x16d79c0, 0x16d88c0, 0x16d8ca0, 0x16d4c80, 0x16d82b0, 0x16d7e70,
];
static RENDERER_ORIGINALS: [AtomicUsize; 81] = [const { AtomicUsize::new(0) }; 81];
/// The bytes of each entry of [`renderer_entries`].
const RENDERER_ENTRY_LEN: usize = 16;

/// The `slot`th function of the table called by the main thread: a crossing
/// unless the main thread holds the lock. What the renderer is shared for is
/// its state between a frame's calls (the render target, the vertex
/// declaration): with the lock held, the drawing thread is in no frame, and
/// a text drawn into its texture, a texture made or let go, is whole before
/// the lock goes, its owner holding the new one. So it is no change the next
/// update has to finish, and the frame prepared is not held back for it. The
/// in-game frame, after its drawing, draws the war overview's buttons into
/// their textures again at every frame while the player is at war
/// (docs/game/interface/frame-lifecycle.md, "The war overview after the
/// drawing"): held back each time, the frame was never drawn.
#[called_by_game]
extern "C" fn renderer_called(slot: usize) {
    if !on_sim_work() || sim_holds() {
        return;
    }
    renderer_crossing(eu4_harmony_core_native::hooked_memory().at(RENDERER_TABLE[slot]));
}

pub(super) fn renderer_crossing(into: usize) {
    if !on_sim_work() {
        return;
    }
    if TRACKER.renderer_call(true, true, into, Instant::now(), &GATE) {
        #[cfg(feature = "dev")]
        log_unheld_renderer_call(into);
        eu4_harmony_core_native::probes::frame_invalidated();
    }
}

#[cfg(feature = "dev")]
static LOG_RENDERER_FALLBACKS: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "dev")]
static RENDERER_FALLBACK_STACKS: Mutex<Vec<(usize, [u64; 12])>> = Mutex::new(Vec::new());
#[cfg(feature = "dev")]
const MAX_RENDERER_FALLBACK_STACKS: usize = 256;

#[cfg(feature = "dev")]
pub(super) fn set_log_renderer_fallbacks(enabled: bool) {
    LOG_RENDERER_FALLBACKS.store(enabled, Ordering::Release);
}

#[cfg(feature = "dev")]
pub(super) fn flush_seen_for_dev(base: usize) {
    if !LOG_RENDERER_FALLBACKS.load(Ordering::Acquire) {
        return;
    }
    let seen = TRACKER.take_seen_for_dev(base);
    if !seen.is_empty() {
        log!("drawing: crossings seen: {seen}");
    }
}

#[cfg(feature = "dev")]
fn log_unheld_renderer_call(into: usize) {
    if !LOG_RENDERER_FALLBACKS.load(Ordering::Acquire) {
        return;
    }
    let context = eu4_harmony_core_base::stack::Context::capture();
    let mut raw = [0u64; 24];
    eu4_harmony_core_base::stack::walk(&context.0, &mut raw);
    let base = eu4_harmony_core_native::hooked_memory().at(0usize) as u64;
    let into_rva = into.wrapping_sub(base as usize);
    let mut frames = [0u64; 12];
    let mut count = 0usize;
    for &addr in &raw {
        if addr == 0 {
            break;
        }
        // Keep game-image frames (and skip our own core DLL trampoline frames)
        // so deduplication and audit matching stay stable across core rebuilds.
        if addr >= base && addr < base.saturating_add(0x400_0000) {
            frames[count] = addr;
            count += 1;
            if count == frames.len() {
                break;
            }
        }
    }
    {
        let mut seen = RENDERER_FALLBACK_STACKS.lock().unwrap_or_else(|e| e.into_inner());
        if seen.len() >= MAX_RENDERER_FALLBACK_STACKS || seen.iter().any(|&(rva, s)| rva == into_rva && s == frames) {
            return;
        }
        seen.push((into_rva, frames));
    }
    let described = if count > 0 { eu4_harmony_core_base::stack::describe(&frames[..count]) } else { eu4_harmony_core_base::stack::describe(&raw) };
    log!("drawing: unheld renderer fallback {into_rva:#x}: {described}");
}

macro_rules! renderer_entries {
    ($($slot:literal)*) => {
        // mov eax, slot (5 bytes); jmp rel32 (5 bytes); int3 to 16 bytes.
        concat!($("mov eax, ", stringify!($slot), "\n", ".byte 0xe9\n", ".long 3f - . - 4\n", ".fill 6, 1, 0xcc\n",)* "3:\n")
    };
}

/// One entry for each slot of the table, [`RENDERER_ENTRY_LEN`] bytes apart:
/// the slot's number in `eax`, in which a call through a pointer passes
/// nothing, then what every entry does: on any non-main thread (the thread's
/// id at `gs:[0x48]` compared against `MAIN_THREAD`), tell [`renderer_called`]
/// so both the simulation thread and game worker threads in parallel stages
/// (`0x179e90`) take the presentation lock, keeping every register an argument
/// may be in; then go on to the slot's function as if the game had called it.
#[unsafe(naked)]
extern "C" fn renderer_entries() {
    std::arch::naked_asm!(
        renderer_entries!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33 34 35 36 37 38 39
            40 41 42 43 44 45 46 47 48 49 50 51 52 53 54 55 56 57 58 59 60 61 62 63 64 65 66 67 68 69 70 71 72 73 74 75 76 77 78 79 80),
        "mov r11d, dword ptr gs:[0x48]",
        "cmp r11d, dword ptr [rip + {main}]",
        "je 4f",
        call_rust!(called, "mov ecx, eax", call renderer_called),
        "4:",
        "lea r11, [rip + {originals}]",
        "jmp qword ptr [r11 + rax * 8]",
        main = sym eu4_harmony_core_base::MAIN_THREAD,
        renderer_called = sym renderer_called,
        originals = sym RENDERER_ORIGINALS,
    );
}

/// The game's own locks, which it takes through its imports: a critical
/// section (`EnterCriticalSection`, `0x1b66750`) and a slim lock
/// (`AcquireSRWLockExclusive`, `0x1b66538`). The drawing thread takes some of
/// them while it draws, holding the presentation lock: the graphics' resources
/// (`0x16c40b0`, under `[0x242b818]`), as the map's drawing looks a texture
/// up (`0x13f968f`). The main thread takes the same lock and calls the
/// renderer's table inside it, a crossing: waiting there for the presentation
/// lock, it held what the drawing thread waited for, and the game hung
/// (docs/game/interface/frame-lifecycle.md, "The game's locks, in one
/// order"). So the locks are taken in one order, the presentation lock
/// first: the drawing thread learns each lock it takes, and the main thread,
/// in a day, takes the presentation lock before one of those. Only the lock:
/// taking one changes nothing the frame draws, which a crossing inside it
/// marks.
const ENTER_SECTION: usize = 0x1b66750;
const ACQUIRE_SRW: usize = 0x1b66538;
static ORIGINAL_ENTER_SECTION: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_ACQUIRE_SRW: AtomicUsize = AtomicUsize::new(0);
const LOCK_ORDER_CAPACITY: usize = 256;
static LOCK_ORDER: LockOrder<LOCK_ORDER_CAPACITY> = LockOrder::new();

fn persistent_locks(m: &eu4_harmony_core_native::memory::Memory) -> [usize; 2] {
    let read = |rva: usize, name: &str, reported: &AtomicBool| match m.ptr(m.at(rva)) {
        Ok(lock) => lock,
        Err(e) => {
            eu4_harmony_core_base::broken_invariant(reported, format_args!("drawing crossings: cannot read {name}: {e}"));
            0
        }
    };
    static TEX_REPORTED: AtomicBool = AtomicBool::new(false);
    static SHADER_REPORTED: AtomicBool = AtomicBool::new(false);
    [read(TextureManager::LOCK, "TextureManager::LOCK", &TEX_REPORTED), read(SHADER_CACHE_LOCK, "SHADER_CACHE_LOCK", &SHADER_REPORTED)]
}

fn refresh_exempt_heap_locks(m: &eu4_harmony_core_native::memory::Memory) {
    let mut exempt = [0usize; EXEMPT_HEAP_CAPACITY];
    let mut len = 0usize;
    let mut push = |addr: usize| {
        if addr != 0 && len < EXEMPT_HEAP_CAPACITY && !exempt[..len].contains(&addr) {
            exempt[len] = addr;
            len += 1;
        }
    };
    if let Ok(physfs) = m.ptr(m.at(PHYSFS_LOCK)) {
        push(physfs);
    }
    let devices_base = m.at(SDL_AUDIO_DEVICES);
    for slot in 0..SDL_AUDIO_DEVICE_SLOTS {
        if let Ok(device) = m.ptr(devices_base + slot * 8) {
            if device != 0 {
                if let Ok(mixer_lock) = m.ptr(device + SDL_AUDIO_DEVICE_MIXER_LOCK) {
                    push(mixer_lock);
                }
            }
        }
    }
    EXEMPT_HEAP_LOCKS.refresh(&exempt[..len]);
    #[cfg(feature = "dev")]
    {
        let formatted: Vec<String> = exempt[..len].iter().map(|addr| format!("{addr:#x}")).collect();
        log!("drawing: exempt heap leaf locks refreshed: [{}]", formatted.join(", "));
    }
}

/// Seeds any already-initialized persistent graphics locks and leaf-lock
/// exemptions before the simulation thread starts. Because `drawing::set`
/// runs during early startup (before `CGraphics`, the second `PHYSFS_init`,
/// and SDL audio open), [`reset_lock_order`] on `IDLER_SWITCH` performs the
/// authoritative pre-session refresh before any in-game frame runs.
pub(super) fn seed_persistent_locks(m: &eu4_harmony_core_native::memory::Memory) {
    refresh_exempt_heap_locks(m);
    for lock in persistent_locks(m) {
        if lock != 0 {
            let _ = LOCK_ORDER.observe(lock, true, false);
        }
    }
}

/// Drops transient heap locks from [`LOCK_ORDER`] once the simulation thread
/// has been quiesced for an idler switch, refreshes heap leaf-lock exemptions,
/// and keeps static locks inside the game image and long-lived graphics heap
/// locks (like `*TEXTURE_MANAGER_LOCK`) so the next session's first frames do
/// not reopen an AB-BA window.
pub(super) fn reset_lock_order(m: &eu4_harmony_core_native::memory::Memory) {
    refresh_exempt_heap_locks(m);
    UNEXPECTED_LOCK_HITS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let persistent = persistent_locks(m);
    let image_size = m.u32(m.base + 0x3c).ok().and_then(|pe| m.u32(m.base.checked_add(pe as usize)?.checked_add(0x50)?).ok()).map_or(0, |size| size as usize);
    if let Some(end) = m.base.checked_add(image_size).filter(|&end| end > m.base) {
        LOCK_ORDER.retain_range(m.base, end, &persistent);
    } else {
        static REPORTED: AtomicBool = AtomicBool::new(false);
        eu4_harmony_core_base::broken_invariant(
            &REPORTED,
            format_args!("drawing crossings: cannot determine image size for base {:#x}; static locks evicted", m.base),
        );
        LOCK_ORDER.retain_range(0, 0, &persistent);
    }
}

#[called_by_game]
unsafe extern "system" fn section_entered(section: usize) {
    if drawing_on() {
        lock_taken(section, ENTER_SECTION);
    }
    let enter: unsafe extern "system" fn(usize) = unsafe { std::mem::transmute(ORIGINAL_ENTER_SECTION.load(Ordering::Acquire)) };
    unsafe { enter(section) }
}

#[called_by_game]
unsafe extern "system" fn srw_taken(lock: usize) {
    if drawing_on() {
        lock_taken(lock, ACQUIRE_SRW);
    }
    let acquire: unsafe extern "system" fn(usize) = unsafe { std::mem::transmute(ORIGINAL_ACQUIRE_SRW.load(Ordering::Acquire)) };
    unsafe { acquire(lock) }
}

/// Distinct non-persistent lock addresses already logged on first `LOCK_ORDER`
/// hit so triage logs identify unexpected locks without spamming.
static UNEXPECTED_LOCK_HITS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
const MAX_UNEXPECTED_LOCK_LOGS: usize = 16;

/// Formats a lock address and its `eu4.exe` call stack for `LOCK_ORDER`
/// diagnostics. Kept `#[inline(never)]` with `FramesToSkip = 1` so release
/// inlining of `lock_taken` never drops the `eu4.exe` caller frame.
#[inline(never)]
fn describe_lock_and_stack(m: &eu4_harmony_core_native::memory::Memory, lock: usize) -> (String, String) {
    let mut frames = [std::ptr::null_mut(); 20];
    let n = unsafe { windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(1, 20, frames.as_mut_ptr(), std::ptr::null_mut()) } as usize;
    let base = m.base;
    let end = base.saturating_add(0x400_0000);
    let game_frames: Vec<String> =
        frames[..n].iter().map(|&f| f as usize).filter(|&f| f >= base && f < end).take(12).map(|f| format!("{:#x}", f - base)).collect();
    let stack = if !game_frames.is_empty() {
        game_frames.join(" < ")
    } else {
        frames[..n].iter().map(|&f| format!("!{:#x}", f as usize)).collect::<Vec<_>>().join(" < ")
    };
    let lock_desc = if lock >= base && lock < end { format!("rva {:#x}", lock - base) } else { format!("heap {lock:#x}") };
    (lock_desc, stack)
}

#[inline(never)]
fn log_unexpected_lock_order(m: &eu4_harmony_core_native::memory::Memory, lock: usize, by: usize) {
    if persistent_locks(m).contains(&lock) {
        return;
    }
    {
        let mut seen = UNEXPECTED_LOCK_HITS.lock().unwrap_or_else(|e| e.into_inner());
        if seen.len() >= MAX_UNEXPECTED_LOCK_LOGS || seen.contains(&lock) {
            return;
        }
        seen.push(lock);
    }
    let (lock_desc, stack) = describe_lock_and_stack(m, lock);
    log!("drawing: lock-order hit on {lock_desc} via {by:#x}: {stack}");
}

fn lock_taken(lock: usize, by: usize) {
    if !drawing_on() {
        return;
    }
    let m = eu4_harmony_core_native::hooked_memory();
    if is_exempt_leaf_lock(lock, m.base, &EXEMPT_HEAP_LOCKS) {
        return;
    }
    let on_drawing = super::is_learning_presentation_locks();
    let on_sim_unheld = !on_drawing && on_sim_work() && !sim_holds();
    if !on_drawing && !on_sim_unheld {
        return;
    }
    match LOCK_ORDER.observe(lock, on_drawing, on_sim_unheld) {
        #[cfg(feature = "dev")]
        LockAction::Learned => {
            let (lock_desc, stack) = describe_lock_and_stack(&m, lock);
            log!("drawing: LOCK_ORDER learned {lock_desc} via {by:#x}: {stack}");
        }
        LockAction::WarnOverflow => {
            log!("drawing: concurrent drawing took more than {LOCK_ORDER_CAPACITY} of the game's locks; the rest are not kept in order");
        }
        LockAction::TakePresentationFirst => match GATE.sim_cross_presentation() {
            SimCrossing::Acquired => {
                TRACKER.record_lock_order(m.at(by), true);
                log_unexpected_lock_order(&m, lock, by);
            }
            SimCrossing::AlreadyHeld => TRACKER.record_lock_order(m.at(by), false),
            SimCrossing::NotInJob => {}
        },
        LockAction::None => {}
    }
}

static OTHER_SCENE_LOGGED: AtomicBool = AtomicBool::new(false);

/// A mesh object let go where it cannot wait for the frame's preparation
/// (docs/game/interface/frame-lifecycle.md, "The day's crossings read
/// again"; [`super::deferred`] keeps the rest): one let go on another thread,
/// or destroyed without being freed. `into` is the destructor's address.
pub(super) fn mesh_let_go(into: usize) {
    if !drawing_on() {
        return;
    }
    let role = current_thread_role();
    if role.in_main_domain() {
        return;
    }
    let held = if role.in_simulation_domain() && GATE.is_sim_running() {
        crossing(into);
        sim_holds()
    } else {
        false
    };
    // Let go with the lock not held, concurrent main-thread drawing may draw it:
    // record which thread and call stack the first few times.
    if !held && UNHELD_LOGGED.fetch_add(1, Ordering::Relaxed) < MOST_UNHELD_LOGGED {
        let mut frames = [std::ptr::null_mut(); 16];
        let n = unsafe { windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(1, 16, frames.as_mut_ptr(), std::ptr::null_mut()) } as usize;
        let base = eu4_harmony_core_native::hooked_memory().at(0usize);
        let stack: Vec<String> = frames[..n]
            .iter()
            .map(|&f| f as usize)
            .map(|f| if f >= base && f < base + 0x3000000 { format!("{:#x}", f - base) } else { format!("!{f:#x}") })
            .collect();
        let thread = match role {
            ThreadRole::Simulation => "the simulation thread",
            ThreadRole::SimParallelWorker => "a simulation parallel worker",
            ThreadRole::Background => "another thread",
            ThreadRole::Main | ThreadRole::MainParallelWorker => unreachable!(),
        };
        log!("drawing: {thread} let a mesh object go without the lock: {}", stack.join(" < "));
    }
}

/// How many mesh objects let go without the lock were logged, and the most.
static UNHELD_LOGGED: AtomicU32 = AtomicU32::new(0);
const MOST_UNHELD_LOGGED: u32 = 20;

fn place_reset(call: &mut Call) {
    let m = call.memory();
    if call.arg(1) as u8 != 0 {
        match m.ptr(call.arg(0) + PLACE_MODEL) {
            Ok(model) if model != 0 => crossing(call.observed().unwrap_or(0)),
            Ok(_) => {}
            Err(e) => {
                static REPORTED: AtomicBool = AtomicBool::new(false);
                eu4_harmony_core_base::broken_invariant(&REPORTED, format_args!("drawing crossings: place_reset cannot read PLACE_MODEL: {e}"));
            }
        }
    }
}

fn unit_destroyed(call: &mut Call) {
    let m = call.memory();
    match m.ptr(call.arg(0) + UNIT_PLACE).and_then(|place| if place == 0 { Ok(0) } else { m.ptr(place + PLACE_MODEL) }) {
        Ok(model) if model != 0 => crossing(call.observed().unwrap_or(0)),
        Ok(_) => {}
        Err(e) => {
            static REPORTED: AtomicBool = AtomicBool::new(false);
            eu4_harmony_core_base::broken_invariant(&REPORTED, format_args!("drawing crossings: unit_destroyed cannot read model: {e}"));
        }
    }
}

static TRACKER: CrossingsTracker = CrossingsTracker::new();

/// The day reaches the interface or the graphics, in the function at
/// `into`: the lock first, kept until the next check for a frame inside the
/// day.
pub(super) fn crossing(into: usize) {
    if !on_sim_work() {
        return;
    }
    if TRACKER.record_sim_crossing(true, true, into, Instant::now(), &GATE) {
        eu4_harmony_core_native::probes::frame_invalidated();
    }
}

/// The crossing that holds the frame prepared back, if one does (0 when it
/// is not known yet).
pub(super) fn holding_back() -> Option<usize> {
    TRACKER.holding_back()
}

/// A frame is prepared, by the main thread holding the lock: its update has
/// finished whatever the crossings before began.
pub(super) fn frame_prepared() {
    TRACKER.frame_prepared(Instant::now());
}

#[cfg(feature = "dev")]
static SUMMARY_LOGGED_TOTAL: AtomicU64 = AtomicU64::new(0);

pub(super) fn clear() {
    #[cfg(feature = "dev")]
    if LOG_RENDERER_FALLBACKS.load(Ordering::Acquire) {
        let snapshot = {
            let by = TRACKER.by_crossing.lock().unwrap_or_else(|e| e.into_inner());
            let total: u64 = by.iter().map(|c| c.times).sum();
            (total > 0 && SUMMARY_LOGGED_TOTAL.swap(total, Ordering::Relaxed) != total).then(|| by.clone())
        };
        if let Some(mut snapshot) = snapshot {
            let base = eu4_harmony_core_native::hooked_memory().at(0usize);
            let summary = format_by_frequency(&mut snapshot, base);
            log!("drawing: crossings summary: {summary}");
        }
    }
    TRACKER.clear();
}

/// The crossings since the last log: how many took the lock in a day, the
/// three that held frames back longest, and any remaining crossings sorted by
/// frequency descending.
pub(super) fn logged(base: usize) -> CrossingsLog {
    TRACKER.logged(base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn lock_order_learns_drawing_locks_warns_once_on_overflow_and_orders_unheld_main_thread() {
        let order: LockOrder<2> = LockOrder::new();
        #[cfg(feature = "dev")]
        let learned = LockAction::Learned;
        #[cfg(not(feature = "dev"))]
        let learned = LockAction::None;
        assert_eq!(order.observe(0xaa, false, true), LockAction::None);
        assert_eq!(order.observe(0xaa, true, false), learned);
        assert_eq!(order.observe(0xbb, true, false), learned);
        assert_eq!(order.observe(0xcc, true, false), LockAction::WarnOverflow);
        assert_eq!(order.observe(0xdd, true, false), LockAction::None, "overflow warns only once");
        assert_eq!(order.observe(0xaa, false, true), LockAction::TakePresentationFirst);
        assert_eq!(order.observe(0xaa, false, false), LockAction::None, "main already holds presentation lock");
        assert_eq!(order.observe(0xcc, false, false), LockAction::None, "non-simulation threads bypass lock-order scan");
        assert_eq!(order.observe(0xcc, false, true), LockAction::None, "unknown lock untouched");
    }

    #[test]
    fn lock_order_retain_range_keeps_static_and_persistent_heap_locks_and_drops_transient_heap_locks() {
        let order: LockOrder<4> = LockOrder::new();
        let tex_lock = 0x0000_0200_9999;
        let transient = 0x0000_0200_1000;
        order.observe(0x1400_1000, true, false);
        order.observe(transient, true, false);
        order.observe(0x1400_2000, true, false);
        order.retain_range(0x1400_0000, 0x1401_0000, &[tex_lock]);
        assert_eq!(order.observe(0x1400_1000, false, true), LockAction::TakePresentationFirst);
        assert_eq!(order.observe(0x1400_2000, false, true), LockAction::TakePresentationFirst);
        assert_eq!(order.observe(tex_lock, false, true), LockAction::TakePresentationFirst, "persistent heap lock must be seeded and retained");
        assert_eq!(order.observe(transient, false, true), LockAction::None);
        // Retaining again does not duplicate the persistent lock.
        order.retain_range(0x1400_0000, 0x1401_0000, &[tex_lock]);
        assert_eq!(order.known.load(Ordering::Acquire), 3);
    }

    #[test]
    fn renderer_call_skips_when_drawing_off_or_sim_holds_and_crosses_when_unheld() {
        let gate = super::super::sim::TwoThreadGate::new();
        let tracker = CrossingsTracker::new();
        let now = Instant::now();

        let turn = gate.begin_main_turn(true, None);
        gate.end_main_turn(turn, Some(super::super::sim::SimJob { app: 1, session: 1, run_autosave: false, run_session_update: true }));
        let _ = gate.sim_take_job().expect("job");

        assert!(!tracker.renderer_call(false, true, 0x1000, now, &gate));
        assert!(!gate.sim_holds_presentation());
        assert_eq!(tracker.holding_back(), None);

        assert!(tracker.renderer_call(true, true, 0x2000, now, &gate));
        assert!(gate.sim_holds_presentation());
        assert_eq!(tracker.holding_back(), Some(0x2000));

        assert!(!tracker.renderer_call(true, true, 0x3000, now, &gate));

        gate.sim_frame_check();
        assert!(!gate.sim_holds_presentation());
        gate.sim_finish_job();

        // Once the job ends (`NotInJob`), a crossing attempt must neither hold
        // back frames nor record a crossing.
        tracker.clear();
        assert!(!tracker.record_sim_crossing(true, true, 0x4000, now, &gate));
        assert_eq!(tracker.holding_back(), None);
    }

    #[test]
    fn tracker_records_hold_back_duration_and_clears_on_prepare() {
        let tracker = CrossingsTracker::new();
        let start = Instant::now();
        tracker.record_crossing(0x1400_1234, start, true);
        assert_eq!(tracker.holding_back(), Some(0x1400_1234));
        tracker.frame_prepared(start + Duration::from_millis(12));
        assert_eq!(tracker.holding_back(), None);
        let log = tracker.logged(0x1400_0000);
        assert_eq!(log.taken, 1);
        assert_eq!(log.held_longest, "0x1234 1x 12 ms");
        assert!(log.other_by_count.is_empty());
    }

    #[test]
    fn tracker_surfaces_masked_and_high_frequency_overflow_crossings() {
        let tracker = CrossingsTracker::new();
        let base = 0x1400_0000;
        let t0 = Instant::now();

        // Day 1: 0x100 initiates hold-back; repeated self-hits are NOT masked,
        // while distinct secondary crossings 0x200 and 0x300 ARE masked.
        tracker.record_crossing(base + 0x100, t0, true);
        tracker.record_crossing(base + 0x100, t0 + Duration::from_millis(1), false);
        tracker.record_crossing(base + 0x200, t0 + Duration::from_millis(2), false);
        tracker.record_crossing(base + 0x200, t0 + Duration::from_millis(3), false);
        tracker.record_crossing(base + 0x200, t0 + Duration::from_millis(4), false);
        tracker.record_crossing(base + 0x300, t0 + Duration::from_millis(5), false);
        tracker.frame_prepared(t0 + Duration::from_millis(50));

        // Day 2 & 3: 0x400 initiates hold-back on Day 2 (with 0x500 masked once behind it),
        // then 0x500 initiates hold-back on Day 3 (partially masked: 1 of 2 hits masked).
        tracker.record_crossing(base + 0x400, t0 + Duration::from_millis(60), true);
        tracker.record_crossing(base + 0x500, t0 + Duration::from_millis(62), false);
        tracker.frame_prepared(t0 + Duration::from_millis(75));
        tracker.record_crossing(base + 0x500, t0 + Duration::from_millis(80), true);
        tracker.frame_prepared(t0 + Duration::from_millis(85));

        // Lock-order acquisition counts times without marking masked or holding back.
        tracker.record_lock_order(base + 0x600, true);
        tracker.record_lock_order(base + 0x600, true);

        let log = tracker.logged(base);
        assert_eq!(log.taken, 5);
        assert_eq!(log.held_longest, "0x100 2x 50 ms, 0x400 1x 15 ms, 0x500 2x 5 ms (1 masked)");
        assert_eq!(log.other_by_count, "0x200 3x 0 ms (3 masked), 0x600 2x 0 ms, 0x300 1x 0 ms (1 masked)");
    }

    #[cfg(feature = "dev")]
    #[test]
    fn tracker_dev_seen_sorts_by_frequency_and_keeps_hold_back_and_masked_counts() {
        static DEV_LOG_TEST_LOCK: Mutex<()> = Mutex::new(());
        let _guard = DEV_LOG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = LOG_RENDERER_FALLBACKS.swap(true, Ordering::AcqRel);
        let tracker = CrossingsTracker::new();
        let base = 0x1400_0000;
        let t0 = Instant::now();

        tracker.record_crossing(base + 0x900, t0, true);
        tracker.record_crossing(base + 0x200, t0 + Duration::from_millis(1), false);
        tracker.record_crossing(base + 0x200, t0 + Duration::from_millis(2), false);
        tracker.frame_prepared(t0 + Duration::from_millis(20));

        let seen = tracker.take_seen_for_dev(base);
        LOG_RENDERER_FALLBACKS.store(prev, Ordering::Release);
        assert_eq!(seen, "0x200 2x 0 ms (2 masked), 0x900 1x 20 ms");
    }

    #[test]
    fn guarded_rvas_cover_every_installed_crossing_hook() {
        use eu4_harmony_core_native::points::{Action, Place};

        let rvas = guarded_rvas();
        for p in points() {
            if matches!(p.action, Action::Keep) {
                continue;
            }
            if let Place::Rva(rva) = p.place {
                // `Renderer::SCENE_BEGINS` / `SCENE_ENDS` track active D3D9 scenes on the main thread;
                // `ENTER_SECTION`/`ACQUIRE_SRW` are IAT lock-order guards; `RENDERER_TABLE`
                // vtable slots are guarded as a table rather than individual RVAs.
                let in_renderer_table = (RENDERER_TABLE_AT..RENDERER_TABLE_AT + 8 * RENDERER_TABLE.len()).contains(&rva);
                if matches!(rva, Renderer::SCENE_BEGINS | Renderer::SCENE_ENDS | ENTER_SECTION | ACQUIRE_SRW) || in_renderer_table {
                    continue;
                }
                assert!(rvas.contains(&(rva as u32)), "installed crossings hook {rva:#x} ({}) is missing from crossings::guarded_rvas()", p.what);
            }
        }
    }

    #[test]
    fn exempt_leaf_locks_cover_ucrt_table_and_cached_heap_locks() {
        let base = 0x0001_4000_0000_usize;
        assert_eq!(UCRT_LOCKS_START + 4 * UCRT_LOCK_STRIDE, STREAM_LOCALE_LOCK);
        assert_eq!(UCRT_LOCKS_START + 6 * UCRT_LOCK_STRIDE, 0x233ce20);
        assert_eq!(UCRT_LOCKS_END, 0x233cf60);

        let heap = ExemptHeapLocks::new();
        assert!(!heap.contains(0));
        assert!(!is_exempt_leaf_lock(0x2000_1234, base, &heap));

        heap.refresh(&[0x2000_1234, 0x2000_5678]);
        assert!(is_exempt_leaf_lock(0x2000_1234, base, &heap));
        assert!(is_exempt_leaf_lock(0x2000_5678, base, &heap));
        assert!(!is_exempt_leaf_lock(0x2000_9999, base, &heap));

        // Refreshing clears stale addresses from previous sessions.
        heap.refresh(&[0x2000_aaaa]);
        assert!(!is_exempt_leaf_lock(0x2000_1234, base, &heap));
        assert!(is_exempt_leaf_lock(0x2000_aaaa, base, &heap));

        assert!(!is_ucrt_leaf_lock(base + UCRT_LOCKS_START - 1, base));
        for slot in 0..UCRT_LOCK_COUNT {
            let lock = base + UCRT_LOCKS_START + slot * UCRT_LOCK_STRIDE;
            assert!(is_exempt_leaf_lock(lock, base, &heap), "slot {slot} ({lock:#x}) must be exempt");
        }
        assert!(is_ucrt_leaf_lock(base + UCRT_LOCKS_END - 1, base));
        assert!(!is_ucrt_leaf_lock(base + UCRT_LOCKS_END, base));
        assert!(!is_ucrt_leaf_lock(usize::MAX, usize::MAX - 0x100));
    }
}
