//! When extensions run, and what they hear about.
//!
//! * The map manager's frame (also while paused) is the safe point in a game
//!   (`crate::safe_point`): the core dispatches every queued signal and
//!   `on_frame` there, and remote control runs.
//! * Visibility is "current" only after a complete fog-of-war refresh with no
//!   daily update or external change since; `on_day` waits for that.
//! * Route changes and defeats of own armies are observed in the game's own
//!   functions and queued: a move or stop of the game's that left an own
//!   army's route as it was is not one. Changes made by the core itself are
//!   ignored.
//!
//! Hook callbacks only touch `BOUNDARY` and their own `Call` stack state; they
//! never take the runtime state, since some fire inside game functions that
//! capabilities call.
use super::{army, context_any, fail, orders, world_context, world_context_any, GResult, InWorld, NativeWorld, Status, Tag, World};
use eu4_harmony_core_base::Result;
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::layout::NativeObject;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::{Battle as NativeBattle, BattleSide, Unit};
use eu4_harmony_core_native::points::Point;
use eu4_harmony_remote::signals::Kind;
use std::collections::BTreeSet;
use std::sync::Mutex;

use eu4_harmony_core_native::objects::campaign::functions::MAP_MANAGER_FRAME as MANAGER_FRAME;
use eu4_harmony_core_native::objects::campaign::UNIT_TAKEN_OUT;
const FOW_REFRESH: usize = 0x8275e0;
const VISIBILITY: usize = 0xa0b150;
const DEFEAT_A: usize = 0x22bea0;
const DEFEAT_B: usize = 0x22b5a0;
/// `(combat, winner index)`: a combat's results, which both settlements
/// make once; its third caller takes one unit out of a combat, and its call
/// returns to [`UNIT_TAKEN_OUT`].
const RESULTS: usize = 0x239ff0;
/// The combat's logged ID, kind method (1 land, 2 naval, 3 siege) and side losses.
const COMBAT_NUMBER: usize = 0x14;
const COMBAT_KIND: usize = 0x60;
const SIDE_LOSSES: usize = 0x1c;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Ordered(u64),
    Defeated(u64),
    /// A building was finished: the province, the building's index, the
    /// province's owner.
    BuildingFinished {
        province: u32,
        building: u32,
        country: Tag,
    },
    /// A battle was decided.
    Battle(Battle),
}

/// A land or naval battle, as it was decided: read at the entry of its
/// results, its losses taken and none of its units removed yet
/// (docs/game/military/battles.md).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Battle {
    pub province: u32,
    pub naval: bool,
    /// The countries on each side, the leading one first.
    pub attackers: Vec<Tag>,
    pub defenders: Vec<Tag>,
    pub attacker_won: bool,
    /// What each side lost: men in a land battle, ships in a naval one (the
    /// game keeps them in thousandths).
    pub attacker_losses: i32,
    pub defender_losses: i32,
    /// The player sees the province, or is on either side: the player's
    /// view hears it.
    pub seen: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Proof {
    world: NativeWorld,
    date: i32,
    player: Tag,
    revision: u64,
    thread: u32,
    fog: u8,
}

#[derive(Default)]
struct Boundary {
    revision: u64,
    depth: u32,
    refresh_thread: u32,
    before: Option<(World, u8, u64)>,
    proof: Option<Proof>,
    changes: Vec<Change>,
}

impl Boundary {
    fn invalidate(&mut self) {
        self.revision += 1;
        self.proof = None;
    }
    /// Another campaign comes: nothing proven or collected holds for it.
    fn replaced(&mut self) {
        self.invalidate();
        self.changes.clear();
    }
}

static BOUNDARY: Mutex<Option<Boundary>> = Mutex::new(None);

fn boundary<T>(f: impl FnOnce(&mut Boundary) -> T) -> T {
    let mut guard = BOUNDARY.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(Boundary::default))
}

/// A save begins to be read. Told by the sessions (`eu4_harmony_core_session::sessions`), as
/// are [`world_reset`] and [`session_forgotten`].
pub fn load_begin() {
    boundary(Boundary::replaced);
}

/// The world was put back as a new start has it, with its history (an
/// in-process return, the single player setup left).
pub fn world_reset() {
    boundary(Boundary::replaced);
}

/// A game frame shows another session than the last frame did: the changes
/// collected since are the last one's.
pub fn session_forgotten() {
    boundary(|b| b.changes.clear());
}

fn fog_mode(m: &Memory, ctx: &World) -> Result<u8> {
    Ok(u8::from(ctx.world.fog(m)?))
}

