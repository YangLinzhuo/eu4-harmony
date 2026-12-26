//! L1/L2 input classification, cached GUI input hints, left-drag throttling,
//! and L1 frame-rate pacing policy (ADR simulation-runs-off-the-main-thread).
//!
//! Keeps all policy decisions for "which forwarded Win32 inputs stay on L1 vs
//! request a cooperative L2 yield" and "how long L1 sleeps and which Win32
//! message mask wakes it" inside one pure in-process module, cutting the
//! former bidirectional dependency between `window_input` and `drawing`.
use crate::input::ClientCursor;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{LPARAM, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    WM_CANCELMODE, WM_CAPTURECHANGED, WM_CHAR, WM_IME_CHAR, WM_IME_COMPOSITION, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_UNICHAR, WM_XBUTTONDBLCLK,
    WM_XBUTTONDOWN, WM_XBUTTONUP,
};

pub(super) const UNLIMITED: u32 = u32::MAX;

/// Minimum interval between cooperative L2 yields driven by left-button drag
/// (`WM_MOUSEMOVE` with `MK_LBUTTON`), keeping slider, scrollbar, popup-window,
/// and selection-box dragging responsive under Speed 5 while leaving simulation
/// unthrottled once the drag stops.
const L2_DRAG_YIELD_INTERVAL: Duration = Duration::from_millis(8);
/// Minimum interval between cooperative L2 yields driven by bare cursor motion
/// (`WM_MOUSEMOVE` without left or middle buttons) during long simulation days,
/// keeping button hover highlights, province selection outlines, cursor icons,
/// and tooltip contents responsive (~30 Hz) without costing any extra yields on
/// fast days (< 33 ms) or when the cursor is stationary.
const L2_HOVER_YIELD_INTERVAL: Duration = Duration::from_millis(33);
const MK_LBUTTON_MASK: WPARAM = 0x0001;
const MK_MBUTTON_MASK: WPARAM = 0x0010;
const WM_MOUSEHWHEEL: u32 = 0x020e;
const WM_IME_STARTCOMPOSITION: u32 = 0x010d;
const WM_IME_ENDCOMPOSITION: u32 = 0x010e;

/// Shared frame-rate limit and active/stopped state read across threads
/// (settings changes, simulation-thread gating, and dev performance reporting).
pub(super) struct FrameRateConfig {
    on: AtomicBool,
    stopped: AtomicBool,
    frame_rate_limit: AtomicU32,
    target_rate: AtomicU32,
}

impl FrameRateConfig {
    pub(super) const fn new() -> Self {
        Self { on: AtomicBool::new(false), stopped: AtomicBool::new(false), frame_rate_limit: AtomicU32::new(0), target_rate: AtomicU32::new(0) }
    }

    pub(super) fn resolve_rates(chosen: u32, display_rate: u32) -> (u32, u32) {
        match chosen {
            0 => (display_rate, display_rate),
            UNLIMITED => (0, display_rate),
            rate => (rate, rate),
        }
    }

    /// Target frame rate for full / main-menu / paused frames on the OS main
    /// thread, or `None` when no software wait should run:
    /// - `UNLIMITED`: never capped;
    /// - `vsync_active` with `Display` (`0`) or a cap `>= display_rate`:
    ///   hardware VSync already paces full frames at the display's exact
    ///   crystal without beat-frequency judder;
    /// - `!vsync_active` (any finite/display limit) or `vsync_active` with an
    ///   explicit cap strictly below `display_rate`: returns `Some(rate)`.
    pub(super) fn resolve_full_frame_rate(chosen: u32, display_rate: u32, vsync_active: bool) -> Option<u32> {
        match chosen {
            UNLIMITED => None,
            0 if vsync_active => None,
            0 => Some(display_rate.max(1)),
            rate if vsync_active && rate >= display_rate => None,
            rate => Some(rate),
        }
    }

    pub(super) fn is_running(&self) -> bool {
        self.on.load(Ordering::Relaxed) && eu4_harmony_core_base::sim_thread() != 0 && !self.stopped.load(Ordering::Acquire)
    }

