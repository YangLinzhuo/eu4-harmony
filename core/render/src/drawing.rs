//! Single-player simulation thread and OS main-thread presentation coordinator
//! (ADR simulation-runs-off-the-main-thread).
//!
//! Keeps the Win32 window, message pump, input handling, interface updates,
//! framework UI, and Direct3D 9 drawing (`Present` and `Reset`) on the OS
//! main thread, while running single-player `CSession::Update` (`0x14ca360` ->
//! `CWorld::DailyUpdate` `0x758430`) on a dedicated simulation thread.
//!
//! Locking hierarchy (strictly monotonic, deadlock-free):
//!   `WorldGate` (world lock) -> `PresentationLock` -> game locks (`LOCK_ORDER`).
//!
//! - When simulation is `Idle` (paused or at a day boundary), the OS main
//!   thread acquires the world lock immediately, replays deferred simulation
//!   UI calls, runs the in-game frame (`0x8137c0`), and—if single-player time
//!   is running with queued commands—releases the world lock to dispatch
//!   `CSession::Update` to the simulation thread before presenting the
//!   prepared frame concurrently on the OS main thread.
//! - While simulation is `Running`, the OS main thread runs L1 presentation-only
//!   frames (camera zoom/drag/arrow/edge-scroll, map icon & tooltip following,
//!   texture flushes, and Direct3D 9 `Present`) under `PresentationLock`
//!   without acquiring the world lock or interrupting simulation.
//! - When discrete L2 input arrives (button clicks, key presses, or wheel over
//!   a scrollable GUI element), the OS main thread requests a cooperative
//!   yield; the simulation thread checks a single atomic at `0x769ea0`, parks
//!   outside `WorldGate` and `PresentationLock`, lets the OS main thread run
//!   one `is_normal = 0` frame, and immediately resumes.
mod animations;
mod coordinator;
mod crossings;
mod deferred;
mod icons;
mod marks;
mod pacing;
mod parallel;
mod prepare;
mod sim;
mod slides;
mod staged;
mod stats;
mod tooltip;

use coordinator::{AutosaveCheckAction, FrameHost, FrameTurnCoordinator, GuiHintsSnapshot, L1CameraState, MidDayYieldState};
use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::{
    campaign::{
        classes::MAP_MANAGER,
        functions::{DO_AUTOSAVE as DO_AUTOSAVE_RVA, DO_AUTOSAVE_BYTES, IS_PAUSED as PAUSE_QUERY, MAP_MANAGER_FRAME as INGAME_FRAME},
        globals::RANDOM_FORBIDDEN,
    },
    gui::{
        classes::EDIT_BOX_LISTENER,
        functions::SETUP_RENDER_STATE,
        globals::{MANAGER as GUI_MANAGER, OTHER_CAMERA, SCALE as GRAPHICS_GLOBAL},
    },
    Application, Camera, GuiEditBox, GuiManager, GuiScene, InGameIdler, World,
};
use eu4_harmony_core_native::points::{Function, GameFunction, Point};
use eu4_harmony_core_native::speed_up::SpeedUp;
use pacing::{DeadlineWake, ForwardedInput, FrameRateConfig, L2Request, MsgWakeMode};
use sim::{SimJob, TwoThreadGate};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const SPEED_UP: SpeedUp = SpeedUp::new("drawing-thread", "frames", points, false);

/// `CInGameIdler` (`MAP_MANAGER`) vtable slot `+0x20` (`INGAME_FRAME`).
const INGAME_FRAME_SLOT: usize = 0x20;
type InGameFrame = unsafe extern "C" fn(usize, u8);
static ORIGINAL_INGAME_FRAME: AtomicUsize = AtomicUsize::new(0);

/// `CSession::Update` (`0x14ca360`): drains and executes queued session
/// commands, including `DailyTick` -> `CWorld::DailyUpdate`.
const SESSION_UPDATE: usize = 0x14ca360;
type SessionUpdate = unsafe extern "C" fn(usize) -> u8;
static ORIGINAL_SESSION_UPDATE: Function<SessionUpdate> = Function::new();

/// Engine helper (`0x171e7e0`) that registers the calling thread as `"Main Thread"`
/// (`entry+0x20 = 1`) in the lock-free thread registry `0x23268b0`.
const REGISTER_MAIN_THREAD: usize = 0x171e7e0;

/// Session command callback wired by `0x20f810` around `0x14ca360`.
const SESSION_COMMAND_CALLBACK: usize = 0x74c170;
const SESSION_CALLBACK_CTX: usize = 0x830;
const SESSION_CALLBACK_FN: usize = 0x838;
const SESSION_HANDLER: usize = 0x58;
const LOCAL_HANDLER_VTABLE: usize = 0x1d96178;
const LOCAL_HANDLER_QUEUE: usize = 0x118;
const LOCAL_HANDLER_LIST_COUNT: usize = 0xd8;
const TBB_QUEUE_HEAD: usize = 0x0;
const TBB_QUEUE_TAIL: usize = 0x80;
const TBB_QUEUE_INVALID: usize = 0x110;

/// World field toggled around mid-day frames (`0x769efb`, `0x769f24`).
const WORLD_IN_MID_DAY: usize = 0x1e18;
const IDLER_EVENTS: usize = 0x1208;
const EVENT_LIST_TAIL: usize = 0x08;
const EVENT_LIST_COUNT: usize = 0x10;
const EVENT_LIST_ITERATING: usize = 0x14;
// Corresponds to `MouseInput` (`core/native/src/objects/gui.rs`):
// `EVENT_ACTION` = `kind`, `EVENT_SUBTYPE` = `button`, `EVENT_KIND` = `device`.
const EVENT_ACTION: usize = 0x14;
const EVENT_SUBTYPE: usize = 0x18;
const EVENT_XREL: usize = 0x28;
const EVENT_YREL: usize = 0x2c;
const EVENT_KIND: usize = 0x50;
const EVENT_HANDLED: usize = 0x54;
const EVENT_PREV: usize = 0x58;
const EVENT_NEXT: usize = 0x60;
const EVENT_PENDING_DELETE: usize = 0x68;
const EVENT_NODE_SIZE: usize = 0x70;
const GUI_HOVERED: usize = 0x130;
const GUI_ELEMENT_ALLOWS_WHEEL: usize = 0x8a;

/// `CInGameIdler::CheckAutoSave` (`0x826bc0`), called at `0x8152e5` inside
/// `CInGameIdler::Update`: shows `"AUTOSAVING"` for one frame (`idler+0x59c`)
/// and then tail-calls `DO_AUTOSAVE` (`0x5cbb00`).
const AUTOSAVE_CHECK: usize = 0x826bc0;
type AutoSaveCheck = unsafe extern "C" fn(usize);
static ORIGINAL_AUTOSAVE_CHECK: Function<AutoSaveCheck> = Function::new();
const DO_AUTOSAVE: GameFunction<0> = GameFunction::at(DO_AUTOSAVE_RVA);
const SESSION_ACTIVE_A: usize = 0x54;
const SESSION_ACTIVE_B: usize = 0x55;
const IDLER_AUTOSAVE_REQUESTED: usize = 0x588;
const IDLER_AUTOSAVE_SHOWING: usize = 0x59c;
const SETTINGS_CLOUD_AUTOSAVE: usize = 0x289;

/// Predicate tested against each live, visible GUI owner returned by a live
/// scene hit-list query.
pub type GuiOwnerPredicate = fn(&Memory, usize) -> bool;

/// Read-only live GUI hit-test callback wired by `app` into `drawing`.
pub type HitListAnyOwnerAt = fn(&Memory, super::input::GameCursor, GuiOwnerPredicate) -> eu4_harmony_core_base::Result<bool>;

/// External callbacks wired once by `app` into the `drawing` coordinator.
pub struct DrawingHooks {
    /// OS main-thread callback polling live Lua `save_data` handlers right
    /// before dispatching a local autosave to the simulation thread.
    pub poll_save_data: fn(),
    /// Prepares GUI window ordering on the OS main thread while staging a
    /// prepared frame.
    pub prepare_scene: fn(&Memory) -> eu4_harmony_core_base::Result<()>,
    /// Refreshes GUI scene hit lists at `cursor` (`0x14e5e50` space) before a
    /// frame dispatches a pending mouse-wheel event when the cursor moved since
    /// the last prepared draw.
    pub prepare_scene_for_wheel: fn(&Memory, super::input::GameCursor) -> eu4_harmony_core_base::Result<()>,
    /// Returns the foremost live, visible GUI owner in the scene's prepared
    /// hit list, if any.
    pub hit_list_top_owner: fn(&Memory) -> eu4_harmony_core_base::Result<Option<usize>>,
    /// Evaluates live GUI hit-testing at `cursor` (`0x14e5e50` space) against
    /// the prepared `DRAW_LIST` without mutating scene state, returning whether
    /// any visible, live GUI owner under the cursor satisfies `matches`.
    pub hit_list_any_owner_at: HitListAnyOwnerAt,
}

static HOOKS: OnceLock<DrawingHooks> = OnceLock::new();

pub(crate) fn set_hooks(hooks: DrawingHooks) {
    let _ = HOOKS.set(hooks);
}

pub(crate) fn is_wired() -> bool {
    HOOKS.get().is_some()
}

fn prepare_scene_with(grow_font_pages: fn(), hooks: Option<&DrawingHooks>, m: &Memory) -> eu4_harmony_core_base::Result<()> {
    let Some(h) = hooks else {
        return Ok(());
    };
    grow_font_pages();
    (h.prepare_scene)(m)
}

/// Main-thread entry used by `drawing::staged` before staging a GUI scene:
/// grows font pages on the main thread, then prepares native window ordering.
fn prepare_scene(m: &Memory) -> eu4_harmony_core_base::Result<()> {
    prepare_scene_with(super::present::grow_font_pages, HOOKS.get(), m)
}

/// The in-game frame's call of its drawing: `mov rcx, r13; call 0x8183b0`,
/// `r13` the in-game idler.
const FRAME_DRAWS: usize = 0x815919;
const FRAME_DRAWN: usize = 0x815921;
/// The drawing, given the in-game idler.
const DRAWING: GameFunction<1> = GameFunction::at(0x8183b0);
/// In the drawing: `mov rax, [settings]`, where its first steps begin, and
/// where they end (`mov rcx, [r15 + 0x11f8]`).
const HEAD: usize = 0x8185e7;
const HEAD_GOES_ON: usize = 0x8185ee;
const HEAD_END: usize = 0x818661;
/// The settings' global, which the head's first instruction reads.
use eu4_harmony_core_native::objects::application::globals::SETTINGS;
const APP_IDLER: usize = 0x40;
const APP_QUITS: usize = 0x83;
const APP_FOCUS: usize = 0xb8;
const APP_PUMP_QUITS: usize = 0x2f8;
const APP_MINIMIZED: usize = 0x2f9;
const APP_SESSION: usize = 0x370;
const GRAPHICS_PRESENT_OK: usize = 0x530;
/// The console's debug country, whose values the debug text works out.
const DEBUG_COUNTRY: usize = 0x2340040;
/// First GUI scene pass walk gate (`0x14dd049`).
const GUI_WALK_GATE: usize = 0x14dd049;
const GUI_DRAW_LIST_CALL: usize = 0x14dd2b2;
/// The game's check for a frame inside a day (`0x769ea0`).
const FRAME_CHECK: usize = 0x769ea0;
type FrameCheck = unsafe extern "C" fn(usize, u8, usize, u32);
static ORIGINAL_FRAME_CHECK: Function<FrameCheck> = Function::new();
/// The camera's update (`0x109bee0`) and its frame-length load at `0x831192`
/// (`movss xmm0, [r14 + 0x1658]`) inside `CInGameIdler::HandleInput`.
const CAMERA_LENGTH: usize = 0x831192;
const CAMERA_LENGTH_TAKEN: usize = 0x83119b;
const CAMERA_UPDATE: GameFunction<5> = GameFunction::at(0x109bee0);
const IDLER_FRAME_LENGTH: usize = 0x1658;
const IDLER_MAP: usize = 0x11c0;
const MAP_LENGTH: usize = 0x8188f4;
const MAP_LENGTH_TAKEN: usize = 0x8188fd;
const IDLER_CAMERA_A: usize = 0x68;
const IDLER_CAMERA_B: usize = 0x60;
const IDLER_HOLDS_CAMERA: usize = 0x1b80;
const IDLER_HOLDS_CAMERA_2: usize = 0x3b0;

#[cfg(feature = "dev")]
pub fn main_draw_point(before: fn(&mut Call)) -> Point {
    Point::observe(DRAWING, "48 8b c4 48 89 58 08 55 56 57 41 54 41 55 41 56 41 57", "performance: main-thread drawing", 1, Some(before), None)
}

/// Dependency points required by [`on_app_frame_after`] and
/// [`next_unpaused_day_due`], installed unconditionally via [`super::present`]
/// even when the `drawing-thread` speed-up is routed to the game path.
pub(super) fn frame_pacing_points() -> Vec<Point> {
    vec![
        Point::keep(0x769fb7, "48 8b 87 70 03 00 00 48 8b 48 58", "session command handler pointer").uses(&[APP_SESSION, SESSION_HANDLER]),
        Point::method(LOCAL_HANDLER_VTABLE, 0x0, 0x15800d0, "local command handler vtable"),
        Point::keep(0x14c2692, "80 bf f9 02 00 00 00 74 18", "the frame's minimized check").uses(&[APP_MINIMIZED]),
        Point::keep(0x14c2dd0, "44 38 b6 f8 02 00 00 75 48", "the run's loop, the pump's quit").uses(&[APP_PUMP_QUITS]),
        Point::keep(0x14c2e18, "44 38 b6 83 00 00 00 74 af", "the run's loop, the quit").uses(&[APP_QUITS]),
    ]
}