fn fow_before(call: &mut Call) {
    let m = &call.memory();
    boundary(|b| {
        b.depth += 1;
        if b.depth != 1 {
            if b.refresh_thread != eu4_harmony_core_base::thread_id() {
                b.invalidate();
            }
            return;
        }
        b.invalidate();
        b.refresh_thread = eu4_harmony_core_base::thread_id();
        b.before = world_context_any(m).ok().and_then(|c| fog_mode(m, &c).ok().map(|fog| (c, fog, b.revision)));
    });
}

fn fow_after(call: &mut Call) {
    let m = &call.memory();
    let fault = call.faulted();
    boundary(|b| {
        b.depth = b.depth.saturating_sub(1);
        if b.depth != 0 {
            return;
        }
        let before = b.before.take();
        let thread = std::mem::take(&mut b.refresh_thread);
        if fault {
            b.invalidate();
            return;
        }
        let Some((before, fog, revision)) = before else { return };
        let Ok(after) = world_context_any(m) else { return };
        if before == after && revision == b.revision && fog_mode(m, &after).ok() == Some(fog) {
            b.proof = Some(Proof { world: after.world, date: after.date, player: after.player.seen_as(), revision: b.revision, thread, fog });
        }
    });
}

fn visibility_before(_: &mut Call) {
    boundary(|b| {
        if b.depth == 0 || b.refresh_thread != eu4_harmony_core_base::thread_id() {
            b.invalidate();
        }
    })
}

/// Called at the start of a daily update (`session::day`, wired by `app`) to
/// invalidate fog-of-war visibility proofs before world state mutates.
pub fn day_begins() {
    boundary(Boundary::invalidate);
}

fn record(change: Change) {
    boundary(|b| {
        b.invalidate();
        if b.changes.len() < 10_000 {
            b.changes.push(change);
        } else {
            log_once!("signals: per-frame change buffer reached 10000 entries; dropping excess signals");
        }
    });
}

/// Raises a change the game's own functions did not report, such as the
/// player's order a remote client gave; extensions hear it at the next safe
/// frame, as if a hook had seen it.
pub fn raise(change: Change) {
    record(change);
}

/// Own land army `unit`, if it is one.
fn own_army_id(m: &Memory, unit: Unit) -> Option<u64> {
    let ctx = context_any(m).ok()?;
    if !army::is_own_army(m, ctx.player, unit).ok()? {
        return None;
    }
    unit.id(m).ok()
}

/// The own army a move or stop of the game's is for, and its route before
/// the call, when it could be read.
type Watched = (u64, Option<orders::Path>);

/// The game moves or stops an army: an own army's route is kept in this
/// observer's per-call stack state, to see afterwards whether the call
/// changed it. Non-player moves leave the state slot 0 with zero allocation.
fn route_before(call: &mut Call) {
    let m = &call.memory();
    if orders::own_mutation_thread() == eu4_harmony_core_base::thread_id() || eu4_harmony_core_session::sessions::loading() {
        return;
    }
    let Some(unit) = Unit::from_addr(call.arg(0)) else { return };
    let Some(id) = own_army_id(m, unit) else { return };
    let watched: Watched = (id, orders::read_path(m, unit.path()).ok());
    call.set_state(Box::into_raw(Box::new(watched)) as usize);
}

/// An order is heard when the call left the army on another route, not when
/// the game takes it: the player's order is carried out here, a frame after
/// the game took it, and one the game takes but cannot carry out (a move onto
/// the sea with no fleet there) changes nothing (docs/game/military/army-orders.md).
fn route_after(call: &mut Call) {
    let ptr = call.state() as *mut Watched;
    if ptr.is_null() {
        return;
    }
    call.set_state(0);
    let (id, before) = *unsafe { Box::from_raw(ptr) };
    let after = call.result().and_then(|_| Unit::from_addr(call.arg(0))).and_then(|u| orders::read_path(&call.memory(), u.path()).ok());
    if route_changed(before.as_ref(), after.as_ref()) {
        record(Change::Ordered(id));
    }
}

/// Which kinds of signal someone listens to: those an extension has a
/// handler for, and those a remote client has read in this process (every
/// kind once one read them all). A kind nobody listens to is not worked out
/// (docs/adding-a-capability.md, "Signals").
#[derive(Default)]
struct Listening {
    extensions: BTreeSet<Kind>,
    remote: BTreeSet<Kind>,
    remote_all: bool,
}

static LISTENING: Mutex<Option<Listening>> = Mutex::new(None);

fn listening<T>(f: impl FnOnce(&mut Listening) -> T) -> T {
    let mut guard = LISTENING.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(Listening::default))
}