    pub(super) fn set_on(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed);
    }

    pub(super) fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    pub(super) fn chosen_limit(&self) -> u32 {
        self.frame_rate_limit.load(Ordering::Relaxed)
    }

    pub(super) fn set_limit(&self, limit: eu4_harmony_core_base::settings::FrameRateLimit, display_rate: u32) {
        use eu4_harmony_core_base::settings::FrameRateLimit;
        let encoded = match limit {
            FrameRateLimit::Display => 0,
            FrameRateLimit::Hz(r) => r,
            FrameRateLimit::Unlimited => UNLIMITED,
        };
        self.frame_rate_limit.store(encoded, Ordering::Relaxed);
        let (perf_rate, _) = Self::resolve_rates(encoded, display_rate);
        self.target_rate.store(perf_rate, Ordering::Relaxed);
    }

    pub(super) fn set_target_rate(&self, rate: u32) {
        self.target_rate.store(rate, Ordering::Relaxed);
    }

    #[cfg(feature = "dev")]
    pub(super) fn target_interval(&self) -> Option<Duration> {
        let rate = self.target_rate.load(Ordering::Relaxed);
        (self.is_running() && rate != 0).then(|| Duration::from_secs_f64(1.0 / rate as f64))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MsgWakeMode {
    /// First wait for a deadline: `QS_ALLINPUT | MWMO_INPUTAVAILABLE`, which
    /// refreshes Windows' hung-window state (preventing 6 s DWM Ghost windows)
    /// and drains any input left behind when SDL's `WIN_PumpEvents` exits early.
    AllInput,
    /// Active left-button drag past its 8 ms throttle: wake on any newly
    /// arriving message (including `WM_MOUSEMOVE`) without spinning on already
    /// queued messages.
    AllNewInput,
    /// Subsequent wait for the same deadline after `WM_MOUSEMOVE` already woke
    /// once: wake immediately on clicks, keys, hotkeys, and synchronous
    /// `SendMessage` (`QS_KEY | QS_MOUSEBUTTON | QS_HOTKEY | QS_SENDMESSAGE`),
    /// ignoring high-rate `WM_MOUSEMOVE` so mouse motion cannot busy-spin while
    /// clicks and keys never sleep behind the L1 frame interval.
    DiscreteInputOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DeadlineWake {
    Reached,
    SimIdle,
    MessageArrived,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WaitPlan {
    /// Draw immediately without sleeping (unlimited rate or deadline already reached).
    DrawNow,
    /// Return immediately without drawing (simulation idle or L2 input pending).
    SkipDraw,
    /// Wait interruptibly until `until` using `wake_mode`.
    Wait { until: Instant, wake_mode: MsgWakeMode, capped_for_drag: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PaceOutcome {
    Draw,
    SkipDraw,
}

/// Cooperative mid-day L2 yield request classified for a forwarded Win32 message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum L2Request {
    /// Handle purely on L1 without waking or waiting on simulation.
    None,
    /// Urgent discrete input (click, key, IME, drag, wheel over known blocking GUI):
    /// waits up to `L2_YIELD_MAX_WAIT` and re-latches on timeout.
    Discrete,
    /// Best-effort hover refresh (bare cursor motion >= 4 px during a long yieldable
    /// day): waits briefly and drops on timeout so non-yielding stretches never stall L1.
    Hover,
}

/// One forwarded game-bound Win32 input message classified by [`InputPacingPolicy`].
#[derive(Clone, Copy, Debug)]
pub(super) struct ForwardedInput {
    pub(super) message: u32,
    pub(super) wparam: WPARAM,
    pub(super) lparam: LPARAM,
    pub(super) wheel_cursor: Option<ClientCursor>,
    pub(super) prepared_active: bool,
    pub(super) sim_can_yield: bool,
    pub(super) now: Instant,
}

/// Cached GUI hover/focus state refreshed under `WorldGate` at the end of every
/// full and L2 frame so Win32 `WndProc` never dereferences live GUI pointers
/// without holding a lock, while still noticing cursor motion onto new panels.
struct GuiInputHints {
    blocks_wheel: bool,
    edit_box_focused: bool,
    cursor_moved_for_hover: bool,
    last_l2_cursor: Option<ClientCursor>,
}

impl GuiInputHints {
    const fn new() -> Self {
        Self { blocks_wheel: false, edit_box_focused: false, cursor_moved_for_hover: false, last_l2_cursor: None }
    }

    fn refresh(&mut self, blocks_wheel: bool, edit_box_focused: bool, cursor: Option<ClientCursor>) {
        self.blocks_wheel = blocks_wheel;
        self.edit_box_focused = edit_box_focused;
        self.cursor_moved_for_hover = false;
        self.last_l2_cursor = cursor;
    }

    fn note_cursor_moved(&mut self, cursor: ClientCursor) {
        let Some(prev) = self.last_l2_cursor else {
            self.cursor_moved_for_hover = true;
            return;
        };
        if cursor.manhattan_distance(prev) >= 4 {
            self.cursor_moved_for_hover = true;
        }
    }

    fn wheel_needs_l2(&self) -> bool {
        self.blocks_wheel
    }

    fn clear(&mut self) {
        *self = Self::new();
    }
}

/// Main-thread L1/L2 input classification and L1 deadline/wakeup planner.
pub(super) struct InputPacingPolicy {
    hints: GuiInputHints,
    last_drag_l2: Option<Instant>,
    last_hover_l2: Option<Instant>,
    next_l1: Instant,
    last_msg_wake_until: Option<Instant>,
    display_rate: u32,
    display_checked: Option<Instant>,
}

impl InputPacingPolicy {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            hints: GuiInputHints::new(),
            last_drag_l2: None,
            last_hover_l2: None,
            next_l1: now,
            last_msg_wake_until: None,
            display_rate: 60,
            display_checked: None,
        }
    }

    /// Refreshes cached GUI hover/focus hints after a full or L2 frame while
    /// holding `WorldGate`.
    pub(super) fn refresh_hints(&mut self, blocks_wheel: bool, edit_box_focused: bool, cursor: Option<ClientCursor>, now: Instant) {
        self.hints.refresh(blocks_wheel, edit_box_focused, cursor);
        self.last_hover_l2 = Some(now);
    }

    /// Resets cached GUI hints and drag/hover throttles on quiesce or shutdown.
    pub(super) fn clear(&mut self) {
        self.hints.clear();
        self.last_drag_l2 = None;
        self.last_hover_l2 = None;
        self.last_msg_wake_until = None;
    }

    /// Classifies one game-bound Win32 message forwarded by `window_input`,
    /// updating cursor-motion and drag/hover throttle state.
    pub(super) fn on_forwarded_input(&mut self, input: ForwardedInput) -> L2Request {
        let ForwardedInput { message, wparam: forwarded_wparam, lparam, wheel_cursor, prepared_active, sim_can_yield, now } = input;
        if message == WM_MOUSEMOVE && prepared_active {
            self.hints.note_cursor_moved(ClientCursor::from_lparam(lparam));
        }
        let edit_box_focused = prepared_active && self.hints.edit_box_focused;
        if is_l2_discrete_input(message, forwarded_wparam, lparam, edit_box_focused) {
            if matches!(message, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK) {
                self.last_drag_l2 = Some(now);
            } else if message == WM_LBUTTONUP {
                self.last_drag_l2 = None;
            }
            return L2Request::Discrete;
        }
        if message == WM_MOUSEWHEEL {
            if prepared_active {
                if let Some(cursor) = wheel_cursor {
                    self.hints.note_cursor_moved(cursor);
                }
                // Only yield eagerly from `WndProc` when the last frame already
                // knew the cursor was over a wheel-blocking GUI element. When
                // the cursor moved from open map space, L1 runs a zero-mutation
                // live hit-test under `PresentationLock` so open-map zooming
                // stays instant while panel scrolling still escalates to L2.
                if self.hints.wheel_needs_l2() {
                    return L2Request::Discrete;
                }
            }
            return L2Request::None;
        }
        if message == WM_MOUSEMOVE {
            if (forwarded_wparam & MK_LBUTTON_MASK) != 0 {
                if self.last_drag_l2.is_none_or(|prev| now.saturating_duration_since(prev) >= L2_DRAG_YIELD_INTERVAL) {
                    self.last_drag_l2 = Some(now);
                    return L2Request::Discrete;
                }
                return L2Request::None;
            }
            self.last_drag_l2 = None;
            if prepared_active
                && sim_can_yield
                && (forwarded_wparam & MK_MBUTTON_MASK) == 0
                && self.hints.cursor_moved_for_hover
                && self.last_hover_l2.is_none_or(|prev| now.saturating_duration_since(prev) >= L2_HOVER_YIELD_INTERVAL)
            {
                self.last_hover_l2 = Some(now);
                return L2Request::Hover;
            }
            return L2Request::None;
        }
        if matches!(message, WM_KILLFOCUS | WM_CAPTURECHANGED | WM_CANCELMODE) {
            self.last_drag_l2 = None;
        }
        L2Request::None
    }

    fn active_drag_deadline(&self) -> Option<Instant> {
        self.last_drag_l2.map(|last| last + L2_DRAG_YIELD_INTERVAL)
    }

    fn refresh_display_rate(&mut self, chosen: u32, now: Instant, query_display: impl FnOnce() -> u32) -> (u32, u32) {
        if (chosen == 0 || chosen == UNLIMITED) && self.display_checked.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(1)) {
            self.display_rate = query_display();
            self.display_checked = Some(now);
        }
        FrameRateConfig::resolve_rates(chosen, self.display_rate)
    }

    fn refresh_display_rate_for_full(&mut self, chosen: u32, now: Instant, vsync_active: bool, query_display: impl FnOnce() -> u32) -> Option<u32> {
        if chosen == UNLIMITED {
            return None;
        }
        if (chosen == 0 || vsync_active) && self.display_checked.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(1)) {
            self.display_rate = query_display();
            self.display_checked = Some(now);
        }
        FrameRateConfig::resolve_full_frame_rate(chosen, self.display_rate, vsync_active)
    }

    /// Whether an unpaused staged full frame (either dispatching a new day or
    /// finishing between days before the next visual deadline) can skip
    /// redundant GPU presentation because `next_l1` has not been reached yet
    /// (preventing fast custom speeds and Speed 5 from exceeding
    /// `frame_rate_limit` without throttling simulation throughput).
    pub(super) fn should_skip_full_draw(
        &mut self,
        chosen: u32,
        now: Instant,
        vsync_active: bool,
        screenshot_active: bool,
        query_display: impl FnOnce() -> u32,
    ) -> bool {
        if screenshot_active {
            return false;
        }
        let Some(_) = self.refresh_display_rate_for_full(chosen, now, vsync_active, query_display) else {
            return false;
        };
        now < self.next_l1
    }

    /// Whether a best-effort hover-only mid-day L2 frame (`WM_MOUSEMOVE`
    /// without buttons) should defer GPU presentation to the next scheduled
    /// L1/full frame because `next_l1` has not been reached yet.
    ///
    /// Unlike [`Self::should_skip_full_draw`], this applies even under
    /// `Display` + hardware VSync so periodic ~30 Hz hover refreshes never
    /// double-present inside a single VSync interval and stall camera motion
    /// for a full display refresh period.
    pub(super) fn should_skip_hover_l2_draw(&self, chosen: u32, now: Instant, screenshot_active: bool) -> bool {
        if screenshot_active || chosen == UNLIMITED {
            return false;
        }
        now < self.next_l1
    }

    /// Plans a software deadline wait after a normal main-thread application
    /// frame when simulation is idle (main menu, paused, between Speed 1–4
    /// days, or simulation on the main thread). Returns `Some(until)` when the
    /// thread should sleep until `until`, or `None` when no wait is needed.
    ///
    /// When `next_day_due` is `Some(day_due)` (unpaused single-player session),
    /// the returned sleep deadline is capped at `day_due` while keeping
    /// `self.next_l1` at the visual frame deadline so a low frame rate limit
    /// never delays a faster custom game speed.
    pub(super) fn plan_idle_frame_wait(
        &mut self,
        chosen: u32,
        now: Instant,
        vsync_active: bool,
        next_day_due: Option<Instant>,
        query_display: impl FnOnce() -> u32,
    ) -> Option<Instant> {
        let Some(rate) = self.refresh_display_rate_for_full(chosen, now, vsync_active, query_display) else {
            self.next_l1 = now;
            self.last_msg_wake_until = None;
            return None;
        };
        let interval = Duration::from_secs_f64(1.0 / rate.max(1) as f64);
        self.last_msg_wake_until = None;
        let visual_until = if self.next_l1 > now {
            // Already advanced by `note_presented` during this frame; clamp in
            // case the player raised the frame-rate cap.
            let cap = now + interval;
            if self.next_l1 > cap {
                self.next_l1 = cap;
            }
            Some(self.next_l1)
        } else if now.saturating_duration_since(self.next_l1) < interval {
            self.next_l1 += interval;
            Some(self.next_l1)
        } else {
            // First frame or recovery after a stall/long frame: re-anchor
            // without adding an extra sleep on top of an already-late frame.
            self.next_l1 = now;
            None
        }?;
        let effective = match next_day_due {
            Some(day_due) => visual_until.min(day_due),
            None => visual_until,
        };
        (effective > now).then_some(effective)
    }

    /// Computes whether the OS main thread should skip L1 drawing, draw
    /// immediately, or wait interruptibly with a chosen Win32 wake mode.
    /// Also returns the resolved `perf_rate` when `chosen != UNLIMITED`.
    ///
    /// When `chosen == UNLIMITED` and `held_back` is true (a simulation
    /// crossing invalidated the staged frame so L1 cannot present until the
    /// day ends), falls back to the display refresh interval so the
    /// Above-Normal OS main thread sleeps interruptibly instead of busy-spinning.
    pub(super) fn plan_wait(
        &mut self,
        chosen: u32,
        now: Instant,
        sim_busy: bool,
        l2_pending: bool,
        held_back: bool,
        query_display: impl FnOnce() -> u32,
    ) -> (WaitPlan, Option<u32>) {
        if l2_pending || !sim_busy {
            return (WaitPlan::SkipDraw, None);
        }
        if chosen == UNLIMITED && !held_back {
            return (WaitPlan::DrawNow, None);
        }
        let (perf_rate, _) = self.refresh_display_rate(chosen, now, query_display);
        let reported_rate = (chosen != UNLIMITED).then_some(perf_rate);
        if self.next_l1 <= now {
            return (WaitPlan::DrawNow, reported_rate);
        }
        let until = self.next_l1;
        let drag_deadline = self.active_drag_deadline();
        let (effective, capped_for_drag) = match drag_deadline {
            Some(drag_until) if drag_until > now && drag_until < until => (drag_until, true),
            _ => (until, false),
        };
        let drag_due_now = drag_deadline.is_some_and(|d| d <= now);
        let wake_mode = if self.last_msg_wake_until != Some(effective) {
            MsgWakeMode::AllInput
        } else if drag_due_now {
            MsgWakeMode::AllNewInput
        } else {
            MsgWakeMode::DiscreteInputOnly
        };
        (WaitPlan::Wait { until: effective, wake_mode, capped_for_drag }, reported_rate)
    }

    /// Applies the outcome of an interruptible OS wait and decides whether the
    /// L1 frame should proceed to draw or return immediately to pump messages /
    /// take a day boundary.
    pub(super) fn apply_wake(
        &mut self,
        until: Instant,
        wake_mode: MsgWakeMode,
        capped_for_drag: bool,
        wake: DeadlineWake,
        sim_busy: bool,
        l2_pending: bool,
    ) -> PaceOutcome {
        match wake {
            DeadlineWake::Reached => {
                if capped_for_drag {
                    return PaceOutcome::SkipDraw;
                }
            }
            DeadlineWake::SimIdle => return PaceOutcome::SkipDraw,
            DeadlineWake::MessageArrived => {
                if matches!(wake_mode, MsgWakeMode::AllInput) {
                    self.last_msg_wake_until = Some(until);
                }
                return PaceOutcome::SkipDraw;
            }
        }
        if l2_pending || !sim_busy {
            PaceOutcome::SkipDraw
        } else {
            PaceOutcome::Draw
        }
    }

    /// Advances `next_l1` after any prepared frame (`L1`, `L2`, or full) has
    /// finished presenting—or after a held-back L1 turn under any limit—so the
    /// next L1 turn sleeps interruptibly before drawing instead of slamming into
    /// VSync or busy-spinning.
    pub(super) fn note_presented(
        &mut self,
        chosen: u32,
        draw_started: Instant,
        now: Instant,
        held_back: bool,
        query_display: impl FnOnce() -> u32,
    ) -> Option<u32> {
        if chosen == UNLIMITED && !held_back {
            self.next_l1 = now;
            self.last_msg_wake_until = None;
            return None;
        }
        let (perf_rate, pace_rate) = self.refresh_display_rate(chosen, now, query_display);
        let interval = Duration::from_secs_f64(1.0 / pace_rate.max(1) as f64);
        self.next_l1 = advance_next_l1(self.next_l1, draw_started, now, interval);
        self.last_msg_wake_until = None;
        (chosen != UNLIMITED).then_some(perf_rate)
    }
}