fn points() -> Vec<Point> {
    vec![
        Point::method(MAP_MANAGER, INGAME_FRAME_SLOT, INGAME_FRAME, "in-game idler frame")
            .redirected(ingame_frame_hook as *const () as usize, &ORIGINAL_INGAME_FRAME),
        Point::replace(
            SESSION_UPDATE,
            "48 89 5c 24 08 48 89 74 24 18 48 89 7c 24 20 55",
            "session update",
            session_update_hook as SessionUpdate,
            &ORIGINAL_SESSION_UPDATE,
        ),
        Point::replace(
            FRAME_CHECK,
            "48 8b c4 48 89 58 10 4c 89 40 18 55 56 57 41 54",
            "the check for a frame inside a day",
            frame_check_hook as FrameCheck,
            &ORIGINAL_FRAME_CHECK,
        ),
        Point::keep(REGISTER_MAIN_THREAD, "40 53 48 83 ec 20 48 8d 54 24 30 c6 05 12 83 d3", "register thread as main thread in engine registry"),
        Point::keep(
            0x20f847,
            "48 89 88 30 08 00 00 48 8d 0d 1b c9 53 00 eb 0d 48 c7 80 30 08 00 00 00 00 00 00 33 c9 48 89 88 38 08 00 00",
            "session command callback setup",
        )
        .uses(&[SESSION_CALLBACK_CTX, SESSION_COMMAND_CALLBACK, SESSION_CALLBACK_FN]),
        Point::keep(0x769efb, "c6 81 18 1e 00 00 01", "world mid-day frame flag").uses(&[WORLD_IN_MID_DAY]),
        Point::keep(0x831005, "4c 8d b9 08 12 00 00 49 8b 17", "in-game idler event list").uses(&[IDLER_EVENTS]),
        Point::keep(0x109e7a1, "8b 43 50 85 c0 75 3d 8b 43 18 83 f8 04", "camera input event kind and wheel subtype").uses(&[EVENT_KIND, EVENT_SUBTYPE]),
        Point::keep(
            0x109e7e5,
            "83 f8 01 75 54 8b 03 85 c0 74 4e 83 7b 08 ff 74 48 3d 52 00 00 40",
            "camera input keyboard event arrow-key check",
        ),
        Point::keep(0x109e83e, "48 8b 43 60 48 8b d8", "camera input event list next pointer").uses(&[EVENT_NEXT]),
        Point::keep(0x10a87f0, "83 7b 50 00 0f 85 fc 00 00 00 83 7b 14 01", "mouse-motion event kind and action check").uses(&[EVENT_KIND, EVENT_ACTION]),
        Point::keep(
            0x109e867,
            "f6 41 54 01 74 41 80 7f 14 00 74 06 c6 41 68 01 eb 35 48 8b 41 58 48 85 c0 74 04 48 89 58 60 48 85 db 74 04 48 89 43 58 48 3b 0f 75 03 48 89 1f 48 3b 4f 08 75 04 48 89 47 08 ba 70 00 00 00 e8 45 ac 69 00 ff 4f 10",
            "idler event list unlink, iterating guard, pending-delete flag, node size, and count decrement",
        )
        .uses(&[EVENT_HANDLED, EVENT_LIST_ITERATING, EVENT_PENDING_DELETE, EVENT_PREV, EVENT_NEXT, EVENT_LIST_TAIL, EVENT_NODE_SIZE, EVENT_LIST_COUNT]),
        // In `0x1569c70` (`SDL_MOUSEMOTION`), `[rsp+0x50]` is the stack-built
        // `SInputEvent` passed to the idler queue (`lea rdx, [rsp+0x50]` at
        // `0x156a3b7`, with `rbp = rsp + 0x100`): `[rsp+0x3c..0x4c]` loads
        // `(x, y, xrel, yrel)` from SDL, `[rsp+0x7c]` stores `yrel` (`+0x2c`),
        // `[rsp+0x74]` stores `(y, xrel)` (`+0x24`, `+0x28`), `[rbp-0x60]`
        // zeroes `kind` (`+0x50`), and `[rbp-0x5c]` zeroes `u16 handled`
        // (`+0x54`), split cleanly around `0x156a3a3` (`speed::alert_refresh`).
        Point::keep(
            0x156a389,
            "48 8b 45 78 48 89 44 24 3c 48 8b 45 f8 48 89 44 24 44 8b 44 24 48 89 44 24 7c",
            "SDL mouse-motion x/y/xrel/yrel load and yrel store at event+0x2c",
        ),
        Point::keep(
            0x156a3b1,
            "f2 0f 10 4c 24 40 48 8d 54 24 50 49 8b 06 0f 57 c0 f3 0f 7f 44 24 50 49 8b ce c6 44 24 60 00 0f 10 44 24 30 4c 89 65 80 f2 0f 11 4c 24 74 0f 11 44 24 64 44 89 65 98 66 0f 6f 05 10 77 85 00 f3 0f 7f 45 88 44 89 65 a0 66 44 89 65 a4 c6 45 a6 00",
            "SDL mouse-motion xrel/action/button stores and zeroing of kind and u16 handled",
        ),
        Point::keep(0x109ebf6, "48 8b 05 f3 a8 2a 01 48 8b 88 30 01 00 00 48 85 c9 74 0b 38 91 8a 00 00 00", "hovered GUI element wheel guard")
            .uses(&[GUI_MANAGER, GUI_HOVERED, GUI_ELEMENT_ALLOWS_WHEEL]),
        Point::keep(0x15801e0, "48 8b 95 18 01 00 00 48 8b 8a 80 00 00 00 90 4c 8b 02 90 48 8b 82 80 00", "local command handler concurrent queue")
            .uses(&[LOCAL_HANDLER_QUEUE, TBB_QUEUE_TAIL, TBB_QUEUE_HEAD]),
        Point::keep(0x1580200, "48 8b 82 10 01 00 00 90 49 03 c0 48 3b c8", "local command handler concurrent queue invalid count")
            .uses(&[TBB_QUEUE_INVALID]),
        Point::keep(0x158030b, "8b 95 d8 00 00 00 48 89 85 d0 00 00", "local command handler queued list count").uses(&[LOCAL_HANDLER_LIST_COUNT]),
        Point::replace(
            AUTOSAVE_CHECK,
            "48 8b 81 30 03 00 00 48 8b 90 70 03 00 00 80 7a 54 00 75 15 80 7a 55 00",
            "in-game autosave check",
            autosave_check_hook as AutoSaveCheck,
            &ORIGINAL_AUTOSAVE_CHECK,
        )
        .uses(&[eu4_harmony_core_native::objects::application::idler::APPLICATION, APP_SESSION, SESSION_ACTIVE_A, SESSION_ACTIVE_B]),
        Point::keep(
            0x826be9,
            "80 b9 88 05 00 00 00 74 24 80 b9 9c 05 00 00 00 75 08 c6 81 9c 05 00 00 01 c3 c6 81 88 05 00 00 00 c6 81 9c 05 00 00 00 e9 ea 4e da ff c3",
            "in-game autosave flags and tail-call",
        )
        .uses(&[IDLER_AUTOSAVE_REQUESTED, IDLER_AUTOSAVE_SHOWING]),
        Point::keep(DO_AUTOSAVE, DO_AUTOSAVE_BYTES, "autosave runner"),
        Point::keep(0x5cbb4c, "48 8b 05 95 02 e6 01 44 38 b0 89 02 00 00 74 24", "autosave cloud setting check")
            .uses(&[SETTINGS, SETTINGS_CLOUD_AUTOSAVE]),
        Point::mid_hook(FRAME_DRAWS, "49 8b cd e8 8f 2a 00 00", "the in-game frame calls its drawing", &FRAME_DRAWS_HOOK),
        Point::keep(DRAWING, "48 8b c4 48 89 58 08 55 56 57 41 54 41 55 41 56 41 57", "the in-game frame's drawing"),
        Point::keep(
            0x14ddc40,
            "40 53 48 83 ec 20 80 b9 30 05 00 00 00 48 8b d9 74 16 48 8b 05 a7 36 af 00 48 8b 89 88 00 00 00 ff d0 88 83 30 05 00 00 48 83 c4 20 5b c3",
            "the map's Present wrapper returns immediately after Present",
        ),
        Point::keep(
            0x81aa86,
            "49 8b 8f c0 11 00 00 e8 ae 31 cc 00 66 41 c7 87 08 16 00 00 00 00 49 8b 8f f8 11 00 00 48 8b 01 ff 50 28 0f 57 c9 f2 0f 5a c8 f3 0f 11 0d 48 e4 c3 01",
            "the in-game drawing's post-Present tail touches only drawing-private timing state",
        ),
        Point::mid_hook(HEAD, "48 8b 05 fa 37 c1 01", "the drawing's first steps", &HEAD_HOOK).uses(&[SETTINGS]),
        Point::keep(HEAD_END, "49 8b 8f f8 11 00 00", "where the drawing's first steps end"),
        Point::keep(0x818aff, "48 8b 0d 3a 75 b2 01", "the debug text's country").uses(&[DEBUG_COUNTRY]),
        Point::mid_hook(CAMERA_LENGTH, "f3 41 0f 10 86 58 16 00 00", "the frame's length the camera's update is given", &CAMERA_LENGTH_HOOK)
            .uses(&[IDLER_FRAME_LENGTH]),
        Point::keep(CAMERA_LENGTH_TAKEN, "f3 0f 11 44 24 20", "the camera's update's frame length stored"),
        Point::mid_hook(MAP_LENGTH, "f3 41 0f 10 9f 58 16 00 00", "the frame's length the 3D map is given", &MAP_LENGTH_HOOK).uses(&[IDLER_FRAME_LENGTH]),
        Point::keep(MAP_LENGTH_TAKEN, "4d 8b 87 00 12 00 00", "the camera the 3D map is given"),
        Point::keep(CAMERA_UPDATE, "48 89 5c 24 08 57 48 83 ec 70", "the camera's update"),
        Point::keep(0x831137, "49 8b 8e 80 1b 00 00 80 79 18 00", "what holds the camera, first").uses(&[IDLER_HOLDS_CAMERA]),
        Point::keep(0x831144, "49 8b 86 b0 03 00 00 80 b8 c8 00 00 00 00", "what holds the camera, second").uses(&[IDLER_HOLDS_CAMERA_2]),
        Point::keep(0x831154, "80 3d f4 ed b0 01 00", "the other camera's switch").uses(&[OTHER_CAMERA]),
        Point::keep(
            0x14c26b3,
            "48 8b 0d fe 6d e8 00 b0 01 0f 29 7c 24 50 48 85 c9 74 07 0f b6 81 30 05 00 00",
            "the frame's Present status check",
        )
        .uses(&[GRAPHICS_GLOBAL, GRAPHICS_PRESENT_OK]),
        Point::mid_hook(IDLER_SWITCH, "48 8d 5f 78 48 3b de", "the application switches its idler", &IDLER_SWITCH_HOOK),
        Point::keep(IDLER_SWITCH_GOES_ON, "74 19 48 8b 06", "the idler switch goes on"),
        Point::mid_hook(GUI_WALK_GATE, "49 8b ce e8 3f ff ff ff", "the first GUI scene's list walk gate", &GUI_WALK_GATE_HOOK),
        Point::keep(GUI_DRAW_LIST_CALL, "48 8b d7 49 8b ce", "the first GUI scene's prepared list drawn"),
        Point::keep(SETUP_RENDER_STATE, "48 89 5c 24 08 57 48 83 ec 20 48 8b f9 48 8d 91 bc 25 03 00", "GUI render state setup"),
    ]
    .into_iter()
    .chain(prepare::points())
    .chain(marks::points())
    .chain(crossings::points())
    .chain(parallel::points())
    .chain(deferred::points())
    .chain(tooltip::points())
    .chain(icons::points())
    .chain(slides::points())
    .chain(animations::points())
    .collect()
}

const IDLER_SWITCH: usize = 0x14c2839;
const IDLER_SWITCH_GOES_ON: usize = 0x14c2840;

mid_hook! {
    IDLER_SWITCH_HOOK(ctx) -> Done = IDLER_SWITCH_GOES_ON => {
        idler_switches();
        let rbx = ctx.rdi.wrapping_add(0x78);
        ctx.rbx = rbx;
        ctx.set_zf(rbx == ctx.rsi);
        Exit::Done
    }
}