/// Whether anyone listens to signals of `kind`.
pub fn listened(kind: Kind) -> bool {
    listening(|l| l.remote_all || l.remote.contains(&kind) || l.extensions.contains(&kind))
}

/// The kinds the extensions have handlers for now.
pub fn extensions_listen(kinds: BTreeSet<Kind>) {
    listening(|l| l.extensions = kinds);
}

/// A remote client read signals of the kinds named `kinds`, or of every
/// kind. A name no kind has, which the read refuses, is none.
pub fn read_remotely(kinds: Option<&[String]>) {
    listening(|l| match kinds {
        Some(kinds) => l.remote.extend(kinds.iter().filter_map(|k| Kind::named(k))),
        None => l.remote_all = true,
    });
}

/// Whether a move or stop changed the army's route: its provinces or its
/// nodes, which the game makes anew each time it sets a route, the same
/// provinces too. A route that could not be read counts as changed.
fn route_changed(before: Option<&orders::Path>, after: Option<&orders::Path>) -> bool {
    !matches!((before, after), (Some(b), Some(a)) if b == a)
}

/// Battle resolution: args are (battle, winner side, loser side, side index).
fn defeat_before(call: &mut Call) {
    let m = &call.memory();
    if eu4_harmony_core_session::sessions::loading() {
        return;
    }
    let a = [call.arg(0), call.arg(1), call.arg(2), call.arg(3)];
    let result = (|| -> Result<Vec<u64>> {
        // With no country to act as, no army is the player's.
        let Some(player) = world_context_any(m).map_err(|e| e.message)?.player.acting() else { return Ok(Vec::new()) };
        let (Some(battle), Some(winner), Some(loser)) = (NativeBattle::from_addr(a[0]), BattleSide::from_addr(a[1]), BattleSide::from_addr(a[2])) else {
            return Ok(Vec::new());
        };
        let index = a[3] & 255;
        if index > 1 || battle.settled(m)? || battle.sides().get(m, index)? != Some(winner) || battle.sides().get(m, 1 - index)? != Some(loser) {
            return Ok(Vec::new());
        }
        let count = loser.count(m)?;
        if !(0..=1024).contains(&count) {
            return Err("defeated side roster bound".into());
        }
        let mut ids = Vec::new();
        for army in loser.units().read(m, count as usize)? {
            if !army::is_army(m, army).map_err(|e| e.message)? {
                return Ok(Vec::new());
            }
            if army.owner(m)? == player {
                ids.push(army.id(m)?);
            }
        }
        Ok(ids)
    })();
    match result {
        Ok(ids) => ids.into_iter().for_each(|id| record(Change::Defeated(id))),
        Err(e) => log!("signals: {e}"),
    }
}

/// A combat's results: a land or naval battle decided, heard once, only
/// while someone listens to battles.
fn results_before(call: &mut Call) {
    let m = &call.memory();
    if eu4_harmony_core_session::sessions::loading() || !listened(Kind::Battle) {
        return;
    }
    let (a, back) = ([call.arg(0), call.arg(1)], call.caller());
    if back == m.at(UNIT_TAKEN_OUT) {
        return;
    }
    let Some(combat) = NativeBattle::from_addr(a[0]) else {
        return;
    };
    match super::signal_costs::BATTLES.time(|| battle(m, combat, a[1] & 255 == 0)) {
        Ok(Some(battle)) => record(Change::Battle(battle)),
        Ok(None) => {}
        Err(e) => log!("signals: battle: {e}"),
    }
}

/// The battle `battle`, its attacker the winner when `attacker_won`; None
/// for a siege or a combat already settled.
fn battle(m: &Memory, battle: NativeBattle, attacker_won: bool) -> Result<Option<Battle>> {
    let kind = m.call(battle.vslot(m, COMBAT_KIND)?, &[battle.addr()])? as u32;
    if !(1..=2).contains(&kind) || battle.settled(m)? {
        return Ok(None);
    }
    let player = world_context_any(m).map_err(|e| e.message)?.player.acting();
    let province = battle.province(m)?;
    let countries = |side: BattleSide| -> Result<Vec<Tag>> { side.countries().read(m, 64)?.into_iter().map(|entry| entry.tag(m)).collect() };
    let [attacker, defender] = battle.sides().read_array(m)?;
    let (Some(attacker), Some(defender)) = (attacker, defender) else {
        return Err("null battle side".into());
    };
    let (attackers, defenders) = (countries(attacker)?, countries(defender)?);
    let party = attackers.iter().chain(&defenders).any(|t| Some(*t) == player);
    let seen = party
        || match province {
            Some(p) => !super::geography::hidden(m, p.addr()).map_err(|e| e.message)?,
            None => false,
        };
    Ok(Some(Battle {
        province: match province {
            Some(p) => p.id(m)? as u32,
            None => 0,
        },
        naval: kind == 2,
        attackers,
        defenders,
        attacker_won,
        attacker_losses: m.i32(attacker.addr() + SIDE_LOSSES)? / 1000,
        defender_losses: m.i32(defender.addr() + SIDE_LOSSES)? / 1000,
        seen,
    }))
}