fn advance_next_l1(prev_next: Instant, draw_started: Instant, now: Instant, interval: Duration) -> Instant {
    let target =
        if prev_next <= draw_started && draw_started.saturating_duration_since(prev_next) < interval { prev_next + interval } else { draw_started + interval };
    target.max(now)
}

/// Whether a game-bound Windows message represents discrete L2 input (clicks,
/// keys, horizontal wheel, text/IME) that needs the live interface (`0x830fd0`),
/// as opposed to L1 presentation-only traffic (`WM_MOUSEMOVE`, middle-button
/// map drag, map wheel zoom, arrow-key panning without an active edit box, or
/// held modifier key auto-repeats).
fn is_l2_discrete_input(message: u32, wparam: WPARAM, lparam: LPARAM, edit_box_focused: bool) -> bool {
    const VK_SHIFT: WPARAM = 0x10;
    const VK_CONTROL: WPARAM = 0x11;
    const VK_MENU: WPARAM = 0x12;
    const VK_LEFT: WPARAM = 0x25;
    const VK_UP: WPARAM = 0x26;
    const VK_RIGHT: WPARAM = 0x27;
    const VK_DOWN: WPARAM = 0x28;
    const VK_LSHIFT: WPARAM = 0xa0;
    const VK_RMENU: WPARAM = 0xa5;
    const PREVIOUS_KEY_DOWN: LPARAM = 1 << 30;
    match message {
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_RBUTTONDBLCLK | WM_XBUTTONDOWN | WM_XBUTTONUP
        | WM_XBUTTONDBLCLK | WM_MOUSEHWHEEL => true,
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            if !edit_box_focused && matches!(wparam, VK_LEFT | VK_UP | VK_RIGHT | VK_DOWN) {
                return false;
            }
            let is_modifier = matches!(wparam, VK_SHIFT | VK_CONTROL | VK_MENU | VK_LSHIFT..=VK_RMENU);
            let is_repeat = (lparam & PREVIOUS_KEY_DOWN) != 0;
            !(is_modifier && is_repeat)
        }
        WM_KEYUP | WM_SYSKEYUP => edit_box_focused || !matches!(wparam, VK_LEFT | VK_UP | VK_RIGHT | VK_DOWN),
        WM_CHAR | WM_UNICHAR | WM_IME_CHAR | WM_IME_COMPOSITION | WM_IME_STARTCOMPOSITION | WM_IME_ENDCOMPOSITION => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_F15, VK_LEFT, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_UP};
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_MBUTTONDOWN;

    fn pack_lparam(x: i16, y: i16) -> LPARAM {
        ((x as u16 as usize) | ((y as u16 as usize) << 16)) as LPARAM
    }

    fn forwarded(message: u32, wparam: WPARAM, lparam: LPARAM, now: Instant) -> ForwardedInput {
        ForwardedInput { message, wparam, lparam, wheel_cursor: None, prepared_active: true, sim_can_yield: true, now }
    }

    fn forwarded_wheel(cursor: ClientCursor, now: Instant) -> ForwardedInput {
        ForwardedInput { message: WM_MOUSEWHEEL, wparam: 0, lparam: 0, wheel_cursor: Some(cursor), prepared_active: true, sim_can_yield: true, now }
    }

    #[test]
    fn resolves_display_bounded_and_unlimited_frame_rates() {
        assert_eq!(FrameRateConfig::resolve_rates(0, 144), (144, 144));
        assert_eq!(FrameRateConfig::resolve_rates(60, 144), (60, 60));
        assert_eq!(FrameRateConfig::resolve_rates(UNLIMITED, 144), (0, 144));

        // Full-frame pacing skips software waits when hardware VSync already
        // bounds the display rate (avoiding beat-frequency judder), while
        // enforcing caps below the display rate and every non-unlimited cap
        // when VSync is off.
        assert_eq!(FrameRateConfig::resolve_full_frame_rate(0, 144, true), None);
        assert_eq!(FrameRateConfig::resolve_full_frame_rate(144, 144, true), None);
        assert_eq!(FrameRateConfig::resolve_full_frame_rate(240, 144, true), None);
        assert_eq!(FrameRateConfig::resolve_full_frame_rate(60, 144, true), Some(60));
        assert_eq!(FrameRateConfig::resolve_full_frame_rate(0, 144, false), Some(144));
        assert_eq!(FrameRateConfig::resolve_full_frame_rate(60, 144, false), Some(60));
        assert_eq!(FrameRateConfig::resolve_full_frame_rate(240, 144, false), Some(240));
        assert_eq!(FrameRateConfig::resolve_full_frame_rate(UNLIMITED, 144, false), None);
        assert_eq!(FrameRateConfig::resolve_full_frame_rate(UNLIMITED, 144, true), None);
    }

    #[test]
    fn idle_frame_wait_and_full_draw_skip_pace_cleanly_without_drift() {
        let t0 = Instant::now();
        let mut policy = InputPacingPolicy::new(t0);
        let interval_60 = Duration::from_secs_f64(1.0 / 60.0);

        // First frame after a gap re-anchors without sleeping.
        let t1 = t0 + Duration::from_millis(100);
        assert_eq!(policy.plan_idle_frame_wait(60, t1, false, None, || 144), None);

        // Fast subsequent frames (2 ms draw) keep exact 60 Hz cadence without drift.
        let f2 = t1 + Duration::from_millis(2);
        assert_eq!(policy.plan_idle_frame_wait(60, f2, false, None, || 144), Some(t1 + interval_60));
        let f3 = t1 + interval_60 + Duration::from_millis(2);
        assert_eq!(policy.plan_idle_frame_wait(60, f3, false, None, || 144), Some(t1 + interval_60 + interval_60));

        // When a staged full frame already advanced `next_l1` into the future,
        // `plan_idle_frame_wait` waits for that deadline without double-advancing,
        // and clamps if the player raises the cap.
        let before_deadline = t1 + interval_60 + Duration::from_millis(4);
        assert_eq!(policy.plan_idle_frame_wait(60, before_deadline, false, None, || 144), Some(t1 + interval_60 + interval_60));
        let interval_144 = Duration::from_secs_f64(1.0 / 144.0);
        assert_eq!(policy.plan_idle_frame_wait(144, before_deadline, false, None, || 144), Some(before_deadline + interval_144));

        // Unpaused day due sooner than the visual frame deadline caps sleep at
        // `day_due` without pulling `next_l1` forward, so fast custom speeds
        // stay unthrottled while visual frames stay at the chosen FPS cap.
        let cap30_base = t1 + Duration::from_secs(1);
        let interval_30 = Duration::from_secs_f64(1.0 / 30.0);
        let _ = policy.note_presented(30, cap30_base, cap30_base + Duration::from_millis(2), false, || 144);
        let after_day = cap30_base + Duration::from_millis(5);
        let fast_day_due = cap30_base + Duration::from_millis(17);
        assert_eq!(policy.plan_idle_frame_wait(30, after_day, false, Some(fast_day_due), || 144), Some(fast_day_due));
        assert!(policy.should_skip_full_draw(30, fast_day_due, false, false, || 144));
        assert_eq!(policy.plan_idle_frame_wait(30, fast_day_due, false, Some(cap30_base + Duration::from_millis(50)), || 144), Some(cap30_base + interval_30));
        // An already-due day (e.g. unlimited speed) skips sleeping altogether.
        assert_eq!(policy.plan_idle_frame_wait(30, after_day, false, Some(after_day), || 144), None);

        // Fast Speed 5 full frames skip redundant draws before `next_l1`, but
        // draw once the deadline arrives, when a screenshot is active, or when
        // pacing is inactive (Unlimited / hardware VSync at display rate).
        let _ = policy.note_presented(60, t1, t1 + Duration::from_millis(1), false, || 144);
        let mid_interval = t1 + Duration::from_millis(4);
        assert!(policy.should_skip_full_draw(60, mid_interval, false, false, || 144));
        assert!(policy.should_skip_full_draw(60, mid_interval, true, false, || 144));
        assert!(!policy.should_skip_full_draw(60, mid_interval, false, true, || 144));
        assert!(!policy.should_skip_full_draw(0, mid_interval, true, false, || 144));
        assert!(!policy.should_skip_full_draw(UNLIMITED, mid_interval, false, false, || 144));
        assert!(!policy.should_skip_full_draw(60, t1 + interval_60, false, false, || 144));

        // Hover-only L2 defers redundant GPU presentation before `next_l1` even
        // under `Display` (0) + VSync, while still presenting immediately for
        // Unlimited, active screenshots, or once `next_l1` is reached.
        let _ = policy.note_presented(0, t1, t1 + Duration::from_millis(1), false, || 120);
        let interval_120 = Duration::from_secs_f64(1.0 / 120.0);
        assert!(policy.should_skip_hover_l2_draw(0, t1 + Duration::from_millis(3), false));
        assert!(policy.should_skip_hover_l2_draw(60, t1 + Duration::from_millis(3), false));
        assert!(policy.should_skip_hover_l2_draw(240, t1 + Duration::from_millis(3), false));
        assert!(!policy.should_skip_hover_l2_draw(0, t1 + Duration::from_millis(3), true));
        assert!(!policy.should_skip_hover_l2_draw(UNLIMITED, t1 + Duration::from_millis(3), false));
        assert!(!policy.should_skip_hover_l2_draw(0, t1 + interval_120, false));
        assert!(!policy.should_skip_hover_l2_draw(0, t1 + interval_120 + Duration::from_millis(1), false));
        // After `plan_idle_frame_wait` re-anchors `next_l1 = now` under Display + VSync,
        // hover L2 is no longer before `next_l1`.
        let reanchor = t1 + Duration::from_millis(4);
        assert_eq!(policy.plan_idle_frame_wait(0, reanchor, true, None, || 120), None);
        assert!(!policy.should_skip_hover_l2_draw(0, reanchor, false));
    }

    #[test]
    fn forwarded_input_classifies_discrete_keys_edit_arrows_wheel_motion_and_drag_throttle() {
        let t0 = Instant::now();
        let mut policy = InputPacingPolicy::new(t0);
        let repeat_lparam: LPARAM = 1 << 30;

        // Discrete clicks, keys, IME, horizontal wheel, and initial modifier press yield immediately.
        assert_eq!(policy.on_forwarded_input(forwarded(WM_RBUTTONDOWN, 0, 0, t0)), L2Request::Discrete);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_XBUTTONDOWN, 0, 0, t0)), L2Request::Discrete);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_MOUSEHWHEEL, 0, 0, t0)), L2Request::Discrete);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_KEYDOWN, VK_SPACE as usize, 0, t0)), L2Request::Discrete);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_KEYDOWN, VK_F15 as usize, 0, t0)), L2Request::Discrete);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_CHAR, 'a' as usize, 0, t0)), L2Request::Discrete);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_IME_STARTCOMPOSITION, 0, 0, t0)), L2Request::Discrete);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_KEYDOWN, VK_SHIFT as usize, 0, t0)), L2Request::Discrete);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_KEYDOWN, VK_SHIFT as usize, repeat_lparam, t0)), L2Request::None);

        // Map panning (middle button, short mouse move, arrows without edit box) stays on L1.
        policy.refresh_hints(false, false, Some(ClientCursor::new(500, 400)), t0);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_MBUTTONDOWN, 0, 0, t0)), L2Request::None);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_KEYDOWN, VK_LEFT as usize, 0, t0)), L2Request::None);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_KEYDOWN, VK_UP as usize, 0, t0)), L2Request::None);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_KEYDOWN, VK_RIGHT as usize, 0, t0)), L2Request::None);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_KEYDOWN, VK_DOWN as usize, 0, t0)), L2Request::None);

        // Sub-4px jitter keeps map wheel and hover on L1; >= 4px motion keeps
        // map wheel on L1 from WndProc so L1's live hit-test decides.
        assert_eq!(policy.on_forwarded_input(forwarded(WM_MOUSEMOVE, 0, pack_lparam(501, 401), t0 + Duration::from_millis(5))), L2Request::None);
        assert_eq!(policy.on_forwarded_input(forwarded_wheel(ClientCursor::new(501, 401), t0 + Duration::from_millis(5))), L2Request::None);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_MOUSEMOVE, 0, pack_lparam(520, 400), t0 + Duration::from_millis(10))), L2Request::None);
        assert_eq!(policy.on_forwarded_input(forwarded_wheel(ClientCursor::new(520, 400), t0 + Duration::from_millis(10))), L2Request::None);

        // Sustained bare cursor motion during a long yieldable day requests a
        // best-effort Hover L2 yield every 33 ms, never during middle-drag or
        // non-yielding autosaves (`sim_can_yield == false`).
        assert_eq!(policy.on_forwarded_input(forwarded(WM_MOUSEMOVE, MK_MBUTTON_MASK, pack_lparam(540, 400), t0 + L2_HOVER_YIELD_INTERVAL)), L2Request::None);
        assert_eq!(
            policy
                .on_forwarded_input(ForwardedInput { sim_can_yield: false, ..forwarded(WM_MOUSEMOVE, 0, pack_lparam(540, 400), t0 + L2_HOVER_YIELD_INTERVAL) }),
            L2Request::None
        );
        assert_eq!(policy.on_forwarded_input(forwarded(WM_MOUSEMOVE, 0, pack_lparam(540, 400), t0 + L2_HOVER_YIELD_INTERVAL)), L2Request::Hover);
        assert_eq!(
            policy.on_forwarded_input(forwarded(WM_MOUSEMOVE, 0, pack_lparam(560, 400), t0 + L2_HOVER_YIELD_INTERVAL + Duration::from_millis(10))),
            L2Request::None
        );

        // Refreshing over a scrollable panel + focused edit box keeps wheel and arrow keys on Discrete L2.
        policy.refresh_hints(true, true, Some(ClientCursor::new(520, 400)), t0);
        assert_eq!(policy.on_forwarded_input(forwarded_wheel(ClientCursor::new(520, 400), t0)), L2Request::Discrete);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_KEYDOWN, VK_LEFT as usize, 0, t0)), L2Request::Discrete);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_KEYUP, VK_RIGHT as usize, 0, t0)), L2Request::Discrete);

        // Left-button drag throttles Discrete L2 yields to 8 ms and resets on release or focus loss.
        assert_eq!(policy.on_forwarded_input(forwarded(WM_LBUTTONDOWN, MK_LBUTTON_MASK, 0, t0)), L2Request::Discrete);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_MOUSEMOVE, MK_LBUTTON_MASK, pack_lparam(525, 400), t0 + Duration::from_millis(3))), L2Request::None);
        assert_eq!(
            policy.on_forwarded_input(forwarded(WM_MOUSEMOVE, MK_LBUTTON_MASK, pack_lparam(530, 400), t0 + L2_DRAG_YIELD_INTERVAL)),
            L2Request::Discrete
        );
        assert_eq!(policy.on_forwarded_input(forwarded(WM_LBUTTONUP, 0, 0, t0 + Duration::from_millis(12))), L2Request::Discrete);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_MOUSEMOVE, 0, pack_lparam(535, 400), t0 + Duration::from_millis(25))), L2Request::None);
    }

    #[test]
    fn l1_wait_plan_switches_wake_modes_caps_for_drag_and_reanchors_after_present() {
        let t0 = Instant::now();
        let mut policy = InputPacingPolicy::new(t0);
        // Pace at 60 Hz (~16.67 ms interval) so 8 ms drag deadline falls strictly inside it.
        let _ = policy.note_presented(60, t0, t0 + Duration::from_millis(1), false, || 60);
        let interval = Duration::from_secs_f64(1.0 / 60.0);
        let l1_deadline = t0 + interval;

        // First wait uses AllInput to keep Windows hung-window check happy.
        let t1 = t0 + Duration::from_millis(2);
        let (plan, rate) = policy.plan_wait(60, t1, true, false, false, || 60);
        assert_eq!(rate, Some(60));
        assert_eq!(plan, WaitPlan::Wait { until: l1_deadline, wake_mode: MsgWakeMode::AllInput, capped_for_drag: false });

        // Waking early on WM_MOUSEMOVE skips drawing and downgrades subsequent waits to DiscreteInputOnly.
        assert_eq!(policy.apply_wake(l1_deadline, MsgWakeMode::AllInput, false, DeadlineWake::MessageArrived, true, false), PaceOutcome::SkipDraw);
        let (plan2, _) = policy.plan_wait(60, t1 + Duration::from_millis(1), true, false, false, || 60);
        assert_eq!(plan2, WaitPlan::Wait { until: l1_deadline, wake_mode: MsgWakeMode::DiscreteInputOnly, capped_for_drag: false });

        // Starting a left-button drag caps the L1 wait at last_drag + 8 ms and returns SkipDraw when reached.
        let drag_start = t0 + Duration::from_millis(3);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_LBUTTONDOWN, MK_LBUTTON_MASK, 0, drag_start)), L2Request::Discrete);
        let drag_deadline = drag_start + L2_DRAG_YIELD_INTERVAL;
        let (drag_plan, _) = policy.plan_wait(60, drag_start + Duration::from_millis(1), true, false, false, || 60);
        assert_eq!(drag_plan, WaitPlan::Wait { until: drag_deadline, wake_mode: MsgWakeMode::AllInput, capped_for_drag: true });
        assert_eq!(policy.apply_wake(drag_deadline, MsgWakeMode::AllInput, true, DeadlineWake::Reached, true, false), PaceOutcome::SkipDraw);

        // Once past the 8 ms drag deadline while `l1_deadline` already completed
        // its initial `AllInput` wake, waiting on `l1_deadline` uses `AllNewInput`
        // so the next mouse move wakes immediately without busy-spinning.
        let after_drag_due = drag_deadline + Duration::from_millis(1);
        let (due_plan, _) = policy.plan_wait(60, after_drag_due, true, false, false, || 60);
        assert_eq!(due_plan, WaitPlan::Wait { until: l1_deadline, wake_mode: MsgWakeMode::AllNewInput, capped_for_drag: false });

        // Presenting clears `last_msg_wake_until` and re-anchors after a long full frame.
        let full_start = t0 + Duration::from_millis(40);
        let _ = policy.note_presented(60, full_start, full_start + Duration::from_millis(2), false, || 60);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_LBUTTONUP, 0, 0, full_start + Duration::from_millis(2))), L2Request::Discrete);
        let (reanchored, _) = policy.plan_wait(60, full_start + Duration::from_millis(3), true, false, false, || 60);
        assert_eq!(reanchored, WaitPlan::Wait { until: full_start + interval, wake_mode: MsgWakeMode::AllInput, capped_for_drag: false });

        // Pending L2 or idle sim skips drawing immediately; unlimited draws immediately when not held back.
        assert_eq!(policy.plan_wait(60, full_start + Duration::from_millis(3), true, true, false, || 60).0, WaitPlan::SkipDraw);
        assert_eq!(policy.plan_wait(60, full_start + Duration::from_millis(3), false, false, false, || 60).0, WaitPlan::SkipDraw);
        assert_eq!(policy.plan_wait(UNLIMITED, full_start + Duration::from_millis(3), true, false, false, || 60).0, WaitPlan::DrawNow);
    }

    #[test]
    fn unlimited_mode_paces_at_display_rate_while_held_back_and_resumes_uncapped() {
        let t0 = Instant::now();
        let mut policy = InputPacingPolicy::new(t0);

        // Normal unlimited draw does not advance next_l1 and draws immediately.
        assert_eq!(policy.note_presented(UNLIMITED, t0, t0 + Duration::from_millis(1), false, || 120), None);
        assert_eq!(policy.plan_wait(UNLIMITED, t0 + Duration::from_millis(1), true, false, false, || 120), (WaitPlan::DrawNow, None));

        // When held back by a crossing, unlimited paces at the display refresh
        // rate instead of spinning at 100% CPU, while keeping perf_rate unset.
        let held_start = t0 + Duration::from_millis(20);
        assert_eq!(policy.note_presented(UNLIMITED, held_start, held_start + Duration::from_micros(200), true, || 120), None);
        let expected_until = held_start + Duration::from_secs_f64(1.0 / 120.0);
        assert_eq!(
            policy.plan_wait(UNLIMITED, held_start + Duration::from_millis(1), true, false, true, || 120),
            (WaitPlan::Wait { until: expected_until, wake_mode: MsgWakeMode::AllInput, capped_for_drag: false }, None)
        );

        // Once the crossing clears, unlimited draws immediately again.
        assert_eq!(policy.plan_wait(UNLIMITED, held_start + Duration::from_millis(1), true, false, false, || 120), (WaitPlan::DrawNow, None));

        // After a real uncapped present, stale `next_l1` and `last_msg_wake_until`
        // from an earlier held-back day are cleared so the next held-back day
        // starts fresh with `AllInput` and no leftover deadline.
        assert_eq!(policy.apply_wake(expected_until, MsgWakeMode::AllInput, false, DeadlineWake::MessageArrived, true, false), PaceOutcome::SkipDraw);
        let full_now = held_start + Duration::from_millis(3);
        assert_eq!(policy.note_presented(UNLIMITED, full_now, full_now, false, || 120), None);
        assert_eq!(policy.plan_wait(UNLIMITED, full_now + Duration::from_millis(1), true, false, true, || 120), (WaitPlan::DrawNow, None));
        let day2_held = full_now + Duration::from_millis(1);
        assert_eq!(policy.note_presented(UNLIMITED, day2_held, day2_held, true, || 120), None);
        let day2_until = full_now + Duration::from_secs_f64(1.0 / 120.0);
        assert_eq!(
            policy.plan_wait(UNLIMITED, day2_held + Duration::from_millis(1), true, false, true, || 120),
            (WaitPlan::Wait { until: day2_until, wake_mode: MsgWakeMode::AllInput, capped_for_drag: false }, None)
        );

        // Switching from a low cap (30 Hz) to UNLIMITED clears the old 33.3 ms
        // deadline on the first uncapped present before a subsequent crossing.
        let low_cap_t = day2_held + Duration::from_millis(30);
        let _ = policy.note_presented(30, low_cap_t, low_cap_t, false, || 120);
        let switched_t = low_cap_t + Duration::from_millis(2);
        assert_eq!(policy.note_presented(UNLIMITED, switched_t, switched_t, false, || 120), None);
        assert_eq!(policy.plan_wait(UNLIMITED, switched_t + Duration::from_millis(1), true, false, true, || 120), (WaitPlan::DrawNow, None));

        // Active left-button drag still caps held-back unlimited waits at 8 ms.
        let drag_base = switched_t + Duration::from_secs(2);
        assert_eq!(policy.note_presented(UNLIMITED, drag_base, drag_base, true, || 60), None);
        let drag_start = drag_base + Duration::from_millis(1);
        assert_eq!(policy.on_forwarded_input(forwarded(WM_LBUTTONDOWN, MK_LBUTTON_MASK, 0, drag_start)), L2Request::Discrete);
        assert_eq!(
            policy.plan_wait(UNLIMITED, drag_start + Duration::from_millis(1), true, false, true, || 60),
            (WaitPlan::Wait { until: drag_start + L2_DRAG_YIELD_INTERVAL, wake_mode: MsgWakeMode::AllInput, capped_for_drag: true }, None)
        );
    }
}