/// Thread ID currently executing a prepared concurrent/L1 `0x8183b0` draw
/// (either `main_thread()` or `0`). Checked by `HEAD_HOOK` and `MAP_LENGTH_HOOK`.
static PREPARED_DRAW_THREAD: AtomicU32 = AtomicU32::new(0);
/// Non-zero while the OS main thread is inside a concurrent L1 or prepared-draw
/// presentation section holding `PresentationLock` (covering `move_camera_l1`,
/// L1 icon/tooltip/slide updates, `flush_textures`, and `0x8183b0`), so
/// `LOCK_ORDER` learns every game lock taken concurrently with simulation.
static PRESENTATION_LOCK_LEARNING: AtomicU32 = AtomicU32::new(0);
/// Frame delta in seconds (`f32::to_bits()`) fed to `0x10a59a0` during
/// prepared/L1 draws.
static DRAWING_LENGTH: AtomicU32 = AtomicU32::new(0);
/// Non-zero while `CAMERA_LENGTH_HOOK` should replace `[r14 + 0x1658]` with
/// `CAMERA_LENGTH_VALUE` (wall-clock `dt` since the previous camera update).
static CAMERA_LENGTH_OVERRIDE: AtomicU32 = AtomicU32::new(0);
/// Wall-clock delta in seconds (`f32::to_bits()`) fed to `0x109bee0` on full
/// and L2 frames so camera pan/zoom speed stays strictly 1.0x wall-clock time.
static CAMERA_LENGTH_VALUE: AtomicU32 = AtomicU32::new(0);
/// Set by `CAMERA_LENGTH_HOOK` whenever `CInGameIdler::HandleInput` actually
/// reaches `0x831192` (`CAMERA_UPDATE`); if false when `FrameDtGuards` drops
/// (e.g. unfocused window or modal blocking the camera), `CAMERA_CLOCK` resets
/// instead of crediting phantom unpresented `dt`.
static CAMERA_LENGTH_CONSUMED: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Coordinates main-thread frame turns (L1/L2/full), L1 camera routing,
    /// pacing policy, and re-entrant hook state.
    static TURN: FrameTurnCoordinator = FrameTurnCoordinator::new(Instant::now());
    /// Tracks main-thread frame-time delta and periodic log counters.
    static MAIN_LOOP: RefCell<MainLoopState> = RefCell::new(MainLoopState::new());
}

struct MainLoopState {
    last_frame: Instant,
    logged: Instant,
    last_l1_drawn: u64,
    last_full_drawn: u64,
    frame_times: stats::FrameTimeStats,
}

impl MainLoopState {
    fn new() -> Self {
        let now = Instant::now();
        Self { last_frame: now, logged: now, last_l1_drawn: 0, last_full_drawn: 0, frame_times: stats::FrameTimeStats::new() }
    }
}

/// RAII scope marking the OS main thread as executing concurrent presentation
/// work under `PresentationLock` so `LOCK_ORDER` records every game lock it
/// acquires (including `move_camera_l1`, L1 updates, and draw).
struct LearnLocksGuard(u32);

impl LearnLocksGuard {
    fn enter() -> Self {
        let prev = PRESENTATION_LOCK_LEARNING.swap(eu4_harmony_core_base::thread_id(), Ordering::AcqRel);
        Self(prev)
    }
}

impl Drop for LearnLocksGuard {
    fn drop(&mut self) {
        PRESENTATION_LOCK_LEARNING.store(self.0, Ordering::Release);
    }
}

mid_hook! {
    GUI_WALK_GATE_HOOK(ctx) -> Walk = GuiScene::FIRST_SCENE_WALK_START, Draw = GUI_DRAW_LIST_CALL => {
        let setup: unsafe extern "C" fn(usize) =
            unsafe { std::mem::transmute(eu4_harmony_core_native::hooked_memory().at(SETUP_RENDER_STATE.rva())) };
        ctx.rcx = ctx.r14;
        unsafe { setup(ctx.r14) };
        if let Some(scene) = GuiScene::from_addr(ctx.r14) {
            if reuse_gui_lists(scene) {
                ctx.rdi = scene.draw_list().addr();
                return Exit::Draw;
            }
        }
        Exit::Walk
    }
}

fn reuse_gui_lists(scene: GuiScene) -> bool {
    if !is_prepared_draw() {
        return false;
    }
    let m = eu4_harmony_core_native::hooked_memory();
    let other_camera = m.u8(m.at(OTHER_CAMERA)).is_ok_and(|b| b != 0);
    staged::can_reuse_gui_lists(scene, other_camera)
}

mid_hook! {
    CAMERA_LENGTH_HOOK(ctx) -> Done = CAMERA_LENGTH_TAKEN => {
        CAMERA_LENGTH_CONSUMED.store(true, Ordering::Relaxed);
        let bits = if CAMERA_LENGTH_OVERRIDE.load(Ordering::Relaxed) != 0 {
            CAMERA_LENGTH_VALUE.load(Ordering::Relaxed)
        } else {
            unsafe { *((ctx.r14 + IDLER_FRAME_LENGTH) as *const u32) }
        };
        ctx.set_xmm_f32(0, f32::from_bits(bits));
        Exit::Done
    }
}

mid_hook! {
    MAP_LENGTH_HOOK(ctx) -> Done = MAP_LENGTH_TAKEN => {
        let bits = if is_prepared_draw() {
            DRAWING_LENGTH.load(Ordering::Relaxed)
        } else {
            unsafe { *((ctx.r15 + IDLER_FRAME_LENGTH) as *const u32) }
        };
        ctx.set_xmm_f32(3, f32::from_bits(bits));
        Exit::Done
    }
}

mid_hook! {
    FRAME_DRAWS_HOOK(ctx) -> Done = FRAME_DRAWN => {
        frame_draws(ctx.r13);
        Exit::Done
    }
}

mid_hook! {
    HEAD_HOOK(ctx) -> GoesOn = HEAD_GOES_ON, End = HEAD_END => {
        if is_prepared_draw() {
            return Exit::End;
        }
        ctx.rax = unsafe { *(eu4_harmony_core_native::hooked_memory().at(SETTINGS) as *const usize) };
        Exit::GoesOn
    }
}

static GATE: TwoThreadGate = TwoThreadGate::new();
static PACING: FrameRateConfig = FrameRateConfig::new();

struct DrawingStats {
    l1_drawn: AtomicU64,
    l1_skipped: AtomicU64,
    l1_held_no_draw: AtomicU64,
    full_drawn: AtomicU64,
    inline_drawn: AtomicU64,
    async_saves: AtomicU64,
}

impl DrawingStats {
    const fn new() -> Self {
        Self {
            l1_drawn: AtomicU64::new(0),
            l1_skipped: AtomicU64::new(0),
            l1_held_no_draw: AtomicU64::new(0),
            full_drawn: AtomicU64::new(0),
            inline_drawn: AtomicU64::new(0),
            async_saves: AtomicU64::new(0),
        }
    }
}

static STATS: DrawingStats = DrawingStats::new();
static PRESENT_TIMING: stats::PresentTiming = stats::PresentTiming::new();

/// Records the wall-clock duration of one main-thread Direct3D 9 `Present`
/// call for the periodic `drawing:` log summary.
pub(super) fn record_present_duration(elapsed: Duration) {
    PRESENT_TIMING.record(elapsed);
}

/// Records the completion timestamp of one main-thread `Present` call into the
/// zero-allocation frame-interval histogram.
pub(super) fn note_main_present(now: Instant) {
    MAIN_LOOP.with(|s| {
        if let Ok(mut state) = s.try_borrow_mut() {
            state.frame_times.note_present(now);
        }
    });
}

fn sim_holds() -> bool {
    GATE.sim_holds_presentation()
}

pub fn main_holds() -> bool {
    GATE.main_holds_presentation()
}

/// Whether the simulation thread currently holds `PresentationLock` (for
/// write-watch classification).
#[cfg(feature = "dev")]
pub fn sim_holds_presentation() -> bool {
    GATE.sim_holds_presentation()
}

/// Whether the current main-thread operation excludes concurrent simulation
/// presentation crossings.
pub fn main_owns_presentation() -> bool {
    on_main() && (!drawing_on() || main_holds())
}

fn drawing_on() -> bool {
    PACING.is_running()
}

fn on_main() -> bool {
    eu4_harmony_core_base::is_main_thread()
}

fn on_sim() -> bool {
    eu4_harmony_core_base::is_sim_thread()
}

/// Whether the current thread is executing simulation work off the OS main
/// thread (`ThreadRole::Simulation` or `ThreadRole::SimParallelWorker`) while
/// the simulation thread owns the world (`SimPhase::Running`).
///
/// Main-thread parallel workers (`ThreadRole::MainParallelWorker`) and
/// unrelated asynchronous background threads (`ThreadRole::Background`) return
/// `false` without taking simulation crossings or presentation locks.
fn on_sim_work() -> bool {
    drawing_on() && eu4_harmony_core_base::current_thread_role().in_simulation_domain() && GATE.is_sim_running()
}

/// Whether the current thread is executing an already-prepared (`0x8183b0`)
/// draw pass (either right after releasing `WorldGate` on a full/L2 frame, or
/// on an L1 presentation-only frame).
pub fn is_prepared_draw() -> bool {
    let tid = PREPARED_DRAW_THREAD.load(Ordering::Acquire);
    tid != 0 && tid == eu4_harmony_core_base::thread_id()
}

/// Whether the OS main thread may safely grow a committed font page texture
/// inline (`CreateTexture` / `ColorFill` / `StretchRect` + `font.page_size` /
/// `text_keys` update): requires being outside any active D3D9
/// `BeginScene..EndScene` pair and outside a prepared/L1 draw pass (where
/// `SimJob` may run concurrently without `WorldGate`).
pub fn can_grow_font_page_inline() -> bool {
    !is_prepared_draw() && !crossings::in_main_scene()
}

/// Whether the current OS main thread is inside a concurrent presentation
/// section holding `PresentationLock` whose acquired game locks must be
/// recorded in `LOCK_ORDER`.
pub(super) fn is_learning_presentation_locks() -> bool {
    let tid = PRESENTATION_LOCK_LEARNING.load(Ordering::Acquire);
    tid != 0 && tid == eu4_harmony_core_base::thread_id()
}

/// Acquires `PresentationLock` on the simulation thread (released by
/// [`day_ends`]) before touching UI/pause state during remote-control `advance`.
pub fn cross_presentation_for_sim() {
    if on_sim() && drawing_on() && !sim_holds() {
        let _ = GATE.sim_cross_presentation();
    }
}

/// Whether at least one simulation-deferred event (`0x828c00`) is waiting to
/// open a `CEventWindow` on the OS main thread at frame preparation.
pub fn has_deferred_events() -> bool {
    deferred::has_deferred_events()
}

fn recording_icons() -> bool {
    TURN.with(FrameTurnCoordinator::recording_icons)
}

/// Signals that discrete L2 input (mouse click, non-arrow key press, or
/// scrollable GUI wheel) arrived on the OS main thread and needs a cooperative
/// mid-day yield if simulation is currently running.
pub fn request_l2_yield() {
    if drawing_on() {
        GATE.request_l2_input();
    }
}

static SIM_SPAWNED: AtomicBool = AtomicBool::new(false);
static SIM_HANDLE: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);
static STOPPED_ONCE: AtomicBool = AtomicBool::new(false);

/// Configures frame-rate pacing and starts the simulation thread the first time
/// the speed-up is enabled.
pub fn set(frame_rate_limit: eu4_harmony_core_base::settings::FrameRateLimit) {
    use eu4_harmony_core_base::settings::FrameRateLimit;
    let on = !eu4_harmony_core_native::speed_up::game_path(&SPEED_UP);
    let limit = match frame_rate_limit {
        FrameRateLimit::Hz(r) if !eu4_harmony_core_base::settings::FRAME_RATE_BOUNDS.contains(&r) => FrameRateLimit::Display,
        other => other,
    };
    let display_rate = if matches!(limit, FrameRateLimit::Display) { super::d3d9::display_refresh_rate() } else { 0 };
    PACING.set_limit(limit, display_rate);
    PACING.set_on(on);
    if on && !PACING.is_stopped() && SIM_SPAWNED.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok() {
        // Seed long-lived heap locks on the OS main thread before the
        // simulation thread exists so `LOCK_ORDER` keeps a single writer.
        if let Some(m) = eu4_harmony_core_native::memory() {
            crossings::seed_persistent_locks(m);
        }
        let spawned = std::thread::Builder::new()
            .name("eu4-harmony simulation".into())
            .stack_size(32 << 20)
            .spawn(|| eu4_harmony_core_base::guarded("simulation thread", run_sim));
        match spawned {
            Ok(handle) => {
                *SIM_HANDLE.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
            }
            Err(e) => {
                SIM_SPAWNED.store(false, Ordering::Release);
                log!("drawing: no simulation thread ({e}): simulation stays on the main thread");
                PACING.set_on(false);
            }
        }
    }
    let where_sim = if on { "off the main thread" } else { "on the main thread" };
    match limit {
        FrameRateLimit::Display => log!("drawing: simulation {where_sim}, presentation at the display's refresh rate"),
        FrameRateLimit::Hz(rate) => log!("drawing: simulation {where_sim}, presentation up to {rate} frames a second"),
        FrameRateLimit::Unlimited => log!("drawing: simulation {where_sim}, presentation unlimited"),
    }
}

/// Dedicated single-player simulation thread entry point.
fn run_sim() {
    let m = eu4_harmony_core_native::hooked_memory();
    // Register this thread in the game's lock-free thread registry (`0x23268b0`)
    // so `CSession::Update` (`0x14ca360`) accepts it as an authorized simulation
    // thread, then keep OS thread priority at Normal so the OS main thread
    // (Above Normal) always wins scheduling for Win32 input and presentation.
    let register: unsafe extern "C" fn() = unsafe { std::mem::transmute(m.at(REGISTER_MAIN_THREAD)) };
    unsafe { register() };
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_NORMAL};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_NORMAL);
    }
    eu4_harmony_core_base::set_sim_thread(eu4_harmony_core_base::thread_id());
    log!("drawing: simulation thread started (tid {})", eu4_harmony_core_base::thread_id());

    while let Some(job) = GATE.sim_take_job() {
        if job.run_autosave {
            let save_fn: unsafe extern "C" fn() = unsafe { std::mem::transmute(m.at(DO_AUTOSAVE.rva())) };
            unsafe { save_fn() };
            STATS.async_saves.fetch_add(1, Ordering::Relaxed);
            GATE.sim_release_crossing();
        }
        if job.run_session_update {
            run_session_update_on_sim(&m, job);
        }
        eu4_harmony_core_base::threads::clear_work_sets(eu4_harmony_core_base::WorkSetDomain::Simulation);
        GATE.sim_finish_job();
    }

    eu4_harmony_core_base::set_sim_thread(0);
    log!("drawing: simulation thread exited");
}