/// Whether a returning `MANAGER_FRAME(idler, is_normal)` call is a safe point.
/// Nested frames rendered inside a daily update (`0x769ea0` -> `0x14c25a0(app, 0)`
/// -> `0x8137c0(idler, 0)`) pass `is_normal = false` while `CWorld::DailyUpdate`
/// is still on the stack, and must not run extensions, remote control or loads
/// (docs/game/day/safe-points.md).
fn should_run_game_frame(faulted: bool, normal: bool, in_day: bool) -> bool {
    !faulted && normal && !in_day
}

fn manager_after(call: &mut Call) {
    if should_run_game_frame(call.faulted(), call.arg_as::<bool>(1), eu4_harmony_core_session::day::in_day()) {
        if let Some(h) = crate::hooks() {
            (h.on_safe_frame)();
        }
    }
}

/// The frame, fog, and command functions that drive signals.
pub fn points() -> Vec<Point> {
    vec![
        Point::observe(FOW_REFRESH, "48 89 5c 24 08 55 56 57 41 54 41 55 41 56 41 57", "fog of war refresh", 0, Some(fow_before), Some(fow_after)),
        Point::observe(VISIBILITY, "48 89 5c 24 10 57 48 83 ec 20 4c 8b 41 28 0f b6", "visibility update", 2, Some(visibility_before), None),
        Point::observe(orders::MOVE, "48 89 5c 24 20 44 88 44 24 18 48 89 54 24 10 55", "army move", 4, Some(route_before), Some(route_after)),
        Point::observe(orders::STOP, "48 89 5c 24 10 55 56 57 41 54 41 55 41 56 41 57", "army stop", 3, Some(route_before), Some(route_after)),
        Point::observe(DEFEAT_A, "48 89 5c 24 10 48 89 6c 24 18 48 89 74 24 20 57", "battle defeat", 4, Some(defeat_before), None),
        Point::observe(DEFEAT_B, "44 88 4c 24 20 48 89 54 24 10 48 89 4c 24 08 55", "battle defeat", 4, Some(defeat_before), None),
        Point::observe(
            RESULTS,
            "48 89 5c 24 10 55 56 57 41 54 41 55 41 56 41 57 48 8b ec 48 81 ec 80 00 00 00",
            "combat results",
            2,
            Some(results_before),
            None,
        ),
        Point::keep(UNIT_TAKEN_OUT - 5, "e8 ec ec ff ff 48 c7 87 c0 00 00", "a unit taken out of a combat"),
        Point::keep(0x23a043usize, "44 8b 4f 14", "combat number").uses(&[COMBAT_NUMBER]),
        Point::keep(0x22b82ausize, "41 01 5f 1c", "battle side losses").uses(&[SIDE_LOSSES]),
        Point::observe(MANAGER_FRAME, "48 8b c4 88 50 10 55 53 56 57 41 54 41 55 41 56", "map manager frame", 2, None, Some(manager_after)),
        // Nested frame inside a daily update: `0x769ea0` passes `is_normal = 0`
        // to `APP_FRAME` (`0x14c25a0`), which forwards it to `MANAGER_FRAME`,
        // where the game itself skips session updates and leaving the session.
        Point::keep(0x769fadusize, "33 d2 48 8b cf e8 e9 85 d5 00", "nested frame inside a day calls application frame with is_normal=0"),
        Point::keep(0x14c2811usize, "41 0f b6 d6 ff 50 20", "application frame forwards is_normal to idler frame"),
        Point::keep(0x815ca9usize, "45 84 e4 74 6b", "map manager skips return to main menu when is_normal is 0"),
    ]
}

/// The campaign at the start of a safe frame, and its fog of war's mode.
/// Fails when the frame is not one: while a save loads, off the main thread,
/// or when the campaign cannot be read.
pub fn frame_campaign(m: &Memory) -> GResult<(World, u8)> {
    if eu4_harmony_core_session::sessions::loading() {
        return fail(Status::NotReady, "a save is being loaded");
    }
    if eu4_harmony_core_base::thread_id() != eu4_harmony_core_base::main_thread() {
        return fail(Status::WrongContext, "off the game's main thread");
    }
    let world = world_context(m)?;
    let fog = fog_mode(m, &world)?;
    Ok((world, fog))
}

