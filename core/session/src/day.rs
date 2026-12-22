//! Daily update hook (`CWorld::DailyUpdate`, `0x758430`) and nesting-depth
//! tracking (`in_day`).
//!
//! Owns the simulation day boundary so `capabilities::game::signals` does not
//! drive `render::drawing` frame synchronization, `session::transition`, or
//! `capabilities::game::time`. Top-level `app` wires [`DayHooks`] to dispatch
//! day begin/end notifications in the exact required order.
use eu4_harmony_core_native::{
    hooks::Call,
    objects::campaign::functions::{DAILY_UPDATE, DAILY_UPDATE_BYTES},
    points::Point,
};
use std::sync::{
    atomic::{AtomicU32, Ordering},
    OnceLock,
};

/// Nesting depth of `CWorld::DailyUpdate` (`0x758430`).
/// While nonzero, `0x769ea0` may call `APP_FRAME(app, 0)` -> `MANAGER_FRAME(idler, 0)`
/// as a nested frame inside the day while the old `CWorld` is still live on the
/// stack (docs/game/day/safe-points.md).
static DAILY_DEPTH: AtomicU32 = AtomicU32::new(0);

/// Callbacks wired once by `app` so `session::day` stays a leaf module without
/// depending on `render`, `capabilities`, or `session::transition`.
pub struct DayHooks {
    pub on_begin: fn(&Call),
    pub on_end: fn(&Call),
}

static HOOKS: OnceLock<DayHooks> = OnceLock::new();

pub fn set_hooks(hooks: DayHooks) {
    let _ = HOOKS.set(hooks);
}

/// Whether the game's daily update (`0x758430`) is currently on the call stack.
pub fn in_day() -> bool {
    DAILY_DEPTH.load(Ordering::Acquire) != 0
}

fn daily_before(call: &mut Call) {
    DAILY_DEPTH.fetch_add(1, Ordering::AcqRel);
    if let Some(h) = HOOKS.get() {
        (h.on_begin)(call);
    }
}

fn daily_after(call: &mut Call) {
    DAILY_DEPTH.fetch_update(Ordering::AcqRel, Ordering::Acquire, |d| Some(d.saturating_sub(1))).ok();
    eu4_harmony_core_native::speed_up::note_world_state_changed();
    if let Some(h) = HOOKS.get() {
        (h.on_end)(call);
    }
}

pub fn points() -> Vec<Point> {
    vec![Point::observe(DAILY_UPDATE, DAILY_UPDATE_BYTES, "daily update", 1, Some(daily_before), Some(daily_after))]
}