/// Runs the `CSession::Update` slice of `0x20f810` on the simulation thread,
/// matching `0x20f81d..0x20f8a4` verbatim while holding the world lock.
fn run_session_update_on_sim(m: &Memory, job: SimJob) {
    let session = job.session;
    if session == 0 {
        return;
    }
    let rand_flag_at = m.at(RANDOM_FORBIDDEN);
    let saved_rand = m.u8(rand_flag_at).unwrap_or(1);
    let _ = m.write(rand_flag_at, &[0]);

    let world = World::current(m).ok().flatten().map_or(0, World::addr);
    let callback = if world != 0 { m.at(SESSION_COMMAND_CALLBACK) } else { 0 };
    let _ = m.write(session + SESSION_CALLBACK_CTX, &world.to_le_bytes());
    let _ = m.write(session + SESSION_CALLBACK_FN, &callback.to_le_bytes());

    unsafe {
        ORIGINAL_SESSION_UPDATE.get()(session);
    }

    if World::current(m).ok().flatten().is_some() {
        let zero = 0usize.to_le_bytes();
        let _ = m.write(session + SESSION_CALLBACK_CTX, &zero);
        let _ = m.write(session + SESSION_CALLBACK_FN, &zero);
    }
    let _ = m.write(rand_flag_at, &[saved_rand]);
}

/// Hook on `CInGameIdler::CheckAutoSave` (`0x826bc0`).
///
/// - During a mid-day L2 yielded frame (`is_normal = 0`), returns immediately
///   without clearing the autosave flags so the save never stalls L2 input and
///   instead runs cleanly at the imminent day boundary.
/// - During an unpaused single-player day-boundary frame on desktop Windows,
///   when Frame 2 of a **local** autosave (regular or ironman) is ready, clears
///   the flags, polls live Lua `save_data` on the OS main thread, and hands the
///   actual `0x5cbb00` serialization/file write to the simulation thread.
#[called_by_game]
unsafe extern "C" fn autosave_check_hook(idler: usize) {
    if on_main() {
        let action = TURN.with(|t| {
            t.on_autosave_check(|| {
                let m = eu4_harmony_core_native::hooked_memory();
                let Some(idler_obj) = InGameIdler::from_addr(idler) else {
                    return false;
                };
                if should_offload_local_autosave(&m, idler_obj) {
                    let _ = m.write(idler_obj.addr() + IDLER_AUTOSAVE_REQUESTED, &[0]);
                    let _ = m.write(idler_obj.addr() + IDLER_AUTOSAVE_SHOWING, &[0]);
                    true
                } else {
                    false
                }
            })
        });
        if matches!(action, AutosaveCheckAction::DeferMidDay | AutosaveCheckAction::Offloaded) {
            return;
        }
    }
    unsafe { ORIGINAL_AUTOSAVE_CHECK.get()(idler) };
}

fn should_offload_local_autosave(m: &Memory, idler: InGameIdler) -> bool {
    if single_player_session(m, idler).is_none() || is_game_paused(m, idler) {
        return false;
    }
    let Ok(Some(app)) = idler.application(m) else {
        return false;
    };
    let Ok(session) = m.ptr(app.addr() + APP_SESSION) else {
        return false;
    };
    if session == 0 {
        return false;
    }
    let active = m.u8(session + SESSION_ACTIVE_A).is_ok_and(|b| b != 0) || m.u8(session + SESSION_ACTIVE_B).is_ok_and(|b| b != 0);
    if !active {
        return false;
    }
    if m.u8(idler.addr() + IDLER_AUTOSAVE_REQUESTED).unwrap_or(0) == 0 || m.u8(idler.addr() + IDLER_AUTOSAVE_SHOWING).unwrap_or(0) == 0 {
        return false;
    }
    // Tablet mode (`OTHER_CAMERA != 0`) draws/presents inside `0x470980`.
    if m.u8(m.at(OTHER_CAMERA)).unwrap_or(1) != 0 {
        return false;
    }
    let Ok(Some(world)) = World::current(m) else {
        return false;
    };
    if world.ironman(m).unwrap_or(false) {
        world.cloud_ironman(m).is_ok_and(|cloud| !cloud)
    } else {
        m.ptr(m.at(SETTINGS)).and_then(|s| if s == 0 { Ok(1) } else { m.u8(s + SETTINGS_CLOUD_AUTOSAVE) }).is_ok_and(|b| b == 0)
    }
}

/// Hook on `CSession::Update` (`0x14ca360`). When the OS main thread is running
/// a full single-player frame while unpaused, skips inline command execution so
/// `0x20f810` still performs its texture-cache and achievement tail on the main
/// thread while the simulation thread executes `0x14ca360` concurrently once
/// the main thread releases `WorldGate`.
#[called_by_game]
unsafe extern "C" fn session_update_hook(session: usize) -> u8 {
    if on_main() && TURN.with(FrameTurnCoordinator::should_skip_session_update) {
        return 1;
    }
    unsafe { ORIGINAL_SESSION_UPDATE.get()(session) }
}

/// Hook on `CWorld::CheckFrame` (`0x769ea0`).
///
/// On the simulation thread:
/// - releases any crossing presentation lock;
/// - fast-paths out on a single atomic load when no L2 input is waiting;
/// - otherwise parks outside `WorldGate` and `PresentationLock` while the OS
///   main thread runs one `is_normal = 0` L2 frame.
#[called_by_game]
unsafe extern "C" fn frame_check_hook(world: usize, flag: u8, third: usize, fourth: u32) {
    eu4_harmony_core_native::probes::frame_check_before();
    if on_sim() {
        GATE.sim_frame_check();
        eu4_harmony_core_native::probes::frame_check_after();
        return;
    }
    unsafe { ORIGINAL_FRAME_CHECK.get()(world, flag, third, fourth) };
    eu4_harmony_core_native::probes::frame_check_after();
}

#[cfg(feature = "dev")]
static DISABLE_SIM_OFFLOAD: AtomicBool = AtomicBool::new(false);

/// Disables offloading single-player `CSession::Update` to the simulation
/// thread so process-wide main-thread dev tools (`[crossings] enabled = true`)
/// can protect graphics code pages without racing concurrent L1 drawing while
/// still keeping `frame_check_hook` (`0x769ea0`) active for day stretches.
#[cfg(feature = "dev")]
pub fn set_disable_sim_offload(disabled: bool) {
    DISABLE_SIM_OFFLOAD.store(disabled, Ordering::Release);
}

/// Enables logging deduplicated call stacks whenever the simulation thread hits
/// a low-level renderer fallback (`RENDERER_TABLE` / `BeginScene`) without
/// already holding the presentation lock from an enclosing high-level crossing.
#[cfg(feature = "dev")]
pub fn set_log_renderer_fallbacks(enabled: bool) {
    crossings::set_log_renderer_fallbacks(enabled);
}

/// Checks whether the current session is single-player with the native local
/// command handler (`0x1d96178`), returning `(app, session)`.
fn live_single_player_session(m: &Memory, idler: InGameIdler) -> Option<(usize, usize)> {
    let world = World::current(m).ok()??;
    if world.multiplayer(m).ok()? != 0 {
        return None;
    }
    let app = Application::current(m).ok()??;
    if [APP_QUITS, APP_PUMP_QUITS, APP_MINIMIZED].iter().any(|&at| m.u8(app.addr() + at).is_ok_and(|b| b != 0)) {
        return None;
    }
    if idler.r#return(m).is_ok_and(|r| r) {
        return None;
    }
    let session = m.ptr(app.addr() + APP_SESSION).ok().filter(|&s| s != 0)?;
    let handler = m.ptr(session + SESSION_HANDLER).ok().filter(|&h| h != 0)?;
    let vtable = m.ptr(handler).ok()?;
    if vtable != m.at(LOCAL_HANDLER_VTABLE) {
        return None;
    }
    Some((app.addr(), session))
}

/// Checks whether the current single-player session may offload simulation work
/// off the main thread.
fn single_player_session(m: &Memory, idler: InGameIdler) -> Option<(usize, usize)> {
    #[cfg(feature = "dev")]
    if DISABLE_SIM_OFFLOAD.load(Ordering::Acquire) {
        return None;
    }
    live_single_player_session(m, idler)
}

/// Whether the single-player session is currently paused (player pause or
/// pausing popup).
fn is_game_paused(m: &Memory, idler: InGameIdler) -> bool {
    let Ok(Some(pause)) = idler.pause(m) else {
        return true;
    };
    let query: unsafe extern "C" fn(usize) -> u8 = unsafe { std::mem::transmute(m.at(PAUSE_QUERY.rva())) };
    unsafe { query(pause.addr()) != 0 }
}

/// Lock-free read of the local command handler's `tbb::concurrent_queue` and
/// staging list (`0x15801e0..0x158020e`, `0x158030b`) to check whether any
/// command (`DailyTick` or player/AI order) is queued.
fn local_command_queue_nonempty(m: &Memory, session: usize) -> bool {
    let Ok(handler) = m.ptr(session + SESSION_HANDLER) else {
        return false;
    };
    if handler == 0 {
        return false;
    }
    if m.u32(handler + LOCAL_HANDLER_LIST_COUNT).is_ok_and(|n| n > 0) {
        return true;
    }
    let Ok(queue) = m.ptr(handler + LOCAL_HANDLER_QUEUE) else {
        return false;
    };
    if queue == 0 {
        return false;
    }
    let Ok(tail1) = m.u64(queue + TBB_QUEUE_TAIL) else {
        return false;
    };
    let Ok(head) = m.u64(queue + TBB_QUEUE_HEAD) else {
        return false;
    };
    let Ok(tail2) = m.u64(queue + TBB_QUEUE_TAIL) else {
        return false;
    };
    if tail1 != tail2 {
        return true;
    }
    let Ok(invalid) = m.u64(queue + TBB_QUEUE_INVALID) else {
        return false;
    };
    tail1 != head.wrapping_add(invalid)
}

/// Replacement for `CInGameIdler::Update` (`0x1cb8460` vtable slot `+0x20`,
/// `0x8137c0`). Dispatches between:
/// - **L1 presentation-only frame** when the simulation thread is running and
///   no discrete L2 input is waiting;
/// - **L2 cooperative-yield frame** (`is_normal = 0`) when the simulation
///   thread is running and discrete L2 input arrived;
/// - **Day-boundary / paused full frame** (`is_normal = 1`) when the simulation
///   thread is idle.
#[called_by_game]
unsafe extern "C" fn ingame_frame_hook(idler: usize, is_normal: u8) {
    let orig: InGameFrame = unsafe { std::mem::transmute(ORIGINAL_INGAME_FRAME.load(Ordering::Acquire)) };
    if !on_main() || !drawing_on() || is_normal == 0 {
        if on_main() {
            if let Some(idler_obj) = InGameIdler::from_addr(idler) {
                coalesce_mouse_motion_events(&eu4_harmony_core_native::hooked_memory(), idler_obj.addr() + IDLER_EVENTS);
            }
        }
        unsafe { orig(idler, is_normal) };
        return;
    }
    let Some(idler_obj) = InGameIdler::from_addr(idler) else {
        unsafe { orig(idler, is_normal) };
        return;
    };

    let m = eu4_harmony_core_native::hooked_memory();
    let mut host = LiveHost { m: &m, orig: Some(orig) };
    TURN.with(|t| t.run_main_turn(&GATE, &mut host, &PACING, idler_obj));
    maybe_log_stats(m.base);
}

struct LiveHost<'a> {
    m: &'a Memory,
    orig: Option<InGameFrame>,
}