/// What a safe frame of `world` collects: whether visibility reflects it,
/// and the changes since the last frame.
pub fn take_frame(world: &World, fog: u8) -> (bool, Vec<Change>) {
    boundary(|b| (proof_valid(b, world, fog), std::mem::take(&mut b.changes)))
}

/// A proof holds for the campaign it was made of, at its date, until
/// anything since could have changed what the fog of war shows: a daily
/// update, another campaign, or an overlapping refresh on another thread.
/// Under ADR simulation-runs-off-the-main-thread, a daily update's fog-of-war
/// refresh runs on the simulation thread while holding `WorldGate`, so a proof
/// completed on either the calling main thread or the simulation thread is
/// valid at the subsequent day-boundary safe frame.
fn proof_valid(b: &Boundary, ctx: &World, fog: u8) -> bool {
    proof_matches(b, ctx, fog, eu4_harmony_core_base::thread_id(), eu4_harmony_core_base::sim_thread())
}

fn proof_matches(b: &Boundary, ctx: &World, fog: u8, tid: u32, sim: u32) -> bool {
    b.proof.is_some_and(|p| {
        b.depth == 0
            && p.revision == b.revision
            && (p.thread == tid || (sim != 0 && p.thread == sim))
            && p.world == ctx.world
            && p.date == ctx.date
            && p.player == ctx.player.seen_as()
            && p.fog == fog
    })
}

/// Whether visibility reflects the current state, for capability calls.
pub fn visibility_current(m: &Memory, ctx: &impl InWorld) -> bool {
    let Ok(world) = world_context_any(m).ok().filter(|w| w.world == ctx.world()).ok_or(()) else { return false };
    let Ok(fog) = fog_mode(m, &world) else { return false };
    boundary(|b| proof_valid(b, &world, fog))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(ids: &[u32], nodes: &[usize]) -> orders::Path {
        orders::Path { ids: ids.into(), nodes: nodes.into() }
    }

    #[test]
    fn an_order_is_heard_only_when_the_route_changed() {
        let route = path(&[2754, 219], &[20, 30]);
        // The game called the function and left the route as it was.
        assert!(!route_changed(Some(&route), Some(&route.clone())));
        // The same provinces through new nodes: the route was set again.
        assert!(route_changed(Some(&route), Some(&path(&[2754, 219], &[40, 50]))));
        assert!(route_changed(Some(&route), Some(&path(&[2754], &[20]))));
        assert!(route_changed(Some(&path(&[], &[])), Some(&route)));
        // A route that could not be read counts as changed.
        assert!(route_changed(None, Some(&route)));
        assert!(route_changed(Some(&route), None));
    }

    #[test]
    fn only_a_normal_frame_outside_a_daily_update_is_a_safe_point() {
        assert!(should_run_game_frame(false, true, false));
        // Nested frame inside a day (`is_normal = 0`): never a safe point.
        assert!(!should_run_game_frame(false, false, false));
        assert!(!should_run_game_frame(false, false, true));
        // Defense in depth: even with `is_normal = true`, never while a day runs.
        assert!(!should_run_game_frame(false, true, true));
        // Faulted frame: never a safe point.
        assert!(!should_run_game_frame(true, true, false));
    }

    #[test]
    fn proof_accepts_main_and_sim_thread_only() {
        let player = eu4_harmony_core_world::player::Player::Plays(Tag(0x1122_3344));
        let world = World {
            world: super::super::NativeWorld::from_addr(0x1000).unwrap(),
            date: 50_000,
            countries: super::super::CountryTable::from_addr(0x2000).unwrap(),
            player,
        };
        let make_boundary = |thread: u32| Boundary {
            revision: 7,
            depth: 0,
            refresh_thread: 0,
            before: None,
            proof: Some(Proof { world: world.world, date: 50_000, player: Tag(0x1122_3344), revision: 7, thread, fog: 1 }),
            changes: Vec::new(),
        };

        // Main thread proof matches main thread regardless of sim thread.
        assert!(proof_matches(&make_boundary(100), &world, 1, 100, 0));
        assert!(proof_matches(&make_boundary(100), &world, 1, 100, 200));
        // Simulation thread proof matches when sim thread is registered.
        assert!(proof_matches(&make_boundary(200), &world, 1, 100, 200));
        // Unrelated worker thread is rejected.
        assert!(!proof_matches(&make_boundary(300), &world, 1, 100, 200));
        // When sim thread is unregistered (`0`), a proof with thread `0` is not accepted.
        assert!(!proof_matches(&make_boundary(0), &world, 1, 100, 0));
    }
}
