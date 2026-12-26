//! Batch per-join war refreshes and paused minimap redraws inside
//! `CDeclareWarAction::AddParticipants` (`0x502e80`) and the accept path of
//! `CCallAllyAction::Execute` (`0x53e100`), plus in-place enemy-list string
//! building on the decline path of `0x53e100`.
//!
//! Three overlapping stalls strike when a country with many subjects declares
//! war (especially against a target with allies):
//! 1. Inside `0x501290 -> 0x502e80`, every automatically joining subject
//!    (`case 4, 7, 9, 12, 13, 17`) synchronously runs `0x4e51e0 -> 0x4ea820 ->
//!    0x53e100 -> 0xd89cd0`/`0xd8caf0`. Each join iterates over every
//!    participant already in the war and calls `CCountry::UpdateWarStatus`
//!    (`0x363f40`, running `CalculateModifier` `0x327dc0 -> 0x93d130 ->
//!    0x3ca1a0` liberty desire across all sibling subjects: O(N^3) work),
//!    followed by `0x3648b0` (combat/army/fort updates) in `0x53e100`, and
//!    then `0x4ea820` calls `0x10b6c50` (minimap redraw) once per subject when
//!    paused.
//! 2. When a non-subject ally subsequently accepts (`action+0x34 == 2`) a
//!    queued call to arms via `0x14ca870 -> 0x4e7c50 -> 0x4ea820 -> 0x53e100`
//!    with `action+0x50 == 1`, `0x53d710` populates `0x53e100`'s enemy list
//!    from `country+0x1b88` (all `N` enemies on the opposing side) and
//!    `0x53e100` loops over every enemy, calling `0xd8f790(war)`
//!    (`CCountry::RefreshKnowledge` `0x93fe30` for every war participant) and
//!    `0x3648b0` on *every* iteration for the same war — O(M * N^2) full
//!    knowledge refreshes across `M` accepting allies.
//! 3. When an ally declines (`action+0x34 == 1`) a call to arms against a
//!    large enemy swarm, `0x540f30..0x540fd1` builds the `ALLY_REFUSED_CALL` /
//!    `OTHER_DECLINED_CALL` enemy-names string `[rbp+0x168]` by running
//!    `str = str + ", "` (`0x143f50`) and `str = str + name` (`0x93d30`) across
//!    all `N` attackers on every enemy-list iteration — O(N^3) string copying
//!    (~2.2 GB per declining ally). Replacing those two concatenations with
//!    in-place `game_string::append` (`0x932f0`) produces the exact same
//!    byte-for-byte string in amortized O(1) per append.
//!
//! While inside `0x502e80` or the accept (`action+0x34 == 2`) path of
//! `0x53e100`, this speed-up defers and deduplicates:
//! 1. `0x363f40` (`CCountry::UpdateWarStatus`), preserving first-seen country
//!    order, keeping the latest `date`, and OR-ing the two boolean flags;
//! 2. `0x3648b0` (post-war-change combat/army/fort update), preserving
//!    first-seen country order and OR-ing its boolean flag;
//! 3. `0xd8f790` (war country-knowledge refresh), deduplicated per war;
//! 4. `0x4eb0b0` (`call 0x10b6c50`, paused minimap redraw inside `0x4ea820`),
//!    coalesced per minimap pointer until the outermost batch exits.
//!
//! Opinion cache updates (`0xa6f540 -> 0x38b340`) stay immediate so every
//! flushed `0x363f40` observes the updated "+25 In War Together" opinion when
//! computing subject liberty desire. Standalone `0x53e100` accept calls also
//! flush simulation at `0x5404a0` (right after the enemy loop, before HRE
//! defense discovery checks at `0x540626` and `OTHERMILALLHONOUR` at
//! `0x540880`). Before any reader or scripted hook that can inspect war status
//! or country modifiers (`0x506810`, `0x542a00`, `0x4ea1e0`, `0x507200`,
//! `0x328c70`, `0x4e51e0` when `enemy_tag` is empty or `param4 == 1 && param6
//! != 0`, non-empty `on_action` execution `0x943d00`, or non-empty scripted
//! diplomatic-action triggers/effects `0x4ebdb0` / `0x4ec4d0`), a scoped
//! `BarrierGuard` flushes pending simulation updates in strict causal order
//! (`0x363f40`, then `0x3648b0`, then `0xd8f790`) and suspends deferral until
//! the barrier returns.

use eu4_harmony_core_base::called_by_game;
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::objects::campaign::functions::{PERFORM_ACTION, PERFORM_ACTION_BYTES};
use eu4_harmony_core_native::objects::{diplomacy::functions::ACCEPTS as WOULD_AI_ACCEPT_FN, map_rva::MINIMAP_REDRAW, DiplomaticAction};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::SpeedUp;
use std::cell::RefCell;

const ADD_WAR_PARTICIPANTS: usize = 0x502e80;
const CALL_ALLY_EXECUTE: usize = 0x53e100;
const UPDATE_WAR_STATUS: usize = 0x363f40;
const ON_WAR_CHANGED: usize = 0x3648b0;
const REFRESH_WAR_KNOWLEDGE: usize = 0xd8f790;

const CALL_AI_ALLY: usize = 0x506810;
const COPY_CALL_ALLY_ACTION: usize = 0x542a00;
const WOULD_AI_ACCEPT: usize = WOULD_AI_ACCEPT_FN.rva();
const STABILITY_HIT_CHECK: usize = 0x507200;
const DISPATCH_CALL_ALLY: usize = 0x4e51e0;
const ADD_TEMP_MODIFIER: usize = 0x328c70;