impl FrameHost for LiveHost<'_> {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn staged_active(&self) -> bool {
        staged::is_active()
    }

    fn with_l1_learn_locks<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let _learn = LearnLocksGuard::enter();
        f(self)
    }

    fn current_idler(&self) -> Option<InGameIdler> {
        Application::current(self.m).ok().flatten().and_then(|app| self.m.ptr(app.addr() + APP_IDLER).ok()).and_then(InGameIdler::from_addr)
    }

    fn crossing_held_back(&self) -> Option<usize> {
        crossings::holding_back()
    }

    fn display_refresh_rate(&self) -> u32 {
        super::d3d9::display_refresh_rate()
    }

    fn vsync_active(&self) -> bool {
        super::vsync::active()
    }

    fn screenshot_active(&self) -> bool {
        super::screenshot::is_active()
    }

    fn wait_for_l1_deadline(&mut self, until: Instant, wake_mode: MsgWakeMode) -> DeadlineWake {
        wait_for_l1_deadline(until, wake_mode)
    }

    fn coalesce_mouse_motion(&mut self, idler: InGameIdler) {
        coalesce_mouse_motion_events(self.m, idler.addr() + IDLER_EVENTS);
    }

    fn read_l1_camera_state(&self, idler: InGameIdler, can_live_hit_test: bool) -> Option<L1CameraState> {
        let read = || -> eu4_harmony_core_base::Result<L1CameraState> {
            let idler_addr = idler.addr();
            let hold_a = self.m.ptr(idler_addr + IDLER_HOLDS_CAMERA)?;
            let hold_b = self.m.ptr(idler_addr + IDLER_HOLDS_CAMERA_2)?;
            let holds = (hold_a != 0 && self.m.u8(hold_a + 0x18)? != 0) || (hold_b != 0 && self.m.u8(hold_b + 0xc8)? != 0);
            let other = self.m.u8(self.m.at(OTHER_CAMERA))? != 0;
            let app = Application::current(self.m)?.ok_or_else(|| "no application".to_string())?;
            let focus = self.m.u8(app.addr() + APP_FOCUS)? != 0;
            if holds || other || !focus {
                return Ok(L1CameraState { camera_blocked: true, gui_blocks_wheel: false, edit_box_focused: false, has_wheel: false, has_arrow: false });
            }
            let events_addr = idler_addr + IDLER_EVENTS;
            let has_wheel = event_list_has_wheel(self.m, events_addr);
            // Short-circuit when no wheel event is queued (avoids per-frame
            // `HIT_LIST` scans), and never dereference invalidated GUI lists
            // while a simulation crossing holds back L1 drawing.
            let blocks_wheel = if !has_wheel {
                false
            } else if !can_live_hit_test {
                true
            } else {
                gui_blocks_wheel(self.m) || gui_blocks_wheel_at_live_cursor(self.m)
            };
            Ok(L1CameraState {
                camera_blocked: false,
                gui_blocks_wheel: blocks_wheel,
                edit_box_focused: gui_edit_box_focused(self.m),
                has_wheel,
                has_arrow: event_list_has_arrow(self.m, events_addr),
            })
        };
        match read() {
            Ok(state) => Some(state),
            Err(e) => {
                log!("drawing: L1 camera update failed: {e}");
                None
            }
        }
    }

    fn reset_camera_dt(&mut self) {
        staged::reset_camera_dt();
    }

    fn note_camera_step_unpresented(&mut self) {
        staged::note_camera_step_unpresented();
    }

    fn run_camera_update_l1(&mut self, idler: InGameIdler, suppress_events: bool) {
        let update = || -> eu4_harmony_core_base::Result<()> {
            let idler_addr = idler.addr();
            let event_list = if suppress_events { NO_EVENTS.as_ptr() as usize } else { idler_addr + IDLER_EVENTS };
            let dt = staged::take_camera_l1_dt(Instant::now());
            let camera = idler.camera(self.m)?.map_or(0, Camera::addr);
            let (a, b) = (self.m.ptr(idler_addr + IDLER_CAMERA_A)?, self.m.ptr(idler_addr + IDLER_CAMERA_B)?);
            let camera_update: unsafe extern "C" fn(usize, usize, usize, usize, f32) -> usize = unsafe { std::mem::transmute(self.m.at(CAMERA_UPDATE.rva())) };
            unsafe { camera_update(camera, a, b, event_list, dt) };
            Ok(())
        };
        if let Err(e) = update() {
            log!("drawing: L1 camera update failed: {e}");
        }
    }

    fn draw_l1_staged(&mut self, current: Option<InGameIdler>, held: Option<usize>, draw_started: Instant) -> bool {
        let Some((draw_idler, seq)) = staged::drawable(current, held, must_draw_here(self.m)) else {
            if held.is_some() {
                STATS.l1_held_no_draw.fetch_add(1, Ordering::Relaxed);
            } else {
                STATS.l1_skipped.fetch_add(1, Ordering::Relaxed);
            }
            return false;
        };
        let length = MAIN_LOOP.with(|s| {
            let mut s = s.borrow_mut();
            let dt = s.last_frame.elapsed().as_secs_f32().min(0.1);
            s.last_frame = draw_started;
            dt
        });
        run_prepared_draw(self.m, draw_idler, seq, length, true);
        STATS.l1_drawn.fetch_add(1, Ordering::Relaxed);
        true
    }

    fn note_l1_skipped(&mut self) {
        STATS.l1_skipped.fetch_add(1, Ordering::Relaxed);
    }

    fn replay_deferred(&mut self) {
        deferred::done(self.m);
        staged::bump_gui_reuse_epoch();
    }

    fn world(&self) -> Option<World> {
        World::current(self.m).ok().flatten()
    }

    fn single_player_session(&self, idler: InGameIdler) -> Option<(usize, usize)> {
        single_player_session(self.m, idler)
    }

    fn is_game_paused(&self, idler: InGameIdler) -> bool {
        is_game_paused(self.m, idler)
    }

    fn main_draws(&self) -> bool {
        main_draws(self.m)
    }

    fn same_live_world(&self, idler: InGameIdler, world_before: Option<World>, quiesced: bool) -> bool {
        same_live_world(self.m, idler, world_before, quiesced)
    }

    fn prepared_idler(&self) -> Option<InGameIdler> {
        staged::prepared_idler()
    }

    fn local_command_queue_nonempty(&self, session: usize) -> bool {
        local_command_queue_nonempty(self.m, session)
    }

    fn enter_mid_day_flags(&mut self, world: Option<World>) -> MidDayYieldState {
        let rand_at = self.m.at(RANDOM_FORBIDDEN);
        let saved_rand = self.m.u8(rand_at).unwrap_or(1);
        let saved_daily = world.and_then(|w| w.daily_update(self.m).ok()).map_or(0, u8::from);
        let _ = self.m.write(rand_at, &[1]);
        if let Some(w) = world {
            let _ = w.set_daily_update(self.m, true);
            let _ = self.m.write(w.addr() + WORLD_IN_MID_DAY, &[1]);
        }
        MidDayYieldState { world, saved_rand, saved_daily }
    }

    fn restore_mid_day_flags(&mut self, state: MidDayYieldState, for_quiesce: bool) {
        if let Some(w) = state.world {
            let _ = w.set_daily_update(self.m, state.saved_daily != 0);
            let _ = self.m.write(w.addr() + WORLD_IN_MID_DAY, &[0]);
        }
        let rand = if for_quiesce { 0 } else { state.saved_rand };
        let _ = self.m.write(self.m.at(RANDOM_FORBIDDEN), &[rand]);
    }

    fn restore_random_forbidden(&mut self, saved_rand: u8) {
        let _ = self.m.write(self.m.at(RANDOM_FORBIDDEN), &[saved_rand]);
    }

    fn run_ingame_frame(&mut self, idler: InGameIdler, is_normal: u8, likely_unpresented: bool) {
        if let Some(orig) = self.orig {
            coalesce_mouse_motion_events(self.m, idler.addr() + IDLER_EVENTS);
            refresh_gui_hits_for_wheel(self.m, idler);
            let capture_for_l1 = TURN.with(FrameTurnCoordinator::should_stage_draw);
            let _dt = staged::enter_frame_dt_guards(&CAMERA_LENGTH_OVERRIDE, &CAMERA_LENGTH_VALUE, &CAMERA_LENGTH_CONSUMED, capture_for_l1, likely_unpresented);
            unsafe { orig(idler.addr(), is_normal) };
        }
    }

    fn run_session_update_sync(&mut self, job: SimJob) {
        run_session_update_on_sim(self.m, job);
    }

    fn poll_save_data(&mut self) {
        if let Some(h) = HOOKS.get() {
            eu4_harmony_core_base::guarded("poll save data", h.poll_save_data);
        }
    }

    fn run_autosave_sync(&mut self) {
        let save_fn: unsafe extern "C" fn() = unsafe { std::mem::transmute(self.m.at(DO_AUTOSAVE.rva())) };
        unsafe { save_fn() };
    }

    fn read_gui_input_hints(&self) -> GuiHintsSnapshot {
        GuiHintsSnapshot { blocks_wheel: gui_blocks_wheel(self.m), edit_box_focused: gui_edit_box_focused(self.m), cursor: super::input::client_cursor_now() }
    }

    fn complete_prepared_full_frame(&mut self) {
        super::present::complete_prepared_full_frame();
    }

    fn draw_staged_full(&mut self, idler: InGameIdler, draw_started: Instant) {
        staged::confirm_camera_step_presented();
        let seq = staged::prepared_seq();
        let length = MAIN_LOOP.with(|s| {
            let mut s = s.borrow_mut();
            let dt = s.last_frame.elapsed().as_secs_f32().min(0.1);
            s.last_frame = draw_started;
            dt
        });
        run_prepared_draw(self.m, idler, seq, length, false);
        STATS.full_drawn.fetch_add(1, Ordering::Relaxed);
    }

    fn cleanup_after_quiesce(&mut self, on_main: bool, deferred_cleanup: coordinator::DeferredCleanup) {
        staged::reset_all(self.m, on_main);
        if !on_main {
            return;
        }
        match deferred_cleanup {
            coordinator::DeferredCleanup::Keep => {}
            coordinator::DeferredCleanup::Drain => {
                let _pres = GATE.acquire_presentation();
                deferred::drain_and_free_meshes(self.m);
            }
            coordinator::DeferredCleanup::Discard => {
                let _pres = GATE.acquire_presentation();
                deferred::discard_and_free_meshes(self.m);
            }
        }
    }
}

/// Checks whether the in-game world and application are still the same live,
/// non-quitting, non-returning session as at the start of the frame.
fn same_live_world(m: &Memory, idler: InGameIdler, world_before: Option<World>, frame_quiesced: bool) -> bool {
    if frame_quiesced || world_before.is_none() {
        return false;
    }
    if World::current(m).ok().flatten() != world_before {
        return false;
    }
    if idler.r#return(m).is_ok_and(|r| r) {
        return false;
    }
    Application::current(m).ok().flatten().is_some_and(|app| [APP_QUITS, APP_PUMP_QUITS].iter().all(|&at| m.u8(app.addr() + at).is_ok_and(|b| b == 0)))
}

/// Runs `0x8183b0(idler)` on the OS main thread with `HEAD` and `PASSES`
/// rebuilds skipped (already performed during `prepare`), while holding
/// `PresentationLock` through `Present`.
fn run_prepared_draw(m: &Memory, idler: InGameIdler, seq: u64, length: f32, is_l1: bool) {
    let _learn = LearnLocksGuard::enter();
    staged::draw_prepared(m, idler, seq, length, is_l1);
}

/// Hook at `0x815919` (`call 0x8183b0` inside `0x8137c0`).
///
/// Runs after `0x10a6d00` (map markers update), so deferred mesh deletions are
/// freed here before staging or inline drawing.
fn frame_draws(idler: usize) {
    let m = eu4_harmony_core_native::hooked_memory();
    deferred::free_meshes(&m);
    let Some(idler_obj) = InGameIdler::from_addr(idler) else {
        unsafe { direct1(&m, DRAWING)(idler) };
        return;
    };
    let allow_stage = TURN.with(FrameTurnCoordinator::should_stage_draw) && !main_draws(&m);
    if staged::stage_or_fallback(&m, idler_obj, allow_stage) {
        TURN.with(|t| t.record_staged_draw(idler_obj));
    } else {
        STATS.inline_drawn.fetch_add(1, Ordering::Relaxed);
    }
}

/// An empty event list handed to `CAMERA_UPDATE` when a GUI element or focused
/// edit box needs the pending wheel/arrow event instead of the L1 map camera.
static NO_EVENTS: [usize; 2] = [0, 0];

fn is_unhandled_mouse_motion(m: &Memory, node: usize) -> bool {
    m.i32(node + EVENT_KIND).is_ok_and(|k| k == 0)
        && m.i32(node + EVENT_ACTION).is_ok_and(|a| a == 1)
        && m.i32(node + EVENT_SUBTYPE).is_ok_and(|s| s == 0)
        && m.u16(node + EVENT_HANDLED).is_ok_and(|h| h == 0)
        && m.u8(node + EVENT_PENDING_DELETE).is_ok_and(|d| d == 0)
}

/// Collapses contiguous runs of unhandled `SDL_MOUSEMOTION` nodes in the
/// in-game idler's pending event list (`idler + 0x1208`) down to the latest
/// node in each run, summing `xrel`/`yrel` into the kept tail node and freeing
/// dropped predecessors via `free_node`.
///
/// Preserves all non-motion events (clicks, button presses/releases, wheel,
/// keyboard, touch) and already-handled motion nodes in exact relative order,
/// and refuses to mutate the list while its re-entrancy `iterating` flag
/// (`+0x14`) is non-zero or any list invariant is violated.
fn coalesce_mouse_motion_events_with(m: &Memory, events_addr: usize, mut free_node: impl FnMut(usize)) -> usize {
    const MAX_VISITED: usize = 65_536;
    if m.u8(events_addr + EVENT_LIST_ITERATING).unwrap_or(1) != 0 {
        return 0;
    }
    let Ok(mut node) = m.ptr(events_addr) else {
        return 0;
    };
    let mut dropped = 0usize;
    let mut visited = 0usize;
    while node != 0 && visited < MAX_VISITED {
        visited += 1;
        let Ok(next) = m.ptr(node + EVENT_NEXT) else {
            break;
        };
        if next == 0 || !is_unhandled_mouse_motion(m, node) || !is_unhandled_mouse_motion(m, next) {
            node = next;
            continue;
        }
        let Ok(prev) = m.ptr(node + EVENT_PREV) else {
            break;
        };
        let Ok(node_xrel) = m.i32(node + EVENT_XREL) else {
            break;
        };
        let Ok(node_yrel) = m.i32(node + EVENT_YREL) else {
            break;
        };
        let Ok(next_xrel) = m.i32(next + EVENT_XREL) else {
            break;
        };
        let Ok(next_yrel) = m.i32(next + EVENT_YREL) else {
            break;
        };
        let Ok(head) = m.ptr(events_addr) else {
            break;
        };
        let Ok(tail) = m.ptr(events_addr + EVENT_LIST_TAIL) else {
            break;
        };
        let Ok(count) = m.i32(events_addr + EVENT_LIST_COUNT) else {
            break;
        };
        if next == node
            || prev == node
            || tail == node
            || count < 2
            || (prev == 0) != (head == node)
            || m.ptr(next + EVENT_PREV).unwrap_or(0) != node
            || (prev != 0 && m.ptr(prev + EVENT_NEXT).unwrap_or(0) != node)
        {
            break;
        }

        // Unlink `node` completely and check every write before committing
        // accumulated deltas or freeing `node` (restoring links on error).
        if prev != 0 {
            if m.write(prev + EVENT_NEXT, &(next as u64).to_le_bytes()).is_err() {
                break;
            }
            if m.write(next + EVENT_PREV, &(prev as u64).to_le_bytes()).is_err() {
                let _ = m.write(prev + EVENT_NEXT, &(node as u64).to_le_bytes());
                break;
            }
        } else {
            if m.write(next + EVENT_PREV, &0u64.to_le_bytes()).is_err() {
                break;
            }
            if m.write(events_addr, &(next as u64).to_le_bytes()).is_err() {
                let _ = m.write(next + EVENT_PREV, &(node as u64).to_le_bytes());
                break;
            }
        }
        let _ = m.write(events_addr + EVENT_LIST_COUNT, &(count - 1).to_le_bytes());
        let sum_x = next_xrel.saturating_add(node_xrel);
        let sum_y = next_yrel.saturating_add(node_yrel);
        let _ = m.write(next + EVENT_XREL, &sum_x.to_le_bytes());
        let _ = m.write(next + EVENT_YREL, &sum_y.to_le_bytes());
        free_node(node);
        dropped += 1;
        node = next;
    }
    dropped
}

/// Coalesces redundant queued `SDL_MOUSEMOTION` nodes before L1 scans or
/// `CInGameIdler::Update` (`0x8137c0`) so high-polling-rate mice do not run
/// `0x10a87c0`'s full 3D picking raycast once per raw mouse sample.
fn coalesce_mouse_motion_events(m: &Memory, events_addr: usize) {
    let _ = coalesce_mouse_motion_events_with(m, events_addr, |node| {
        if let Err(e) = eu4_harmony_core_native::game_heap::delete(m, node, EVENT_NODE_SIZE) {
            log!("drawing: failed to free coalesced mouse-motion event {node:#x}: {e}");
        }
    });
}

/// Checks whether the in-game idler's pending event list (`idler + 0x1208`)
/// contains a mouse-wheel event (`kind == 0`, `subtype == 4`).
fn event_list_has_wheel(m: &Memory, events_addr: usize) -> bool {
    let Ok(mut node) = m.ptr(events_addr) else {
        return false;
    };
    let mut visited = 0usize;
    while node != 0 && visited < 256 {
        let kind = m.i32(node + EVENT_KIND).unwrap_or(-1);
        let subtype = m.i32(node + EVENT_SUBTYPE).unwrap_or(-1);
        if kind == 0 && subtype == 4 {
            return true;
        }
        node = m.ptr(node + EVENT_NEXT).unwrap_or(0);
        visited += 1;
    }
    false
}

/// Checks whether the in-game idler's pending event list (`idler + 0x1208`)
/// contains an arrow-key event (`kind == 1`, `SDLK_RIGHT..=SDLK_UP` at `+0`).
fn event_list_has_arrow(m: &Memory, events_addr: usize) -> bool {
    const SDLK_RIGHT: u32 = 0x4000_004f;
    const SDLK_UP: u32 = 0x4000_0052;
    let Ok(mut node) = m.ptr(events_addr) else {
        return false;
    };
    let mut visited = 0usize;
    while node != 0 && visited < 256 {
        let kind = m.i32(node + EVENT_KIND).unwrap_or(-1);
        if kind == 1 {
            let key = m.u32(node).unwrap_or(0);
            if (SDLK_RIGHT..=SDLK_UP).contains(&key) {
                return true;
            }
        }
        node = m.ptr(node + EVENT_NEXT).unwrap_or(0);
        visited += 1;
    }
    false
}

/// Refreshes the native GUI scene's `HIT_LIST` before `CInGameIdler::Update`
/// dispatches a pending wheel event when the cursor moved while L1 frames were
/// reusing GUI draw lists.
fn refresh_gui_hits_for_wheel(m: &Memory, idler: InGameIdler) {
    if !staged::is_active() || !event_list_has_wheel(m, idler.addr() + IDLER_EVENTS) {
        return;
    }
    let Some(cursor) = super::input::game_cursor(m) else {
        return;
    };
    let Some(h) = HOOKS.get() else {
        return;
    };
    if let Err(e) = (h.prepare_scene_for_wheel)(m, cursor) {
        log!("drawing: GUI wheel hits could not be refreshed: {e}");
    }
}

/// Whether the GUI manager's currently hovered element (or the foremost live,
/// visible owner in the freshly prepared `HIT_LIST`) intercepts mouse-wheel
/// scrolling (so wheel input scrolls a panel/list rather than zooming the map).
fn gui_blocks_wheel(m: &Memory) -> bool {
    let hovered_blocks = GuiManager::current(m)
        .and_then(|gui| match gui {
            Some(g) => m.ptr(g.addr() + GUI_HOVERED),
            None => Ok(0),
        })
        .and_then(|elem| if elem == 0 { Ok(false) } else { Ok(m.u8(elem + GUI_ELEMENT_ALLOWS_WHEEL)? == 0) })
        .unwrap_or(false);
    if hovered_blocks {
        return true;
    }
    HOOKS.get().and_then(|h| (h.hit_list_top_owner)(m).ok().flatten()).is_some_and(|elem| m.u8(elem + GUI_ELEMENT_ALLOWS_WHEEL).is_ok_and(|v| v == 0))
}

fn gui_element_blocks_wheel(m: &Memory, elem: usize) -> bool {
    m.u8(elem + GUI_ELEMENT_ALLOWS_WHEEL).is_ok_and(|v| v == 0)
}

/// Checks whether any visible, live GUI element at the current game cursor
/// intercepts mouse-wheel scrolling, using a zero-mutation hit-test against
/// the prepared `DRAW_LIST` (mirroring `0x14ea3d0`'s multi-candidate walk).
/// Conservatively returns `true` if the live cursor or hit-test is unavailable
/// so panel scrolling never leaks to map zoom.
fn gui_blocks_wheel_at_live_cursor(m: &Memory) -> bool {
    let Some(cursor) = super::input::game_cursor(m) else {
        return true;
    };
    let Some(h) = HOOKS.get() else {
        return true;
    };
    match (h.hit_list_any_owner_at)(m, cursor, gui_element_blocks_wheel) {
        Ok(blocks) => blocks,
        Err(e) => {
            log_once!("drawing: live L1 wheel hit-test failed: {e}");
            true
        }
    }
}

/// Whether a GUI edit box currently holds keyboard focus (`[GUI_MANAGER + 0x210]`).
fn gui_edit_box_focused(m: &Memory) -> bool {
    let focused = || -> eu4_harmony_core_base::Result<bool> {
        let Some(gui) = GuiManager::current(m)? else {
            return Ok(false);
        };
        let listener = gui.focused_listener(m)?;
        if listener == 0 || m.ptr(listener)? != m.at(EDIT_BOX_LISTENER) {
            return Ok(false);
        }
        let Some(edit_box) = listener.checked_sub(GuiEditBox::LISTENER).and_then(GuiEditBox::from_addr) else {
            return Ok(false);
        };
        edit_box.focused(m)
    };
    focused().unwrap_or(false)
}

/// Single unidirectional entry called by `window_input` for every game-bound
/// Win32 message: updates cursor-motion/drag state and requests a cooperative
/// mid-day L2 yield when required.
pub(super) fn note_forwarded_input(message: u32, forwarded_wparam: usize, lparam: isize) {
    let prepared_active = drawing_on() && staged::is_active();
    let sim_can_yield = prepared_active && GATE.sim_can_yield();
    let wheel_cursor =
        (message == windows_sys::Win32::UI::WindowsAndMessaging::WM_MOUSEWHEEL && prepared_active).then(super::input::client_cursor_now).flatten();
    let request = TURN.with(|t| {
        t.on_forwarded_input(ForwardedInput { message, wparam: forwarded_wparam, lparam, wheel_cursor, prepared_active, sim_can_yield, now: Instant::now() })
    });
    match request {
        L2Request::None => {}
        L2Request::Discrete => request_l2_yield(),
        L2Request::Hover => {
            if drawing_on() && GATE.is_sim_busy() {
                GATE.request_hover_l2();
            }
        }
    }
}

fn high_res_timer() -> isize {
    use windows_sys::Win32::System::Threading::{CreateWaitableTimerExW, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS};
    thread_local! {
        static TIMER: isize = unsafe { CreateWaitableTimerExW(std::ptr::null(), std::ptr::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS) } as isize;
    }
    TIMER.with(|t| *t)
}

fn wait_for_frame_deadline(until: Instant) {
    use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{SetWaitableTimer, INFINITE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{MsgWaitForMultipleObjectsEx, PeekMessageW, MSG, PM_NOREMOVE, QS_SENDMESSAGE};
    while let Some(remaining) = until.checked_duration_since(Instant::now()) {
        if remaining.is_zero() {
            break;
        }
        let timer = high_res_timer();
        if timer == 0 {
            std::thread::sleep(remaining.min(Duration::from_millis(1)));
            continue;
        }
        let due = -((remaining.as_nanos() as i64 / 100).max(1));
        let ok = unsafe { SetWaitableTimer(timer as _, &due, 0, None, std::ptr::null(), 0) } != 0;
        if !ok {
            std::thread::sleep(remaining.min(Duration::from_millis(1)));
            continue;
        }
        let handle = timer as HANDLE;
        let result = unsafe { MsgWaitForMultipleObjectsEx(1, &handle, INFINITE, QS_SENDMESSAGE, 0) };
        if result == WAIT_OBJECT_0 + 1 {
            // Dispatch incoming synchronous `SendMessage` traffic (DWM,
            // activation, DPI/display changes) without dequeuing posted input
            // or breaking the frame-rate cap early.
            let mut msg = std::mem::MaybeUninit::<MSG>::zeroed();
            let _ = unsafe { PeekMessageW(msg.as_mut_ptr(), std::ptr::null_mut(), 0, 0, PM_NOREMOVE) };
        }
    }
}

fn wait_for_l1_deadline(until: Instant, wake_mode: MsgWakeMode) -> DeadlineWake {
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::{SetWaitableTimer, INFINITE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MsgWaitForMultipleObjectsEx, MWMO_INPUTAVAILABLE, QS_ALLINPUT, QS_HOTKEY, QS_KEY, QS_MOUSEBUTTON, QS_SENDMESSAGE,
    };
    let idle_event = GATE.idle_event_handle();
    let timer = high_res_timer();
    let (wake_mask, wait_flags) = match wake_mode {
        MsgWakeMode::AllInput => (QS_ALLINPUT, MWMO_INPUTAVAILABLE),
        MsgWakeMode::AllNewInput => (QS_ALLINPUT, 0),
        MsgWakeMode::DiscreteInputOnly => (QS_KEY | QS_MOUSEBUTTON | QS_HOTKEY | QS_SENDMESSAGE, 0),
    };
    while Instant::now() < until {
        if GATE.has_l2_pending() || !GATE.is_sim_busy() {
            return DeadlineWake::SimIdle;
        }
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        if timer == 0 || idle_event == 0 {
            std::thread::sleep(remaining.min(Duration::from_millis(1)));
            continue;
        }
        let due = -((remaining.as_nanos() as i64 / 100).max(1));
        let ok = unsafe { SetWaitableTimer(timer as _, &due, 0, None, std::ptr::null(), 0) } != 0;
        if !ok {
            std::thread::sleep(remaining.min(Duration::from_millis(1)));
            continue;
        }
        let handles = [timer as _, idle_event as _];
        let result = unsafe { MsgWaitForMultipleObjectsEx(handles.len() as u32, handles.as_ptr(), INFINITE, wake_mask, wait_flags) };
        if result == WAIT_OBJECT_0 {
            return DeadlineWake::Reached;
        }
        if result == WAIT_OBJECT_0 + 1 {
            return DeadlineWake::SimIdle;
        }
        if result == WAIT_OBJECT_0 + handles.len() as u32 {
            return DeadlineWake::MessageArrived;
        }
        // `WAIT_FAILED` or unexpected status: yield briefly instead of spinning.
        std::thread::sleep(remaining.min(Duration::from_millis(1)));
    }
    DeadlineWake::Reached
}

/// Quiesces the simulation thread back to `Idle` and clears staged presentation
/// artifacts before world-replacing transitions, idler switches, device resets,
/// or shutdown.
///
/// Releases `PresentationLock` temporarily while waiting on `WorldGate` so a
/// simulation crossing can never AB-BA deadlock against the OS main thread. If
/// called inside a yielded mid-day L2 frame, restores the simulation thread's
/// live world flags before waking it to finish the day cleanly.
fn quiesce_simulation(drain_deferred: bool) {
    if on_sim() || on_sim_work() {
        return;
    }
    let m = eu4_harmony_core_native::hooked_memory();
    let mut host = LiveHost { m: &m, orig: None };
    TURN.with(|t| t.quiesce(&GATE, &mut host, on_main(), drain_deferred));
}

fn idler_switches() {
    let m = eu4_harmony_core_native::hooked_memory();
    quiesce_simulation(true);
    PRESENT_TIMING.reset();
    STATS.inline_drawn.store(0, Ordering::Relaxed);
    STATS.l1_skipped.store(0, Ordering::Relaxed);
    STATS.l1_held_no_draw.store(0, Ordering::Relaxed);
    STATS.async_saves.store(0, Ordering::Relaxed);
    MAIN_LOOP.with(|s| {
        if let Ok(mut state) = s.try_borrow_mut() {
            state.frame_times.reset();
            state.logged = Instant::now();
            state.last_l1_drawn = STATS.l1_drawn.load(Ordering::Relaxed);
            state.last_full_drawn = STATS.full_drawn.load(Ordering::Relaxed);
        }
    });
    eu4_harmony_core_base::threads::clear_work_sets(eu4_harmony_core_base::WorkSetDomain::Main);
    #[cfg(feature = "dev")]
    crossings::flush_seen_for_dev(m.at(0usize));
    crossings::reset_lock_order(&m);
}

/// Quiesces any in-flight simulation day and flushes deferred main-thread calls
/// before a session transition, world reset, or in-game load on the OS main
/// thread.
pub fn quiesce_for_transition() {
    quiesce_simulation(true);
}

/// Quiesces simulation before a Direct3D 9 device reset on the OS main thread.
pub(super) fn device_reset() {
    quiesce_simulation(false);
}

/// Every function RVA guarded by crossing observers or deferred hooks in `drawing`.
pub fn guarded_crossing_rvas() -> Vec<u32> {
    let mut rvas = crossings::guarded_rvas();
    rvas.extend_from_slice(deferred::guarded_rvas());
    rvas
}

/// Sub-function address ranges `[lo, hi)` guarded by mid-function deferred hooks.
pub fn guarded_crossing_ranges() -> &'static [(u32, u32)] {
    deferred::guarded_ranges()
}