const ON_ACTION_HAS_WORK_VTABLE_OFF: usize = 0x40;

const SCRIPTED_DIPLO_ALLOWED: usize = 0x4ebdb0;
const SCRIPTED_DIPLO_EFFECT: usize = 0x4ec4d0;
const SCRIPTED_DIPLO_TABLE: usize = 0x242bba0;
const SCRIPTED_DIPLO_FALLBACK: usize = 0x233fe30;
const SCRIPTED_DIPLO_TABLE_READY: usize = 0x18;
const SCRIPTED_DIPLO_ENTRY_TOKEN: usize = 0x30;
const SCRIPTED_DIPLO_TRIGGERS_BEGIN: usize = 0x38;
const SCRIPTED_DIPLO_TRIGGERS_END: usize = 0x40;
const SCRIPTED_DIPLO_EFFECTS_BEGIN: usize = 0x98;
const SCRIPTED_DIPLO_EFFECTS_END: usize = 0xa0;

const POST_ACCEPT_LOOP_CALL: usize = 0x5404a0;
const POST_ACCEPT_LOOP_NEXT: usize = 0x5404a7;

const DIPLO_MINIMAP_CALL: usize = 0x4eb0b0;
const DIPLO_MINIMAP_NEXT: usize = 0x4eb0b5;
const MINIMAP_UPDATE: usize = MINIMAP_REDRAW;

const APPEND_SEP_CALL: usize = 0x540f3a;
const APPEND_SEP_NEXT: usize = 0x540f8c;
const APPEND_NAME_CALL: usize = 0x540fa3;
const APPEND_NAME_NEXT: usize = 0x540fd1;

type AddWarParticipants = unsafe extern "C" fn(usize, u64, u64, usize, u8, u8);
type CallAllyExecute = unsafe extern "C" fn(usize);
type UpdateWarStatus = unsafe extern "C" fn(usize, i32, u8, u8);
type OnWarChanged = unsafe extern "C" fn(usize, u8);
type RefreshWarKnowledge = unsafe extern "C" fn(usize);

type CallAiAlly = unsafe extern "C" fn(usize, usize, usize, usize, usize, usize);
type CopyCallAllyAction = unsafe extern "C" fn(usize) -> usize;
type WouldAiAccept = unsafe extern "C" fn(usize, usize) -> u8;
type StabilityHitCheck = unsafe extern "C" fn(usize, usize, usize, usize, usize) -> usize;
type DispatchCallAlly = unsafe extern "C" fn(usize, usize, usize, usize, usize, usize, usize, usize);
type AddTempModifier = unsafe extern "C" fn(usize, usize, i32, u8, u8, usize, usize, u8);
type OnActionExecute = unsafe extern "C" fn(usize, usize, usize);
type OnActionHasWork = unsafe extern "C" fn(usize) -> u8;
type ScriptedDiploAllowed = unsafe extern "C" fn(usize, usize) -> u8;
type ScriptedDiploEffect = unsafe extern "C" fn(usize);
type MinimapUpdate = unsafe extern "C" fn(usize, u32);

static ORIGINAL_ADD_WAR_PARTICIPANTS: Function<AddWarParticipants> = Function::new();
static ORIGINAL_CALL_ALLY_EXECUTE: Function<CallAllyExecute> = Function::new();
static ORIGINAL_UPDATE_WAR_STATUS: Function<UpdateWarStatus> = Function::new();
static ORIGINAL_ON_WAR_CHANGED: Function<OnWarChanged> = Function::new();
static ORIGINAL_REFRESH_WAR_KNOWLEDGE: Function<RefreshWarKnowledge> = Function::new();

static ORIGINAL_CALL_AI_ALLY: Function<CallAiAlly> = Function::new();
static ORIGINAL_COPY_CALL_ALLY_ACTION: Function<CopyCallAllyAction> = Function::new();
static ORIGINAL_WOULD_AI_ACCEPT: Function<WouldAiAccept> = Function::new();
static ORIGINAL_STABILITY_HIT_CHECK: Function<StabilityHitCheck> = Function::new();
static ORIGINAL_DISPATCH_CALL_ALLY: Function<DispatchCallAlly> = Function::new();
static ORIGINAL_ADD_TEMP_MODIFIER: Function<AddTempModifier> = Function::new();
static ORIGINAL_ON_ACTION_EXECUTE: Function<OnActionExecute> = Function::new();
static ORIGINAL_SCRIPTED_DIPLO_ALLOWED: Function<ScriptedDiploAllowed> = Function::new();
static ORIGINAL_SCRIPTED_DIPLO_EFFECT: Function<ScriptedDiploEffect> = Function::new();
static MINIMAP_UPDATE_FN: Function<MinimapUpdate> = Function::new();