/// Earliest wall-clock instant by which the next unpaused single-player day is
/// due to be posted by `0x757ad0`, or `None` when paused or outside single
/// player. Keeps a low `frame_rate_limit` from sleeping past a faster custom
/// game speed.
fn next_unpaused_day_due(m: &Memory, app: usize, now: Instant) -> Option<Instant> {
    let idler = InGameIdler::from_addr(m.ptr(app + APP_IDLER).ok()?)?;
    let world = World::current(m).ok()??;
    if world.clearing(m).ok()? {
        return None;
    }
    if world.map_manager(m).ok()? != Some(idler) || !idler.is_class(m, MAP_MANAGER).ok()? {
        return None;
    }
    let _ = live_single_player_session(m, idler)?;
    if is_game_paused(m, idler) {
        return None;
    }
    let speed_idx = world.speed(m).ok()?;
    let speeds = eu4_harmony_core_base::settings::current_game_speeds();
    let speed = speeds.get(speed_idx.clamp(0, 4) as usize).copied()?;
    let threshold = match speed.rate() {
        Some(rate) if rate.is_finite() && rate > 0.0 => 1.0 / rate,
        _ => return Some(now),
    };
    let accum = world.day_accumulator(m).ok()?;
    let remaining = if accum.is_finite() { (threshold - accum).clamp(0.0, threshold) } else { threshold };
    // Add 1 ms slack so EU4's f32 frame delta reliably crosses `threshold` on
    // wake; any tiny overshoot carries over via `tweaks::game_speed`.
    Some(now + Duration::from_secs_f32(remaining) + Duration::from_millis(1))
}

pub(super) fn on_app_frame_after(call: &mut Call) {
    if call.faulted() || !on_main() {
        return;
    }
    let m = call.memory();
    let app = call.arg(0);
    let quits = [APP_QUITS, APP_PUMP_QUITS].iter().any(|&at| m.u8(app + at).is_ok_and(|b| b != 0));
    if quits {
        stop();
        return;
    }
    let normal = (call.arg(1) & 0xff) != 0;
    if !normal {
        return;
    }
    // When simulation is running off the main thread, `run_l1` paces the loop
    // interruptibly on `[timer, idle_event]` so the main thread wakes the
    // instant a day ends or discrete L2 input arrives.
    if drawing_on() && GATE.is_sim_busy() {
        return;
    }
    let now = Instant::now();
    let next_day_due = next_unpaused_day_due(&m, app, now);
    let until = TURN.with(|t| t.plan_idle_frame_wait(&PACING, now, super::vsync::active(), next_day_due, super::d3d9::display_refresh_rate));
    if let Some(until) = until {
        wait_for_frame_deadline(until);
    }
}

pub fn stop() {
    if STOPPED_ONCE.swap(true, Ordering::AcqRel) {
        return;
    }
    // Wait for any in-flight day/autosave to finish and join the simulation
    // thread BEFORE clearing `PACING` so deferrals and crossings stay active
    // until the simulation thread has completely exited.
    GATE.stop(on_main());
    let handle = SIM_HANDLE.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(handle) = handle {
        let _ = handle.join();
    }
    eu4_harmony_core_base::threads::clear_all_work_sets();
    PACING.stop();
    let m = eu4_harmony_core_native::hooked_memory();
    let mut host = LiveHost { m: &m, orig: None };
    TURN.with(|t| t.finish_stop(&mut host, on_main()));
    log!("drawing: the game quits; the simulation thread stopped");
}

/// Called from `session::day` (wired by `app`).
pub fn day_begins() {
    if !on_sim() || !drawing_on() {
        return;
    }
    staged::bump_gui_reuse_epoch();
    eu4_harmony_core_native::probes::drawing_day_begins(&eu4_harmony_core_native::hooked_memory());
}

/// Called from `session::day` (wired by `app`).
pub fn day_ends() {
    if !on_sim() {
        return;
    }
    GATE.sim_release_crossing();
}

/// Whether the frame must be drawn inline synchronously without staging:
/// console debug text or framework frame holding.
fn main_draws(m: &Memory) -> bool {
    let debug_text = m.ptr(m.at(DEBUG_COUNTRY)).ok().is_none_or(|c| c != 0);
    debug_text || super::present::holding()
}

fn must_draw_here(m: &Memory) -> bool {
    main_draws(m)
}

#[cfg(feature = "dev")]
pub const fn drawing_rva() -> usize {
    DRAWING.rva()
}

#[cfg(feature = "dev")]
pub fn target_interval() -> Option<Duration> {
    PACING.target_interval()
}

fn direct1(m: &Memory, function: GameFunction<1>) -> unsafe extern "C" fn(usize) -> usize {
    unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(usize) -> usize>(m.at(function.rva())) }
}

fn direct3(m: &Memory, function: GameFunction<3>) -> unsafe extern "C" fn(usize, usize, usize) -> usize {
    unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(usize, usize, usize) -> usize>(m.at(function.rva())) }
}

fn maybe_log_stats(base: usize) {
    MAIN_LOOP.with(|s| {
        let mut s = s.borrow_mut();
        let elapsed = s.logged.elapsed();
        if elapsed < Duration::from_secs(10) {
            return;
        }
        let l1 = STATS.l1_drawn.load(Ordering::Relaxed);
        let skipped = STATS.l1_skipped.swap(0, Ordering::Relaxed);
        let held_no_draw = STATS.l1_held_no_draw.swap(0, Ordering::Relaxed);
        let full = STATS.full_drawn.load(Ordering::Relaxed);
        let inline = STATS.inline_drawn.swap(0, Ordering::Relaxed);
        let async_saves = STATS.async_saves.swap(0, Ordering::Relaxed);
        let secs = elapsed.as_secs_f64();
        let l1_fps = (l1 - s.last_l1_drawn) as f64 / secs;
        let full_fps = (full - s.last_full_drawn) as f64 / secs;
        let inline_fps = inline as f64 / secs;
        let frame_dt = match s.frame_times.take_summary() {
            Some(ft) => format!(
                "; frame dt p50 {:.1} / p95 {:.1} / max {:.1} ms ({} >16.7ms, {} >33.3ms)",
                ft.p50_ms, ft.p95_ms, ft.max_ms, ft.over_16_7ms, ft.over_33_3ms
            ),
            None => String::new(),
        };
        let present = match PRESENT_TIMING.take_summary() {
            Some(pt) => format!("; present avg {:.1} / max {:.1} ms", pt.avg_ms, pt.max_ms),
            None => String::new(),
        };
        let display_hz = super::d3d9::display_refresh_rate();
        let vsync = match super::d3d9::vsync_enabled() {
            Some(true) => "on",
            Some(false) => "off",
            None => "?",
        };
        let cap = match PACING.chosen_limit() {
            0 => format!("display({display_hz})"),
            pacing::UNLIMITED => "unlimited".to_string(),
            rate => format!("{rate}"),
        };
        let crossings_log = crossings::logged(base);
        let (sim_waited, draw_waited) = GATE.swap_presentation_waits();
        let (yields, yield_wait) = GATE.take_yield_stats();
        let other = if crossings_log.other_by_count.is_empty() {
            String::new()
        } else {
            format!("; other crossings by count: {}", crossings_log.other_by_count)
        };
        log!(
            "drawing: {:.1} L1 fps + {:.1} full fps + {:.1} inline fps ({inline} inline, {skipped} skipped, {held_no_draw} held){frame_dt}{present}; display {display_hz}Hz vsync={vsync} cap={cap}; L2 yields {yields} ({:.1} ms total); async saves {async_saves}; presentation wait sim {:.0} ms / main {:.0} ms; {} crossing(s), {} deferred, held back longest by {}{other}",
            l1_fps,
            full_fps,
            inline_fps,
            yield_wait.as_secs_f64() * 1000.0,
            sim_waited as f64 / 1000.0,
            draw_waited as f64 / 1000.0,
            crossings_log.taken,
            deferred::logged(),
            crossings_log.held_longest,
        );
        s.last_l1_drawn = l1;
        s.last_full_drawn = full;
        s.logged = Instant::now();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use eu4_harmony_core_native::test_image::{Image, Object};
    use std::cell::RefCell;

    thread_local! {
        static ORDER: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
    }

    #[test]
    fn prepare_scene_grows_font_pages_before_window_ordering() {
        ORDER.with(|o| o.borrow_mut().clear());
        let hooks = DrawingHooks {
            poll_save_data: || {},
            prepare_scene: |_| {
                ORDER.with(|o| o.borrow_mut().push("prepare_scene"));
                Ok(())
            },
            prepare_scene_for_wheel: |_, _| Ok(()),
            hit_list_top_owner: |_| Ok(None),
            hit_list_any_owner_at: |_, _, _| Ok(false),
        };
        prepare_scene_with(|| ORDER.with(|o| o.borrow_mut().push("grow_font_pages")), None, &Memory { base: 0 }).unwrap();
        assert!(ORDER.with(|o| o.borrow().is_empty()), "unwired prepare_scene must be a no-op");
        prepare_scene_with(|| ORDER.with(|o| o.borrow_mut().push("grow_font_pages")), Some(&hooks), &Memory { base: 0 }).unwrap();
        let events = ORDER.with(|o| std::mem::take(&mut *o.borrow_mut()));
        assert_eq!(events, ["grow_font_pages", "prepare_scene"]);
    }

    #[test]
    fn same_live_world_rejects_quiesce_world_swap_return_and_app_quit() {
        use eu4_harmony_core_native::objects::{application::globals::APP, campaign::globals::WORLD};
        let img = Image::new();
        let m = img.memory();
        let world = Object::new(0x100);
        let idler = Object::new(InGameIdler::RETURN + 8);
        let app = Object::new(APP_PUMP_QUITS.max(APP_QUITS) + 8);
        img.u64(WORLD, world.at() as u64);
        img.u64(APP, app.at() as u64);
        let idler_handle = InGameIdler::from_addr(idler.at()).unwrap();
        let world_handle = World::from_addr(world.at());

        assert!(same_live_world(m, idler_handle, world_handle, false));
        assert!(!same_live_world(m, idler_handle, world_handle, true), "quiesced frame is not live");
        assert!(!same_live_world(m, idler_handle, None, false), "null world_before is not live");
        assert!(!same_live_world(m, idler_handle, World::from_addr(world.at() + 8), false), "replaced world pointer is not live");

        idler.set(InGameIdler::RETURN, &[1]);
        assert!(!same_live_world(m, idler_handle, world_handle, false), "returning to menu is not live");
        idler.set(InGameIdler::RETURN, &[0]);

        app.set(APP_QUITS, &[1]);
        assert!(!same_live_world(m, idler_handle, world_handle, false), "app quitting is not live");
        app.set(APP_QUITS, &[0]);

        app.set(APP_PUMP_QUITS, &[1]);
        assert!(!same_live_world(m, idler_handle, world_handle, false), "pump quitting is not live");
    }

    #[test]
    fn event_list_predicates_detect_wheel_and_arrow_nodes_and_bound_cycles() {
        let m = Memory { base: 0 };
        let wheel_node = Object::new(EVENT_NEXT + 8).i32(EVENT_KIND, 0).i32(EVENT_SUBTYPE, 4);
        let arrow_node = Object::new(EVENT_NEXT + 8).u32(0, 0x4000_0050).i32(EVENT_KIND, 1).u64(EVENT_NEXT, wheel_node.at() as u64);
        let head_ptr = Object::new(8).u64(0, arrow_node.at() as u64);

        assert!(event_list_has_wheel(&m, head_ptr.at()));
        assert!(event_list_has_arrow(&m, head_ptr.at()));

        // A non-wheel / non-arrow cyclic node must terminate cleanly via the 256-node cap.
        let cycle = Object::new(EVENT_NEXT + 8).i32(EVENT_KIND, 9).i32(EVENT_SUBTYPE, 0);
        cycle.set(EVENT_NEXT, &(cycle.at() as u64).to_le_bytes());
        let cycle_head = Object::new(8).u64(0, cycle.at() as u64);
        assert!(!event_list_has_wheel(&m, cycle_head.at()));
        assert!(!event_list_has_arrow(&m, cycle_head.at()));
    }

    #[test]
    fn coalesce_mouse_motion_collapses_contiguous_runs_preserves_order_and_guards_iteration() {
        let m = Memory { base: 0 };
        let make_node = |kind: i32, action: i32, subtype: i32, xrel: i32, yrel: i32, handled: u16| {
            let n = Object::new(EVENT_NODE_SIZE)
                .i32(EVENT_KIND, kind)
                .i32(EVENT_ACTION, action)
                .i32(EVENT_SUBTYPE, subtype)
                .i32(EVENT_XREL, xrel)
                .i32(EVENT_YREL, yrel);
            n.set(EVENT_HANDLED, &handled.to_le_bytes());
            n
        };
        let link = |nodes: &[&Object]| {
            for (i, node) in nodes.iter().enumerate() {
                let prev = if i == 0 { 0 } else { nodes[i - 1].at() as u64 };
                let next = if i + 1 == nodes.len() { 0 } else { nodes[i + 1].at() as u64 };
                node.set(EVENT_PREV, &prev.to_le_bytes());
                node.set(EVENT_NEXT, &next.to_le_bytes());
            }
            let list = Object::new(0x20);
            list.set(0, &(nodes.first().map_or(0, |n| n.at()) as u64).to_le_bytes());
            list.set(EVENT_LIST_TAIL, &(nodes.last().map_or(0, |n| n.at()) as u64).to_le_bytes());
            list.set(EVENT_LIST_COUNT, &(nodes.len() as i32).to_le_bytes());
            list.set(EVENT_LIST_ITERATING, &[0]);
            list
        };

        // 1. Contiguous runs split by a click and a handled motion node:
        //    [M1, M2, M3, CLICK, M4_HANDLED, M5, M6] -> [M3, CLICK, M4_HANDLED, M6]
        let m1 = make_node(0, 1, 0, 2, -3, 0);
        let m2 = make_node(0, 1, 0, 5, 1, 0);
        let m3 = make_node(0, 1, 0, -1, 4, 0);
        let click = make_node(0, 3, 1, 0, 0, 0);
        let m4_handled = make_node(0, 1, 0, 10, 10, 1);
        let m5 = make_node(0, 1, 0, 7, -2, 0);
        let m6 = make_node(0, 1, 0, 3, 8, 0);
        let list = link(&[&m1, &m2, &m3, &click, &m4_handled, &m5, &m6]);

        let mut freed = Vec::new();
        let dropped = coalesce_mouse_motion_events_with(&m, list.at(), |addr| freed.push(addr));
        assert_eq!(dropped, 3);
        assert_eq!(freed, [m1.at(), m2.at(), m5.at()]);
        assert_eq!(m.ptr(list.at()).unwrap(), m3.at());
        assert_eq!(m.ptr(list.at() + EVENT_LIST_TAIL).unwrap(), m6.at());
        assert_eq!(m.i32(list.at() + EVENT_LIST_COUNT).unwrap(), 4);
        assert_eq!(m.i32(m3.at() + EVENT_XREL).unwrap(), 6);
        assert_eq!(m.i32(m3.at() + EVENT_YREL).unwrap(), 2);
        assert_eq!(m.i32(m6.at() + EVENT_XREL).unwrap(), 10);
        assert_eq!(m.i32(m6.at() + EVENT_YREL).unwrap(), 6);

        // Verify bidirectional links across the surviving nodes.
        let expected = [m3.at(), click.at(), m4_handled.at(), m6.at()];
        let mut forward = Vec::new();
        let mut cur = m.ptr(list.at()).unwrap();
        while cur != 0 {
            forward.push(cur);
            cur = m.ptr(cur + EVENT_NEXT).unwrap();
        }
        assert_eq!(forward, expected);
        let mut backward = Vec::new();
        let mut cur = m.ptr(list.at() + EVENT_LIST_TAIL).unwrap();
        while cur != 0 {
            backward.push(cur);
            cur = m.ptr(cur + EVENT_PREV).unwrap();
        }
        backward.reverse();
        assert_eq!(backward, expected);

        // 2. Re-entrancy guard (`iterating != 0`) leaves the list untouched.
        let a = make_node(0, 1, 0, 1, 1, 0);
        let b = make_node(0, 1, 0, 2, 2, 0);
        let locked = link(&[&a, &b]);
        locked.set(EVENT_LIST_ITERATING, &[1]);
        let mut freed_locked = Vec::new();
        assert_eq!(coalesce_mouse_motion_events_with(&m, locked.at(), |addr| freed_locked.push(addr)), 0);
        assert!(freed_locked.is_empty());
        assert_eq!(m.i32(locked.at() + EVENT_LIST_COUNT).unwrap(), 2);

        // 3. Single motion node is kept untouched.
        let single = make_node(0, 1, 0, 4, -5, 0);
        let single_list = link(&[&single]);
        let mut freed_single = Vec::new();
        assert_eq!(coalesce_mouse_motion_events_with(&m, single_list.at(), |addr| freed_single.push(addr)), 0);
        assert!(freed_single.is_empty());
        assert_eq!(m.i32(single_list.at() + EVENT_LIST_COUNT).unwrap(), 1);

        // 4. Empty list is a safe no-op.
        let empty_list = link(&[]);
        let mut freed_empty = Vec::new();
        assert_eq!(coalesce_mouse_motion_events_with(&m, empty_list.at(), |addr| freed_empty.push(addr)), 0);
        assert!(freed_empty.is_empty());

        // 5. All-motion list collapses to the final node, preserving its (x, y)
        //    and saturating extreme xrel/yrel sums.
        let x1 = make_node(0, 1, 0, i32::MAX, i32::MIN, 0).i32(0x20, 100).i32(0x24, 200);
        let x2 = make_node(0, 1, 0, 5, -5, 0).i32(0x20, 640).i32(0x24, 360);
        let all_motion = link(&[&x1, &x2]);
        let mut freed_all = Vec::new();
        assert_eq!(coalesce_mouse_motion_events_with(&m, all_motion.at(), |addr| freed_all.push(addr)), 1);
        assert_eq!(freed_all, [x1.at()]);
        assert_eq!(m.ptr(all_motion.at()).unwrap(), x2.at());
        assert_eq!(m.ptr(all_motion.at() + EVENT_LIST_TAIL).unwrap(), x2.at());
        assert_eq!(m.i32(all_motion.at() + EVENT_LIST_COUNT).unwrap(), 1);
        assert_eq!(m.i32(x2.at() + 0x20).unwrap(), 640);
        assert_eq!(m.i32(x2.at() + 0x24).unwrap(), 360);
        assert_eq!(m.i32(x2.at() + EVENT_XREL).unwrap(), i32::MAX);
        assert_eq!(m.i32(x2.at() + EVENT_YREL).unwrap(), i32::MIN);

        // 6. Non-coalescable variants (subtype != 0, high byte of u16 handled,
        //    pending_delete != 0) are left untouched.
        let sub_nonzero = make_node(0, 1, 1, 1, 1, 0);
        let hi_handled = make_node(0, 1, 0, 1, 1, 0x0100);
        let pend_del = make_node(0, 1, 0, 1, 1, 0).u8(EVENT_PENDING_DELETE, 1);
        let plain = make_node(0, 1, 0, 1, 1, 0);
        let variants = link(&[&sub_nonzero, &hi_handled, &pend_del, &plain]);
        let mut freed_var = Vec::new();
        assert_eq!(coalesce_mouse_motion_events_with(&m, variants.at(), |addr| freed_var.push(addr)), 0);
        assert!(freed_var.is_empty());

        // 7. Corrupted list invariants (count < 2, tail == node, broken prev)
        //    abort safely without freeing nodes.
        let c1 = make_node(0, 1, 0, 1, 1, 0);
        let c2 = make_node(0, 1, 0, 2, 2, 0);
        let bad_count = link(&[&c1, &c2]);
        bad_count.set(EVENT_LIST_COUNT, &1i32.to_le_bytes());
        let mut freed_bad = Vec::new();
        assert_eq!(coalesce_mouse_motion_events_with(&m, bad_count.at(), |addr| freed_bad.push(addr)), 0);
        assert!(freed_bad.is_empty());

        bad_count.set(EVENT_LIST_COUNT, &2i32.to_le_bytes());
        bad_count.set(EVENT_LIST_TAIL, &(c1.at() as u64).to_le_bytes());
        assert_eq!(coalesce_mouse_motion_events_with(&m, bad_count.at(), |addr| freed_bad.push(addr)), 0);
        assert!(freed_bad.is_empty());

        // 8. Coalescing a >256-node motion backlog uncovers a trailing wheel
        //    event for `event_list_has_wheel`'s 256-node bounded scan.
        let motions: Vec<Object> = (0..300).map(|_| make_node(0, 1, 0, 1, 0, 0)).collect();
        let wheel = make_node(0, 3, 4, 0, 0, 0);
        let mut refs: Vec<&Object> = motions.iter().collect();
        refs.push(&wheel);
        let backlog = link(&refs);
        assert!(!event_list_has_wheel(&m, backlog.at()), "300 motion nodes hide trailing wheel from 256-node scan");
        let mut freed_backlog = Vec::new();
        assert_eq!(coalesce_mouse_motion_events_with(&m, backlog.at(), |addr| freed_backlog.push(addr)), 299);
        assert_eq!(m.i32(backlog.at() + EVENT_LIST_COUNT).unwrap(), 2);
        assert!(event_list_has_wheel(&m, backlog.at()), "coalescing exposes trailing wheel event");
    }

    #[test]
    fn gui_wheel_blocking_and_edit_box_focus_read_native_gui_manager_state() {
        let img = Image::new();
        let m = img.memory();

        let elem = Object::new(GUI_ELEMENT_ALLOWS_WHEEL + 8).u8(GUI_ELEMENT_ALLOWS_WHEEL, 0);
        let edit_box = Object::new(GuiEditBox::LISTENER + GuiEditBox::FOCUSED + 0x200);
        let listener_addr = edit_box.at() + GuiEditBox::LISTENER;
        edit_box.set(GuiEditBox::LISTENER, &(m.at(EDIT_BOX_LISTENER) as u64).to_le_bytes());
        edit_box.set(GuiEditBox::FOCUSED, &[1]);

        let gui_mgr = Object::new(GUI_HOVERED.max(GuiManager::FOCUSED_LISTENER) + 8)
            .u64(GUI_HOVERED, elem.at() as u64)
            .u64(GuiManager::FOCUSED_LISTENER, listener_addr as u64);
        img.u64(GUI_MANAGER, gui_mgr.at() as u64);

        assert!(gui_blocks_wheel(m), "hovered element with allows_wheel == 0 must block map zoom");
        elem.set(GUI_ELEMENT_ALLOWS_WHEEL, &[1]);
        assert!(!gui_blocks_wheel(m));

        assert!(gui_edit_box_focused(m), "focused edit-box listener must report keyboard focus");
        edit_box.set(GuiEditBox::FOCUSED, &[0]);
        assert!(!gui_edit_box_focused(m));
    }

    #[test]
    fn local_command_queue_and_single_player_session_predicates_validate_native_fields() {
        use eu4_harmony_core_native::objects::{application::globals::APP, campaign::globals::WORLD};
        let img = Image::new();
        let m = img.memory();

        let queue = Object::new(0x200).u64(TBB_QUEUE_HEAD, 10).u64(TBB_QUEUE_INVALID, 2).u64(TBB_QUEUE_TAIL, 12);
        let handler = Object::new(0x200).u64(0, m.at(LOCAL_HANDLER_VTABLE) as u64).u32(LOCAL_HANDLER_LIST_COUNT, 0).u64(LOCAL_HANDLER_QUEUE, queue.at() as u64);
        let session = Object::new(SESSION_HANDLER + 8).u64(SESSION_HANDLER, handler.at() as u64);
        let world = Object::new(World::MULTIPLAYER + 8).i32(World::MULTIPLAYER, 0);
        let app = Object::new(0x400).u64(APP_SESSION, session.at() as u64);
        let idler = Object::new(InGameIdler::RETURN + 8);
        let idler_handle = InGameIdler::from_addr(idler.at()).unwrap();
        img.u64(WORLD, world.at() as u64);
        img.u64(APP, app.at() as u64);

        assert!(!local_command_queue_nonempty(m, session.at()), "tail == head + invalid means empty");
        queue.set(TBB_QUEUE_TAIL, &13u64.to_le_bytes());
        assert!(local_command_queue_nonempty(m, session.at()), "tail > head + invalid means queued item");
        queue.set(TBB_QUEUE_TAIL, &12u64.to_le_bytes());
        handler.set(LOCAL_HANDLER_LIST_COUNT, &1u32.to_le_bytes());
        assert!(local_command_queue_nonempty(m, session.at()), "non-empty staging list means queued item");

        assert_eq!(live_single_player_session(m, idler_handle), Some((app.at(), session.at())));
        world.set(World::MULTIPLAYER, &1i32.to_le_bytes());
        assert_eq!(live_single_player_session(m, idler_handle), None, "multiplayer session never offloads");
        world.set(World::MULTIPLAYER, &0i32.to_le_bytes());
        app.set(APP_MINIMIZED, &[1]);
        assert_eq!(live_single_player_session(m, idler_handle), None, "minimized app does not offload");
    }
}