pub const SPEED_UP: SpeedUp = SpeedUp::new("war-declare-batch", "frames", points, false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WarStatusEntry {
    country: usize,
    date: i32,
    param3: u8,
    param4: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WarPostEntry {
    country: usize,
    param2: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MinimapEntry {
    minimap: usize,
    flag: u32,
}

#[derive(Default)]
struct BatchState {
    depth: usize,
    paused: usize,
    flushing: bool,
    war_status: Vec<WarStatusEntry>,
    war_post: Vec<WarPostEntry>,
    knowledge_wars: Vec<usize>,
    minimaps: Vec<MinimapEntry>,
}

impl BatchState {
    fn is_deferring_simulation(&self) -> bool {
        self.depth > 0 && self.paused == 0 && !self.flushing
    }

    fn is_deferring_minimap(&self) -> bool {
        self.depth > 0 && !self.flushing
    }

    fn has_pending_simulation(&self) -> bool {
        !self.war_status.is_empty() || !self.war_post.is_empty() || !self.knowledge_wars.is_empty()
    }

    fn enqueue_war_status(&mut self, country: usize, date: i32, param3: u8, param4: u8) -> bool {
        if !self.is_deferring_simulation() {
            return false;
        }
        if let Some(entry) = self.war_status.iter_mut().find(|e| e.country == country) {
            entry.date = date;
            entry.param3 |= param3;
            entry.param4 |= param4;
        } else {
            self.war_status.push(WarStatusEntry { country, date, param3, param4 });
        }
        true
    }

    fn enqueue_war_post(&mut self, country: usize, param2: u8) -> bool {
        if !self.is_deferring_simulation() {
            return false;
        }
        if let Some(entry) = self.war_post.iter_mut().find(|e| e.country == country) {
            entry.param2 |= param2;
        } else {
            self.war_post.push(WarPostEntry { country, param2 });
        }
        true
    }

    fn enqueue_knowledge(&mut self, war: usize) -> bool {
        if !self.is_deferring_simulation() {
            return false;
        }
        if !self.knowledge_wars.contains(&war) {
            self.knowledge_wars.push(war);
        }
        true
    }

    fn enqueue_minimap(&mut self, minimap: usize, flag: u32) -> bool {
        if !self.is_deferring_minimap() {
            return false;
        }
        if let Some(entry) = self.minimaps.iter_mut().find(|e| e.minimap == minimap) {
            entry.flag |= flag;
        } else {
            self.minimaps.push(MinimapEntry { minimap, flag });
        }
        true
    }

    fn take_simulation(&mut self) -> (Vec<WarStatusEntry>, Vec<WarPostEntry>, Vec<usize>) {
        (std::mem::take(&mut self.war_status), std::mem::take(&mut self.war_post), std::mem::take(&mut self.knowledge_wars))
    }

    fn take_minimaps(&mut self) -> Vec<MinimapEntry> {
        std::mem::take(&mut self.minimaps)
    }
}

thread_local! {
    static STATE: RefCell<BatchState> = RefCell::new(BatchState::default());
}

/// `0x53d710` reads `country+0x1b88` either when the enemy tag (`a3`) is empty
/// (`(a3 >> 56) == 0`) or when `join_reason == 1` (`param4`) and `action+0x56`
/// (`param6`) is non-zero.
#[inline]
fn dispatch_call_ally_needs_barrier(enemy_tag: usize, join_reason: usize, flag6: usize) -> bool {
    ((enemy_tag >> 56) as u8) == 0 || ((join_reason as i32) == 1 && (flag6 as u8) != 0)
}

fn points() -> Vec<Point> {
    vec![
        Point::replace(
            ADD_WAR_PARTICIPANTS,
            "48 89 5c 24 10 48 89 4c 24 08 55 56 57 41 54 41 55 41 56 41 57",
            "add war participants to a side",
            add_war_participants as AddWarParticipants,
            &ORIGINAL_ADD_WAR_PARTICIPANTS,
        ),
        Point::replace(
            CALL_ALLY_EXECUTE,
            "48 89 4c 24 08 55 53 56 57 41 54 41 55 41 56 41 57 48 8d ac",
            "execute call-to-arms action",
            call_ally_execute as CallAllyExecute,
            &ORIGINAL_CALL_ALLY_EXECUTE,
        ),
        Point::replace(
            UPDATE_WAR_STATUS,
            "48 89 5c 24 08 48 89 74 24 10 48 89 7c 24 20 44 88 44 24 18",
            "update country war status and modifiers",
            update_war_status as UpdateWarStatus,
            &ORIGINAL_UPDATE_WAR_STATUS,
        ),
        Point::replace(
            ON_WAR_CHANGED,
            "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57 48 83 ec 20",
            "update country combats and armies after war change",
            on_war_changed as OnWarChanged,
            &ORIGINAL_ON_WAR_CHANGED,
        ),
        Point::replace(
            REFRESH_WAR_KNOWLEDGE,
            "48 89 5c 24 08 48 89 74 24 10 57 48 83 ec 20 48 8b 41 50 33",
            "refresh country knowledge for war participants",
            refresh_war_knowledge as RefreshWarKnowledge,
            &ORIGINAL_REFRESH_WAR_KNOWLEDGE,
        ),
        Point::replace(
            CALL_AI_ALLY,
            "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57 41 56 41 57",
            "flush war batch before AI ally call",
            call_ai_ally as CallAiAlly,
            &ORIGINAL_CALL_AI_ALLY,
        ),
        Point::replace(
            COPY_CALL_ALLY_ACTION,
            "48 89 5c 24 08 57 48 83 ec 20 48 8b d9 b9 70 00 00 00 e8 bd",
            "flush war batch before queued call-to-arms copy",
            copy_call_ally_action as CopyCallAllyAction,
            &ORIGINAL_COPY_CALL_ALLY_ACTION,
        ),
        Point::replace(
            WOULD_AI_ACCEPT,
            "48 89 5c 24 08 48 89 74 24 18 57 48 83 ec 20 48 85 d2 48 8b",
            "flush war batch before AI acceptance check",
            would_ai_accept as WouldAiAccept,
            &ORIGINAL_WOULD_AI_ACCEPT,
        ),
        Point::replace(
            STABILITY_HIT_CHECK,
            "48 89 5c 24 20 4c 89 44 24 18 48 89 54 24 10 48 89 4c 24 08",
            "flush war batch before stability hit check",
            stability_hit_check as StabilityHitCheck,
            &ORIGINAL_STABILITY_HIT_CHECK,
        ),
        Point::replace(
            DISPATCH_CALL_ALLY,
            "48 89 5c 24 08 48 89 7c 24 10 55 48 8d 6c 24 c9 48 81 ec 90",
            "flush war batch before call-to-arms war-enemy scan",
            dispatch_call_ally as DispatchCallAlly,
            &ORIGINAL_DISPATCH_CALL_ALLY,
        ),
        Point::replace(
            ADD_TEMP_MODIFIER,
            "48 85 d2 0f 84 dd 01 00 00 48 89 5c 24 08 48 89 6c 24 18 44",
            "flush war batch before adding temporary country modifier",
            add_temp_modifier as AddTempModifier,
            &ORIGINAL_ADD_TEMP_MODIFIER,
        ),
        Point::replace(
            PERFORM_ACTION.rva(),
            PERFORM_ACTION_BYTES,
            "scoped war batch barrier around non-empty on_action execution",
            on_action_execute as OnActionExecute,
            &ORIGINAL_ON_ACTION_EXECUTE,
        ),
        Point::keep(0x943d24usize, "48 8b 02 48 8b ca ff 50 40", "on_action non-empty virtual check").uses(&[ON_ACTION_HAS_WORK_VTABLE_OFF]),
        Point::replace(
            SCRIPTED_DIPLO_ALLOWED,
            "48 89 5c 24 08 48 89 74 24 10 48 89 7c 24 18 4c 89 74 24 20",
            "scoped war batch barrier around scripted diplomatic action is_allowed triggers",
            scripted_diplo_allowed as ScriptedDiploAllowed,
            &ORIGINAL_SCRIPTED_DIPLO_ALLOWED,
        ),
        Point::replace(
            SCRIPTED_DIPLO_EFFECT,
            "48 89 5c 24 08 48 89 74 24 18 55 57 41 56 48 8d ac 24 40 ff",
            "scoped war batch barrier around scripted diplomatic action effects",
            scripted_diplo_effect as ScriptedDiploEffect,
            &ORIGINAL_SCRIPTED_DIPLO_EFFECT,
        ),
        Point::keep(0x4ebe1busize, "48 8b 1d 7e fd f3 01 44 38 73 18", "scripted diplomatic action table and ready flag")
            .uses(&[SCRIPTED_DIPLO_TABLE, SCRIPTED_DIPLO_TABLE_READY]),
        Point::keep(0x4ec566usize, "49 8b 1c c9 39 43 30", "scripted diplomatic action entry token").uses(&[SCRIPTED_DIPLO_ENTRY_TOKEN]),
        Point::keep(0x4ec576usize, "48 8b 1d b3 38 e5 01", "scripted diplomatic action fallback entry").uses(&[SCRIPTED_DIPLO_FALLBACK]),
        Point::keep(0x4ebe6ausize, "49 8b 40 40 49 2b 40 38", "scripted diplomatic action is_allowed trigger vector")
            .uses(&[SCRIPTED_DIPLO_TRIGGERS_END, SCRIPTED_DIPLO_TRIGGERS_BEGIN]),
        Point::keep(0x4ec586usize, "48 8b 83 a0 00 00 00 48 2b 83 98 00 00 00", "scripted diplomatic action effect vector")
            .uses(&[SCRIPTED_DIPLO_EFFECTS_END, SCRIPTED_DIPLO_EFFECTS_BEGIN]),
        Point::mid_hook(
            POST_ACCEPT_LOOP_CALL,
            "48 8b b5 18 01 00 00",
            "flush standalone call-to-arms accept batch before post-loop discovery checks",
            &POST_ACCEPT_LOOP_HOOK,
        ),
        Point::keep(POST_ACCEPT_LOOP_NEXT, "44 0f b6 b5 a8 0f 00 00 4c 8b 7c 24 78", "call-to-arms accept continues after enemy loop"),
        Point::mid_hook(DIPLO_MINIMAP_CALL, "e8 9b bb bc 00", "coalesce paused minimap redraws during war participant batch", &DIPLO_MINIMAP_HOOK),
        Point::keep(DIPLO_MINIMAP_NEXT, "4c 8d 5c 24 60 49 8b 5b 30 49 8b 6b 38 49 8b e3", "diplomatic action wrapper continues after minimap redraw"),
        Point::keep(MINIMAP_UPDATE, "48 8b c4 48 89 58 10 48 89 48 08 55 56 57 41 54 41 55 41 56", "minimap redraw entry").recorded(MINIMAP_UPDATE_FN.slot()),
        Point::mid_hook(APPEND_SEP_CALL, "48 8d 15 73 ad 6f 01", "append comma separator in place in call-to-arms decline enemy list", &APPEND_SEP_HOOK),
        Point::keep(APPEND_SEP_NEXT, "4c 8b 55 68 45 33 c9 45 33 c0 33 d2", "call-to-arms decline enemy list loads next country name"),
        Point::mid_hook(APPEND_NAME_CALL, "48 8d 95 68 01 00 00", "append enemy country name in place in call-to-arms decline enemy list", &APPEND_NAME_HOOK),
        Point::keep(APPEND_NAME_NEXT, "4c 8b 55 68 49 83 c2 08 4c 89 55 68", "call-to-arms decline enemy list advances iterator"),
    ]
}

struct FlushingGuard;

impl Drop for FlushingGuard {
    fn drop(&mut self) {
        let _ = STATE.try_with(|s| s.borrow_mut().flushing = false);
    }
}

fn flush_simulation_with(mut run_status: impl FnMut(WarStatusEntry), mut run_post: impl FnMut(WarPostEntry), mut run_knowledge: impl FnMut(usize)) {
    let pending = STATE
        .try_with(|s| {
            let mut st = s.borrow_mut();
            if st.flushing || !st.has_pending_simulation() {
                return None;
            }
            st.flushing = true;
            Some(st.take_simulation())
        })
        .ok()
        .flatten();

    let Some((war_status, war_post, knowledge_wars)) = pending else {
        return;
    };
    let _guard = FlushingGuard;

    for entry in war_status {
        run_status(entry);
    }
    for entry in war_post {
        run_post(entry);
    }
    for war in knowledge_wars {
        run_knowledge(war);
    }
}

unsafe fn flush_simulation() {
    flush_simulation_with(
        |e| ORIGINAL_UPDATE_WAR_STATUS.get()(e.country, e.date, e.param3, e.param4),
        |e| ORIGINAL_ON_WAR_CHANGED.get()(e.country, e.param2),
        |w| ORIGINAL_REFRESH_WAR_KNOWLEDGE.get()(w),
    );
}

fn flush_minimaps_with(mut run_minimap: impl FnMut(MinimapEntry)) {
    let minimaps = STATE
        .try_with(|s| {
            let mut st = s.borrow_mut();
            if st.flushing || st.minimaps.is_empty() {
                return None;
            }
            st.flushing = true;
            Some(st.take_minimaps())
        })
        .ok()
        .flatten();

    let Some(minimaps) = minimaps else {
        return;
    };
    let _guard = FlushingGuard;

    for entry in minimaps {
        run_minimap(entry);
    }
}

unsafe fn flush_minimaps() {
    flush_minimaps_with(|e| MINIMAP_UPDATE_FN.get()(e.minimap, e.flag));
}

struct BatchGuard {
    flush_when_nested: bool,
}

impl BatchGuard {
    fn enter(flush_when_nested: bool) -> Self {
        let _ = STATE.try_with(|s| s.borrow_mut().depth += 1);
        Self { flush_when_nested }
    }
}

impl Drop for BatchGuard {
    fn drop(&mut self) {
        let outermost = STATE.try_with(|s| s.borrow().depth <= 1).unwrap_or(false);
        if outermost || self.flush_when_nested {
            unsafe {
                flush_simulation();
            }
        }
        let now_zero = STATE
            .try_with(|s| {
                let mut st = s.borrow_mut();
                st.depth = st.depth.saturating_sub(1);
                st.depth == 0
            })
            .unwrap_or(false);
        if now_zero {
            unsafe {
                flush_minimaps();
            }
        }
    }
}

struct BarrierGuard {
    active: bool,
}

impl BarrierGuard {
    unsafe fn enter() -> Self {
        let active = STATE
            .try_with(|s| {
                let mut st = s.borrow_mut();
                if st.depth > 0 {
                    st.paused += 1;
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if active {
            flush_simulation();
        }
        Self { active }
    }
}

impl Drop for BarrierGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = STATE.try_with(|s| {
                let mut st = s.borrow_mut();
                st.paused = st.paused.saturating_sub(1);
            });
        }
    }
}

/// Looks up the `common/diplomatic_actions` entry for `action` (matching
/// `0x4ebdb0` and `0x4ec4d0`) and checks whether the pointer vector at
/// `[begin_off, end_off)` is non-empty.
unsafe fn scripted_diplo_has_items(action: DiplomaticAction, begin_off: usize, end_off: usize) -> bool {
    let m = eu4_harmony_core_native::hooked_memory();
    let table = (m.at(SCRIPTED_DIPLO_TABLE) as *const usize).read();
    if table == 0 || ((table + SCRIPTED_DIPLO_TABLE_READY) as *const u8).read() == 0 {
        return false;
    }
    let Some(token) = action.kind_token_raw() else {
        return false;
    };
    let token = token as i32;

    let begin = (table as *const usize).read();
    let end = ((table + 8) as *const usize).read();
    let count = end.wrapping_sub(begin) as isize >> 3;
    let mut entry = (m.at(SCRIPTED_DIPLO_FALLBACK) as *const usize).read();
    if count > 0 && begin != 0 {
        for i in 0..(count as usize) {
            let candidate = ((begin + i * 8) as *const usize).read();
            if candidate != 0 && ((candidate + SCRIPTED_DIPLO_ENTRY_TOKEN) as *const i32).read() == token {
                entry = candidate;
                break;
            }
        }
    }
    if entry == 0 {
        return false;
    }
    let items_begin = ((entry + begin_off) as *const usize).read();
    let items_end = ((entry + end_off) as *const usize).read();
    (items_end.wrapping_sub(items_begin) as isize >> 3) as i32 > 0
}

#[called_by_game]
unsafe extern "C" fn add_war_participants(ctx: usize, side_leader: u64, enemy_leader: u64, participants_vec: usize, arg5: u8, is_defender: u8) {
    eu4_harmony_core_base::guarded("war declare batch", || {
        let _guard = BatchGuard::enter(true);
        ORIGINAL_ADD_WAR_PARTICIPANTS.get()(ctx, side_leader, enemy_leader, participants_vec, arg5, is_defender);
    });
}

#[called_by_game]
unsafe extern "C" fn call_ally_execute(action: usize) {
    eu4_harmony_core_base::guarded("war declare batch call ally execute", || {
        // Only the accept branch (`action+0x34 == 2`) adds war participants
        // and calls `0x363f40` / `0x3648b0` / `0xd8f790`.
        let is_accept = DiplomaticAction::from_addr(action).is_some_and(|a| unsafe { a.state_raw() } == DiplomaticAction::ACCEPTED);
        let _guard = is_accept.then(|| BatchGuard::enter(false));
        ORIGINAL_CALL_ALLY_EXECUTE.get()(action);
    });
}

#[called_by_game]
unsafe extern "C" fn update_war_status(country: usize, date: i32, param3: u8, param4: u8) {
    eu4_harmony_core_base::guarded("war declare batch update war status", || {
        let deferred = STATE.try_with(|s| s.borrow_mut().enqueue_war_status(country, date, param3, param4)).unwrap_or(false);
        if !deferred {
            ORIGINAL_UPDATE_WAR_STATUS.get()(country, date, param3, param4);
        }
    });
}

#[called_by_game]
unsafe extern "C" fn on_war_changed(country: usize, param2: u8) {
    eu4_harmony_core_base::guarded("war declare batch on war changed", || {
        let deferred = STATE.try_with(|s| s.borrow_mut().enqueue_war_post(country, param2)).unwrap_or(false);
        if !deferred {
            ORIGINAL_ON_WAR_CHANGED.get()(country, param2);
        }
    });
}

#[called_by_game]
unsafe extern "C" fn refresh_war_knowledge(war: usize) {
    eu4_harmony_core_base::guarded("war declare batch refresh war knowledge", || {
        let deferred = STATE.try_with(|s| s.borrow_mut().enqueue_knowledge(war)).unwrap_or(false);
        if !deferred {
            ORIGINAL_REFRESH_WAR_KNOWLEDGE.get()(war);
        }
    });
}

#[called_by_game]
unsafe extern "C" fn call_ai_ally(a1: usize, a2: usize, a3: usize, a4: usize, a5: usize, a6: usize) {
    eu4_harmony_core_base::guarded("war declare batch call ai ally barrier", || {
        let _guard = BarrierGuard::enter();
        ORIGINAL_CALL_AI_ALLY.get()(a1, a2, a3, a4, a5, a6);
    });
}

#[called_by_game]
unsafe extern "C" fn copy_call_ally_action(action: usize) -> usize {
    eu4_harmony_core_base::guarded("war declare batch copy call ally barrier", || {
        let _guard = BarrierGuard::enter();
        ORIGINAL_COPY_CALL_ALLY_ACTION.get()(action)
    })
}

#[called_by_game]
unsafe extern "C" fn would_ai_accept(action: usize, reason: usize) -> u8 {
    eu4_harmony_core_base::guarded("war declare batch would ai accept barrier", || {
        let _guard = BarrierGuard::enter();
        ORIGINAL_WOULD_AI_ACCEPT.get()(action, reason)
    })
}

#[called_by_game]
unsafe extern "C" fn stability_hit_check(a1: usize, a2: usize, a3: usize, a4: usize, a5: usize) -> usize {
    eu4_harmony_core_base::guarded("war declare batch stability hit barrier", || {
        let _guard = BarrierGuard::enter();
        ORIGINAL_STABILITY_HIT_CHECK.get()(a1, a2, a3, a4, a5)
    })
}

#[called_by_game]
unsafe extern "C" fn dispatch_call_ally(a1: usize, a2: usize, a3: usize, param4: usize, a5: usize, param6: usize, a7: usize, a8: usize) {
    eu4_harmony_core_base::guarded("war declare batch dispatch call ally", || {
        let _guard = dispatch_call_ally_needs_barrier(a3, param4, param6).then(|| BarrierGuard::enter());
        ORIGINAL_DISPATCH_CALL_ALLY.get()(a1, a2, a3, param4, a5, param6, a7, a8);
    });
}

#[called_by_game]
unsafe extern "C" fn add_temp_modifier(country: usize, modifier: usize, duration: i32, a4: u8, a5: u8, desc: usize, a7: usize, update_envoys: u8) {
    eu4_harmony_core_base::guarded("war declare batch add temp modifier barrier", || {
        let _guard = (modifier != 0).then(|| BarrierGuard::enter());
        ORIGINAL_ADD_TEMP_MODIFIER.get()(country, modifier, duration, a4, a5, desc, a7, update_envoys);
    });
}

#[called_by_game]
unsafe extern "C" fn on_action_execute(a1: usize, on_action: usize, scope: usize) {
    eu4_harmony_core_base::guarded("war declare batch on_action barrier", || {
        let in_batch = STATE.try_with(|s| s.borrow().depth > 0).unwrap_or(false);
        let has_work = if in_batch && on_action != 0 {
            let vtable = (on_action as *const usize).read();
            if vtable != 0 {
                let check: OnActionHasWork = std::mem::transmute(((vtable + ON_ACTION_HAS_WORK_VTABLE_OFF) as *const usize).read());
                check(on_action) != 0
            } else {
                false
            }
        } else {
            false
        };
        let _guard = has_work.then(|| BarrierGuard::enter());
        ORIGINAL_ON_ACTION_EXECUTE.get()(a1, on_action, scope);
    });
}

#[called_by_game]
unsafe extern "C" fn scripted_diplo_allowed(action: usize, reason: usize) -> u8 {
    eu4_harmony_core_base::guarded("war declare batch scripted diplo allowed barrier", || {
        let in_batch = STATE.try_with(|s| s.borrow().depth > 0).unwrap_or(false);
        let needs_barrier = in_batch
            && DiplomaticAction::from_addr(action).is_some_and(|a| scripted_diplo_has_items(a, SCRIPTED_DIPLO_TRIGGERS_BEGIN, SCRIPTED_DIPLO_TRIGGERS_END));
        let _guard = needs_barrier.then(|| BarrierGuard::enter());
        ORIGINAL_SCRIPTED_DIPLO_ALLOWED.get()(action, reason)
    })
}

#[called_by_game]
unsafe extern "C" fn scripted_diplo_effect(action: usize) {
    eu4_harmony_core_base::guarded("war declare batch scripted diplo effect barrier", || {
        let in_batch = STATE.try_with(|s| s.borrow().depth > 0).unwrap_or(false);
        let needs_barrier = in_batch
            && DiplomaticAction::from_addr(action).is_some_and(|a| scripted_diplo_has_items(a, SCRIPTED_DIPLO_EFFECTS_BEGIN, SCRIPTED_DIPLO_EFFECTS_END));
        let _guard = needs_barrier.then(|| BarrierGuard::enter());
        ORIGINAL_SCRIPTED_DIPLO_EFFECT.get()(action);
    });
}

unsafe fn flush_standalone_accept() {
    let standalone = STATE.try_with(|s| s.borrow().depth == 1).unwrap_or(false);
    if standalone {
        flush_simulation();
    }
}

unsafe fn maybe_redraw_minimap(minimap: usize, flag: u32) {
    let deferred = STATE.try_with(|s| s.borrow_mut().enqueue_minimap(minimap, flag)).unwrap_or(false);
    if !deferred {
        MINIMAP_UPDATE_FN.get()(minimap, flag);
    }
}

mid_hook! {
    /// Replaces `mov rsi, [rbp + 0x118]` at `0x5404a0` (first instruction after
    /// `0x53e100`'s accept enemy loop, before post-loop discovery checks).
    POST_ACCEPT_LOOP_HOOK(ctx) -> Next = POST_ACCEPT_LOOP_NEXT => {
        ctx.rsi = unsafe { *(ctx.frame_addr(0x118) as *const usize) };
        unsafe { flush_standalone_accept() };
        Exit::Next
    }
}

mid_hook! {
    /// Replaces `call 0x10b6c50` at `0x4eb0b0` inside `0x4ea820`.
    DIPLO_MINIMAP_HOOK(ctx) -> Next = DIPLO_MINIMAP_NEXT => {
        unsafe { maybe_redraw_minimap(ctx.rcx, ctx.edx()) };
        Exit::Next
    }
}

mid_hook! {
    /// Replaces `str = str + std::string(", ")` (`0x540f3a..0x540f8c`) inside `0x53e100`.
    APPEND_SEP_HOOK(ctx) -> Next = APPEND_SEP_NEXT => {
        unsafe { game_string::append(ctx.frame_addr(0x168), b", ") };
        Exit::Next
    }
}

mid_hook! {
    /// Replaces `str = str + *name` (`0x540fa3..0x540fd1`) inside `0x53e100`.
    APPEND_NAME_HOOK(ctx) -> Next = APPEND_NAME_NEXT => {
        if let Some(bytes) = unsafe { game_string::raw_bytes(ctx.rax) } {
            unsafe { game_string::append(ctx.frame_addr(0x168), bytes) };
        }
        Exit::Next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reset_state() {
        STATE.with(|s| *s.borrow_mut() = BatchState::default());
    }

    #[test]
    fn outside_batch_nothing_is_deferred() {
        let mut st = BatchState::default();
        assert!(!st.enqueue_war_status(0x100, 14450101, 1, 1));
        assert!(!st.enqueue_war_post(0x100, 1));
        assert!(!st.enqueue_knowledge(0x200));
        assert!(!st.enqueue_minimap(0x300, 0));
        assert!(!st.has_pending_simulation());
        assert!(st.minimaps.is_empty());
    }

    #[test]
    fn deduplicates_preserving_first_seen_order_and_merging_flags() {
        let mut st = BatchState { depth: 1, ..BatchState::default() };

        assert!(st.enqueue_war_status(0x10, 100, 0, 1));
        assert!(st.enqueue_war_status(0x20, 100, 1, 0));
        assert!(st.enqueue_war_status(0x10, 105, 1, 0));

        assert!(st.enqueue_war_post(0x20, 0));
        assert!(st.enqueue_war_post(0x10, 1));
        assert!(st.enqueue_war_post(0x20, 1));

        assert!(st.enqueue_knowledge(0x900));
        assert!(st.enqueue_knowledge(0x901));
        assert!(st.enqueue_knowledge(0x900));

        assert!(st.enqueue_minimap(0x500, 0));
        assert!(st.enqueue_minimap(0x500, 1));
        assert!(st.enqueue_minimap(0x500, 0));

        let (status, post, wars) = st.take_simulation();
        assert_eq!(
            status,
            [WarStatusEntry { country: 0x10, date: 105, param3: 1, param4: 1 }, WarStatusEntry { country: 0x20, date: 100, param3: 1, param4: 0 },]
        );
        assert_eq!(post, [WarPostEntry { country: 0x20, param2: 1 }, WarPostEntry { country: 0x10, param2: 1 }]);
        assert_eq!(wars, [0x900, 0x901]);
        assert!(!st.has_pending_simulation());

        let minimaps = st.take_minimaps();
        assert_eq!(minimaps, [MinimapEntry { minimap: 0x500, flag: 1 }]);
        assert!(st.minimaps.is_empty());
    }

    #[test]
    fn paused_and_flushing_bypass_simulation_deferral() {
        let mut st = BatchState { depth: 1, paused: 1, ..BatchState::default() };
        assert!(!st.enqueue_war_status(0x10, 100, 1, 1));
        assert!(!st.enqueue_war_post(0x10, 1));
        assert!(!st.enqueue_knowledge(0x900));
        // Paused barriers still coalesce minimap redraws until outermost exit.
        assert!(st.enqueue_minimap(0x500, 0));

        st.paused = 0;
        st.flushing = true;
        assert!(!st.enqueue_war_status(0x10, 100, 1, 1));
        assert!(!st.enqueue_war_post(0x10, 1));
        assert!(!st.enqueue_knowledge(0x900));
        assert!(!st.enqueue_minimap(0x500, 0));
    }

    #[test]
    fn dispatch_call_ally_barrier_predicate_covers_empty_enemy_and_reason_one() {
        let hab_tag = 0x0100_0001_0000_0000usize;
        let empty_tag = 0x0000_0000_002d_2d2dusize;

        assert!(dispatch_call_ally_needs_barrier(empty_tag, 4, 0));
        assert!(dispatch_call_ally_needs_barrier(hab_tag, 1, 1));
        assert!(!dispatch_call_ally_needs_barrier(hab_tag, 1, 0));
        assert!(!dispatch_call_ally_needs_barrier(hab_tag, 4, 0));
        assert!(!dispatch_call_ally_needs_barrier(hab_tag, 4, 1));
        assert!(!dispatch_call_ally_needs_barrier(hab_tag, 9, 1));
    }

    #[test]
    fn flush_runs_in_causal_order_and_recovers_from_panic() {
        reset_state();
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.depth = 1;
            assert!(st.enqueue_knowledge(0x900));
            assert!(st.enqueue_war_post(0x20, 1));
            assert!(st.enqueue_war_status(0x10, 100, 1, 1));
        });

        let order = RefCell::new(Vec::new());
        flush_simulation_with(
            |e| {
                // While flushing, nested calls must bypass deferral.
                assert!(STATE.with(|s| !s.borrow().is_deferring_simulation()));
                order.borrow_mut().push(("status", e.country));
            },
            |e| order.borrow_mut().push(("post", e.country)),
            |w| order.borrow_mut().push(("knowledge", w)),
        );
        assert_eq!(*order.borrow(), [("status", 0x10), ("post", 0x20), ("knowledge", 0x900)]);
        assert!(STATE.with(|s| !s.borrow().flushing && !s.borrow().has_pending_simulation()));

        // A panic inside a flush callback must still clear `flushing`.
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            assert!(st.enqueue_war_status(0x30, 100, 1, 1));
        });
        let panicked = std::panic::catch_unwind(|| {
            flush_simulation_with(|_| panic!("boom"), |_| {}, |_| {});
        });
        assert!(panicked.is_err());
        assert!(STATE.with(|s| !s.borrow().flushing && s.borrow().is_deferring_simulation()));
        reset_state();
    }

    #[test]
    fn nested_batch_and_barrier_guards_track_depth_and_pause() {
        reset_state();

        // Barrier outside any batch is a no-op.
        {
            let b = unsafe { BarrierGuard::enter() };
            assert!(!b.active);
            assert!(STATE.with(|s| s.borrow().paused == 0));
        }

        // Outer `enter(true)` + inner `enter(false)`: inner drop must keep
        // pending simulation queued until outer exit.
        let outer = BatchGuard::enter(true);
        assert!(STATE.with(|s| s.borrow().depth == 1));
        {
            let inner = BatchGuard::enter(false);
            assert!(STATE.with(|s| s.borrow().depth == 2));
            STATE.with(|s| assert!(s.borrow_mut().enqueue_war_status(0x10, 100, 1, 1)));
            drop(inner);
            assert!(STATE.with(|s| s.borrow().depth == 1 && s.borrow().has_pending_simulation()));
        }
        // Clear pending before dropping `outer` (no game functions installed in unit tests).
        STATE.with(|s| s.borrow_mut().take_simulation());

        // Nested barriers increment and decrement `paused` symmetrically.
        {
            let b1 = unsafe { BarrierGuard::enter() };
            assert!(b1.active);
            assert!(STATE.with(|s| s.borrow().paused == 1 && !s.borrow().is_deferring_simulation()));
            {
                let b2 = unsafe { BarrierGuard::enter() };
                assert!(b2.active);
                assert!(STATE.with(|s| s.borrow().paused == 2));
            }
            assert!(STATE.with(|s| s.borrow().paused == 1));
        }
        assert!(STATE.with(|s| s.borrow().paused == 0 && s.borrow().is_deferring_simulation()));

        drop(outer);
        assert!(STATE.with(|s| s.borrow().depth == 0));
    }
}
