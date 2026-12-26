//! Route queries, moving and stopping own land armies with the game's move
//! command (ADR commands-run-at-once), and the record of which extension set
//! which route.
use super::commands::{write, Block};
use super::{army, commands::Commands, fail, geography, paused, Caller, Ctx, GResult, Session, Status, MAX_UNITS};
use eu4_harmony_core_native::containers;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::{
    campaign::{globals, Tag},
    list, Province, ProvinceGeometry, PtrVec, RouteOptions, Unit, ValList,
};
use eu4_harmony_core_native::points::{GameFunction, Point};
use eu4_harmony_remote::checks::armies as checks;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};

/// Who set the route an army is following, as the caller sees it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RouteSource {
    /// The army has no route.
    #[default]
    None,
    /// The player (remote control included) or the game itself.
    External,
    /// The calling extension, and nobody changed it since.
    Own,
    /// An extension other than the caller.
    OtherExtension,
}

pub use eu4_harmony_core_native::objects::campaign::functions::ROUTE_QUERY;
pub(super) const FIRST_LEG: GameFunction<3> = GameFunction::at(0xd51320);
pub(super) const NEXT_LEG: GameFunction<4> = GameFunction::at(0xd4f4a0);
pub const MOVE: usize = 0xd50340;
pub const STOP: usize = 0xd4fcb0;

pub fn march_days(m: &Memory, ctx: &Ctx, geography: &mut geography::Geography, unit: Unit, route: &[u32]) -> GResult<u32> {
    let mut origin = unit.location(m)?.ok_or_else(|| "army has no location".to_string())?;
    let mut total = 0u64;
    for (index, &id) in route.iter().enumerate() {
        let destination = Province::from_addr(geography.province_address(m, ctx, id)?).ok_or_else(|| "null province".to_string())?;
        if destination.geometry(m)?.ok_or_else(|| "province has no geometry".to_string())?.terrain(m)? & ProvinceGeometry::LAND == 0 {
            return fail(Status::Unavailable, "travel time requires an overland route");
        }
        let mut duration = 0i32;
        let output = std::ptr::from_mut(&mut duration) as usize;
        if index == 0 {
            FIRST_LEG.call(m, [unit.addr(), output, destination.addr()])?;
        } else {
            NEXT_LEG.call(m, [unit.addr(), output, destination.addr(), origin.addr()])?;
        }
        if index == 0 && duration == 0 {
            NEXT_LEG.call(m, [unit.addr(), output, destination.addr(), origin.addr()])?;
            if duration > 0 {
                origin = destination;
                continue;
            }
        }
        if duration <= 0 {
            return fail(Status::Unavailable, "march duration unavailable");
        }
        total += duration as u64;
        origin = destination;
    }
    let days = total.div_ceil(1000).max(u64::from(!route.is_empty()));
    Ok(u32::try_from(days).map_err(|_| "march duration out of range".to_string())?)
}

/// `MOVE` and `STOP` are declared by `signals`, which observes them.
pub fn points() -> Vec<Point> {
    vec![
        Point::keep(ROUTE_QUERY, "4c 89 4c 24 20 48 89 54 24 10 48 89 4c 24 08 55", "route query"),
        Point::keep(FIRST_LEG, "48 89 5c 24 08 55 56 57 41 56 41 57 48 83 ec 30", "remaining time on the first march step"),
        Point::keep(NEXT_LEG, "48 89 5c 24 18 48 89 74 24 20 57 41 56 41 57 48 83 ec 30", "time for a full march step"),
        Point::keep(TRANSPORTS, "48 8b c4 4c 89 40 18 48 89 50 10 53 55 56 57 41 54 41 55 41 56 41 57", "fleets that may carry an army"),
        Point::keep(MAY_CARRY, "48 89 5c 24 18 48 89 74 24 20 57 48 83 ec 20 41 8b f0 48 8b da 48 8b f9", "fleet may take an army aboard"),
        Point::keep(SHIP_ROOM, "48 89 5c 24 18 48 89 74 24 20 55 57 41 54 41 56 41 57 48 8d 6c 24 c9 48 81 ec e0 00 00 00", "regiments a ship carries"),
    ]
}

/// Whether routes are off, and for how long ([`ROUTES_ON`], [`OFF_FOR_THE_WORLD`],
/// [`OFF_FOR_THE_PROCESS`]): the longer of the two once both were set.
static POISONED: AtomicU8 = AtomicU8::new(ROUTES_ON);
const ROUTES_ON: u8 = 0;
/// A route's cleanup was unsafe: the temporary route shared nodes with the
/// army's own, or could not be read or freed, so it was left as it was. What
/// that leaves lies in the armies of the world it was asked in, which a load
/// or a world reset replaces: routes come back then
/// ([`world_replaced`]), though not at a change of country, which keeps them.
const OFF_FOR_THE_WORLD: u8 = 1;
/// The game's route query faulted. What it left half done may lie wherever
/// it reaches, the game's heap and caches outside the world among it, and
/// nothing shows that a load rebuilds that: routes stay off until the game
/// starts again.
const OFF_FOR_THE_PROCESS: u8 = 2;

fn poison(how_long: u8) {
    POISONED.fetch_max(how_long, Ordering::AcqRel);
}

/// The game's world was replaced (a save began to be read, or the world was
/// reset): routes off for the world they failed in come back.
pub fn world_replaced() {
    let _ = POISONED.compare_exchange(OFF_FOR_THE_WORLD, ROUTES_ON, Ordering::AcqRel, Ordering::Acquire);
}

/// Why routes are off, if they are.
fn routes_off() -> Option<&'static str> {
    match POISONED.load(Ordering::Acquire) {
        ROUTES_ON => None,
        OFF_FOR_THE_WORLD => {
            Some("routes are off until another save is loaded or the game returns to the main menu: an earlier route could not be cleaned up safely")
        }
        _ => Some("routes are off until the game starts again: the game's route query faulted earlier"),
    }
}
/// Thread currently mutating a route on behalf of an extension; the signal hooks
/// ignore route changes made while this is set.
static OWN_MUTATION: AtomicU32 = AtomicU32::new(0);

pub fn own_mutation_thread() -> u32 {
    OWN_MUTATION.load(Ordering::SeqCst)
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Path {
    pub ids: Vec<u32>,
    pub nodes: Vec<usize>,
}

/// Reads a native route (see [`list`]).
pub fn read_path(m: &Memory, list: ValList<i32>) -> GResult<Path> {
    let count = list.count(m)?;
    if !(0..=50_000).contains(&count) || list.changing(m)? {
        return Err("invalid or pending path header".to_string().into());
    }
    let mut node = list.head(m)?;
    let mut previous = 0;
    let mut seen = BTreeSet::new();
    let mut path = Path::default();
    for _ in 0..count {
        if node == 0 || !seen.insert(node) {
            return Err("path cycle or null link".to_string().into());
        }
        if m.ptr(node + list::PREVIOUS)? != previous || m.u8(node + list::REMOVED)? != 0 {
            return Err("path back link or tombstone".to_string().into());
        }
        let id = m.i32(node + list::ITEM)?;
        if id <= 0 {
            return Err("invalid path province".to_string().into());
        }
        path.ids.push(id as u32);
        path.nodes.push(node);
        previous = node;
        node = m.ptr(node + list::NEXT)?;
    }
    if node != 0 || list.tail(m)? != previous {
        return Err("path tail mismatch".to_string().into());
    }
    Ok(path)
}

/// Which order capability is running [`preflight`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OrderOp {
    Route,
    Move,
    Stop,
}

/// State of an army that may receive a route query or order, captured to detect changes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct OrderState {
    origin: u32,
    movement_locked: bool,
    path: Path,
    identity: Vec<usize>,
}

/// Validates an army for `op` (`Route`, `Move`, or `Stop`):
/// - `Route` (read-only) requires only regiments and a location;
/// - `Move` matches EU4's right-click refusal rules (battle, fort assault,
///   retreat, attached, or no regiments), allowing exiled, non-assaulting
///   besieging, mission-running, and movement-locked armies;
/// - `Stop` also refuses movement-locked armies, since native `cancel_movement`
///   does not check the lock and would clear `+0x202`.
///
/// An extension's routes and orders wait for the game to run; remote control's
/// act as the player while paused too (docs/game/military/army-orders.md).
fn preflight(m: &Memory, ctx: &Ctx, army: Unit, caller: Caller, op: OrderOp) -> GResult<OrderState> {
    let kind = army::kind(m, army)?;
    if kind == army::Kind::Other {
        return Err(checks::not_land().into());
    }
    if waits_for_time(caller) && paused(m, ctx)? {
        return Err(checks::paused().into());
    }
    let movement_locked = if kind == army::Kind::Army {
        let rec = army::record(m, &super::special_countries(m)?, army)?;
        let cond = rec.condition();
        match op {
            OrderOp::Route => checks::routable(&cond)?,
            OrderOp::Move => checks::movable(&cond)?,
            OrderOp::Stop => checks::stoppable(&cond)?,
        }
        rec.movement_locked
    } else {
        // A fleet's own state is checked by the game's move command; only the
        // fleet's own `+0x202` lock controls route continuation (0xd5cf90 stops
        // embarked armies before checking the fleet's own lock).
        army.movement_locked(m)?
    };
    let Some(origin_prov) = army.location(m)? else {
        return Err("army has no location".to_string().into());
    };
    let origin = origin_prov.id(m)? as u32;
    if origin == 0 {
        return Err("army has no location".to_string().into());
    }
    let (begin, end) = army.regiments().bounds(m)?;
    containers::span(begin, end, 8, MAX_UNITS)?;
    Ok(OrderState {
        origin,
        movement_locked,
        path: read_path(m, army.path())?,
        identity: vec![ctx.world.addr(), army.addr(), army.id(m)? as usize, ctx.player.0 as usize, ctx.date as usize, origin_prov.addr(), begin, end],
    })
}

/// Whether the caller's routes and orders wait for the game to run
/// ([`preflight`]).
fn waits_for_time(caller: Caller) -> bool {
    matches!(caller, Caller::Extension(_))
}

/// Route installed by an extension: valid while the army's current path is
/// an unconsumed suffix of it.
#[derive(Clone, Debug)]
struct Receipt {
    extension: usize,
    origin: u32,
    path: Path,
}

fn owned_suffix(origin: u32, original: &Path, current_origin: u32, current: &Path) -> bool {
    if current.ids.len() > original.ids.len() {
        return false;
    }
    let consumed = original.ids.len() - current.ids.len();
    let expected_origin = if consumed == 0 { origin } else { original.ids[consumed - 1] };
    current_origin == expected_origin && original.ids[consumed..] == current.ids && original.nodes[consumed..] == current.nodes
}

#[derive(Default)]
pub struct Orders {
    receipts: BTreeMap<u64, Receipt>,
}

struct OwnGuard;
impl OwnGuard {
    fn new() -> Self {
        OWN_MUTATION.store(eu4_harmony_core_base::thread_id(), Ordering::SeqCst);
        OwnGuard
    }
}
impl Drop for OwnGuard {
    fn drop(&mut self) {
        OWN_MUTATION.store(0, Ordering::SeqCst);
    }
}

impl Orders {
    pub fn clear(&mut self) {
        self.receipts.clear();
    }

    /// Forgets the receipt when the route was changed by someone else.
    pub fn revoke(&mut self, army: u64) {
        self.receipts.remove(&army);
    }

    pub fn route_source(&self, m: &Memory, unit: Unit, id: u64, caller: Caller) -> GResult<RouteSource> {
        let path = read_path(m, unit.path())?;
        if path.ids.is_empty() {
            return Ok(RouteSource::None);
        }
        let origin = army::location(m, unit)?;
        Ok(self.source(id, origin, &path, caller))
    }

    /// Who set the army `id`'s route `path`, which it follows from `origin`,
    /// as `caller` sees it.
    fn source(&self, id: u64, origin: u32, path: &Path, caller: Caller) -> RouteSource {
        if path.ids.is_empty() {
            return RouteSource::None;
        }
        match self.receipts.get(&id) {
            Some(r) if owned_suffix(r.origin, &r.path, origin, path) => {
                if caller == Caller::Extension(r.extension) {
                    RouteSource::Own
                } else {
                    RouteSource::OtherExtension
                }
            }
            _ => RouteSource::External,
        }
    }

    /// Records an order that was carried out, which left the army `id` on
    /// `path` from `origin`. An extension's route stays its own until someone
    /// else changes it. A remote client's order is the player's: the army is
    /// taken back from any extension, and the army's ID is returned, to be
    /// raised once as a player order.
    fn settle(&mut self, caller: Caller, id: u64, origin: u32, path: Path) -> Option<u64> {
        match caller {
            Caller::Extension(extension) if !path.ids.is_empty() => {
                self.receipts.insert(id, Receipt { extension, origin, path });
                None
            }
            Caller::Extension(_) => {
                self.receipts.remove(&id);
                None
            }
            Caller::Remote(_) => {
                self.receipts.remove(&id);
                Some(id)
            }
        }
    }

    /// Runs the game's route query into a temporary list, returns the route IDs,
    /// and frees the temporary list. The army's own route is never touched.
    /// When the army is movement-locked with a first step, the locked step is
    /// kept and the suffix is queried from there (with `read_route = 1`, matching
    /// `0xd429e0`'s map preview; note that on a multi-step locked route `0xd45250`
    /// walks the untrimmed route backwards during read-only preview whereas
    /// `move_order` with `clear_all_but_next=yes` trims the suffix first).
    #[expect(clippy::too_many_arguments, reason = "the game, its campaign and map, the army, its goal, caller, and op")]
    fn query_route(
        &mut self,
        m: &Memory,
        ctx: &Ctx,
        geography: &mut geography::Geography,
        army: Unit,
        goal: u32,
        caller: Caller,
        op: OrderOp,
    ) -> GResult<Option<Vec<u32>>> {
        if let Some(why) = routes_off() {
            return fail(Status::Unavailable, why);
        }
        let before = preflight(m, ctx, army, caller, op)?;
        let locked_next = if before.movement_locked {
            match before.path.ids.first().copied() {
                Some(next) => Some(next),
                None if op == OrderOp::Move => return Err(checks::locked_without_route().into()),
                None => None,
            }
        } else {
            None
        };
        if locked_next == Some(goal) {
            return Ok(Some(vec![goal]));
        }
        let (query_origin_id, query_origin_addr) = match locked_next {
            Some(next) => (next, geography.province_address(m, ctx, next)?),
            None => (before.origin, army.location(m)?.ok_or_else(|| "army has no location".to_string())?.addr()),
        };
        let goal_address = geography.province_address(m, ctx, goal)?;
        let mut policy = m.at(globals::ROUTE_POLICY);
        let mut options = [0u64; RouteOptions::SIZE / 8];
        let options_obj = RouteOptions::from_addr(options.as_mut_ptr() as usize).expect("stack RouteOptions is non-null");
        options_obj.set_one_hop(m, 1)?;
        if locked_next.is_some() {
            options_obj.set_read_route(m, 1)?;
        }
        options_obj.set_limit(m, -1)?;
        options_obj.set_tag(m, Tag(RouteOptions::NO_TAG))?;
        let mut header = [0u64; list::SIZE / 8];
        let h = header.as_mut_ptr() as usize;
        let temp_list = ValList::<i32>::from_addr(h).expect("stack path header is non-null");
        let queried = ROUTE_QUERY.call(m, [&mut policy as *mut usize as usize, army.addr(), query_origin_addr, goal_address, h, options_obj.addr(), 0, 0]);
        let result = (|| {
            let found = match queried {
                Ok(v) => v as u8 != 0,
                Err(e) => {
                    poison(OFF_FOR_THE_PROCESS);
                    return Err(format!("native route query failed: {e}").into());
                }
            };
            let path = read_path(m, temp_list)?;
            if preflight(m, ctx, army, caller, op)? != before {
                return Err("route query changed the army".to_string().into());
            }
            if !found {
                return Ok(None);
            }
            let bad_endpoint =
                if goal == query_origin_id { !path.ids.is_empty() } else { path.ids.last() != Some(&goal) || path.ids.first() == Some(&query_origin_id) };
            if bad_endpoint {
                return Err("route endpoints do not match the query".to_string().into());
            }
            let ids = match locked_next {
                Some(next) => {
                    let mut full = Vec::with_capacity(1 + path.ids.len());
                    full.push(next);
                    full.extend_from_slice(&path.ids);
                    full
                }
                None => path.ids,
            };
            Ok(Some(ids))
        })();
        // Free the temporary list, after making sure it shares no node with the army's route.
        let cleaned = (|| -> GResult<()> {
            let current = read_path(m, army.path())?;
            let protected: BTreeSet<_> = before.path.nodes.iter().chain(current.nodes.iter()).copied().collect();
            let temp = read_path(m, temp_list)?;
            if temp.nodes.iter().any(|n| protected.contains(n)) {
                return Err("temporary route shares nodes with the army route".to_string().into());
            }
            for node in temp.nodes {
                eu4_harmony_core_native::game_heap::delete(m, node, list::NODE_SIZE)?;
            }
            Ok(())
        })();
        if let Err(e) = cleaned {
            poison(OFF_FOR_THE_WORLD);
            return Err(format!("unsafe route cleanup: {}", e.message).into());
        }
        result
    }

    pub fn find_route(&mut self, m: &Memory, ctx: &Ctx, geography: &mut geography::Geography, unit: Unit, goal: u32, caller: Caller) -> GResult<Vec<u32>> {
        match self.query_route(m, ctx, geography, unit, goal, caller, OrderOp::Route)? {
            Some(ids) => Ok(ids),
            None => Err(checks::no_route(goal).into()),
        }
    }

    /// Moves the army to `goal` with the game's move command, which takes
    /// the game's route there, as the player's right click on the map does;
    /// refused when the game finds none. To the province it is in, it stops
    /// an unlocked army, or reroutes a movement-locked army back to its origin
    /// after its locked step. Returns the army's ID when the caller acts as
    /// the player.
    pub fn move_army(&mut self, session: &Session, geography: &mut geography::Geography, unit: Unit, id: u64, goal: u32) -> GResult<Option<u64>> {
        let (m, ctx, caller) = (session.m, &session.ctx, session.caller);
        let before = preflight(m, ctx, unit, caller, OrderOp::Move)?;
        if !before.movement_locked && goal == before.origin {
            return self.stop_army(session, unit, id);
        }
        // The route query the command makes, asked first: the command does
        // nothing, and says nothing, when it finds no route.
        let Some(expected) = self.query_route(m, ctx, geography, unit, goal, caller, OrderOp::Move)? else {
            let sea = Province::from_addr(geography.province_address(m, ctx, goal)?).ok_or_else(|| "null province".to_string())?;
            return Err(boarding_refused(m, ctx, unit, sea, goal)?.unwrap_or_else(|| checks::no_route(goal)).into());
        };
        order(session.commands, &move_text(unit.id(m)?, before.origin, goal, before.movement_locked))?;
        let after = read_path(m, unit.path())?;
        if after.ids.last() != Some(&goal) || (before.movement_locked && after.ids.first() != expected.first()) {
            return Err("the game's move command left the army without a route to its goal".to_string().into());
        }
        Ok(self.settle(caller, id, before.origin, after))
    }

    /// Stops the army where it is, with the game's command that cancels its
    /// movement, as the player's right click on the province it is in does.
    /// Returns the army's ID when the caller acts as the player.
    pub fn stop_army(&mut self, session: &Session, unit: Unit, id: u64) -> GResult<Option<u64>> {
        let (m, caller) = (session.m, session.caller);
        let before = preflight(m, &session.ctx, unit, caller, OrderOp::Stop)?;
        if !before.path.ids.is_empty() {
            order(session.commands, &stop_text(unit.id(m)?))?;
        }
        if !read_path(m, unit.path())?.ids.is_empty() {
            return Err("army still has a route after stop".to_string().into());
        }
        Ok(self.settle(caller, id, before.origin, Path::default()))
    }
}

/// `(fleet, army, regiments)`: whether the fleet may take the army aboard,
/// with room for `regiments` (all the army's when negative) beside those
/// aboard already: the route query's test of a step onto the sea, made for
/// each fleet there (docs/game/military/units.md).
const MAY_CARRY: GameFunction<3> = GameFunction::at(0x90acf0);
/// `(ship) → i32`: the regiments a ship carries.
const SHIP_ROOM: GameFunction<1> = GameFunction::at(0xae1a40);

/// Why a land army finds no route onto the sea zone `sea`, when that is
/// the boarding: the player has no fleet there, or none with room for the
/// whole army, which a step onto the sea needs. None when a fleet there may
/// take it, or `sea` is land, or the unit a fleet.
fn boarding_refused(m: &Memory, ctx: &Ctx, army: Unit, sea: Province, goal: u32) -> GResult<Option<eu4_harmony_remote::Error>> {
    if !army::is_army(m, army)? || sea.geometry(m)?.ok_or_else(|| "province has no geometry".to_string())?.terrain(m)? & ProvinceGeometry::LAND != 0 {
        return Ok(None);
    }
    let mut fleets = Vec::new();
    for unit in sea.units().read(m, MAX_UNITS)? {
        if army::kind(m, unit)? == army::Kind::Fleet && unit.owner(m)? == ctx.player {
            fleets.push(unit);
        }
    }
    let mut most = 0;
    for &fleet in &fleets {
        if MAY_CARRY.call(m, [fleet.addr(), army.addr(), -1i32 as u32 as usize])? as u8 != 0 {
            return Ok(None);
        }
        let mut room = 0i64;
        for ship in fleet.regiments().slots(m, MAX_UNITS)? {
            room += SHIP_ROOM.call(m, [ship.map_or(0, |s| s.addr())])? as i32 as i64;
        }
        for aboard in army::aboard(m, fleet)? {
            room -= army::regiments(m, aboard)? as i64;
        }
        most = most.max(room.max(0) as u32);
    }
    Ok(Some(match fleets.is_empty() {
        true => checks::no_fleet_to_board(goal),
        false => checks::no_room_aboard(goal, army::regiments(m, army)?, most),
    }))
}

/// `(country, std::vector*, army)`: the fleets of the country's that may
/// carry the army, as the right click's automatic transport gathers them.
pub const TRANSPORTS: GameFunction<3> = GameFunction::at(0x342170);

/// Has the player's fleets carry an own land army to `goal`, as the right
/// click's automatic transport does once the player accepts its dialog: the
/// fleets that may carry it, and the game's transport command for them.
pub fn transport(session: &Session, army: Unit, id: u64, goal: u32) -> GResult<()> {
    let (m, ctx) = (session.m, &session.ctx);
    let mut vector = [0u64; 3];
    let at = vector.as_mut_ptr() as usize;
    let called = TRANSPORTS.call(m, [ctx.country.addr(), at, army.addr()]);
    let (begin, capacity) = (vector[0] as usize, vector[2] as usize);
    let fleets = (|| -> GResult<Vec<u64>> {
        called?;
        let vec = PtrVec::<Unit>::from_addr(at).expect("stack transport vector is non-null");
        let mut ids = Vec::new();
        for fleet in vec.read(m, MAX_UNITS)? {
            if army::kind(m, fleet)? == army::Kind::Fleet {
                ids.push(fleet.id(m)?);
            }
        }
        Ok(ids)
    })();
    // The vector's buffer is the game's: freed as its own small blocks are.
    if begin != 0 && capacity > begin && capacity - begin < 0x1000 {
        eu4_harmony_core_native::game_heap::delete(m, begin, capacity - begin)?;
    }
    let fleets = fleets?;
    if fleets.is_empty() {
        return Err(checks::no_transports().into());
    }
    order(session.commands, &transport_text(id, &fleets, goal))
}

/// The automatic transport command: the army, the fleets that carry it, and
/// where to.
fn transport_text(army: u64, fleets: &[u64], goal: u32) -> String {
    let carried = fleets.iter().fold(Block::new().id("army", army), |block, &fleet| block.id("navy", fleet));
    write("start_auto_fleet_transport", carried.word("province_id", goal))
}

/// The game's move command for the army with the ID `id`, in `origin`, to
/// `goal`, as the player's right click on another province makes it: when
/// `keep_first` is set (a movement-locked unit), emits `clear_all_but_next=yes`
/// without `clear=yes` so `0xd5cf90` trims nodes after `path[0]` via `0xd54940`
/// without clearing `+0x202`; otherwise emits `clear=yes`
/// (docs/game/military/army-orders.md).
fn move_text(id: u64, origin: u32, goal: u32, keep_first: bool) -> String {
    let order = Block::new().id("unit", id).block("province", Block::new().value(goal)).word("location", origin);
    let order = if keep_first {
        order.word("cancel_autofleet", "yes").word("clear_all_but_next", "yes")
    } else {
        order.word("clear", "yes").word("cancel_autofleet", "yes")
    };
    write("move_order", order)
}

/// The game's command that cancels the movement of the army with the ID
/// `id`, as the player's right click on the province it is in makes it.
fn stop_text(id: u64) -> String {
    write("cancel_movement", Block::new().id("unit", id).word("cancel_autofleet", "yes").word("reason", 1))
}

/// Has the game carry out the army's command `text` through `commands` at
/// once, the route changes it makes the framework's own.
fn order(commands: Commands, text: &str) -> GResult<()> {
    let posted = commands.post_with(text, |run| {
        let _own = OwnGuard::new();
        run()
    });
    posted.map_err(|refused| super::action::refused(refused, "order the army there"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::As;

    #[test]
    fn routes_off_for_their_world_come_back_with_another_and_those_off_for_the_process_do_not() {
        // No other test turns routes off.
        assert_eq!(routes_off(), None);
        poison(OFF_FOR_THE_WORLD);
        assert!(routes_off().unwrap().contains("until another save is loaded"));
        world_replaced();
        assert_eq!(routes_off(), None);
        poison(OFF_FOR_THE_PROCESS);
        poison(OFF_FOR_THE_WORLD);
        world_replaced();
        assert!(routes_off().unwrap().contains("until the game starts again"));
        POISONED.store(ROUTES_ON, Ordering::Release);
    }

    fn path(ids: &[u32], nodes: &[usize]) -> Path {
        Path { ids: ids.into(), nodes: nodes.into() }
    }

    #[test]
    fn an_order_names_the_army_by_its_number_and_type() {
        assert_eq!(
            move_text(12 << 32 | 54, 183, 185, false),
            "move_order={ unit={ id=12 type=54 } province={ 185 } location=183 clear=yes cancel_autofleet=yes }"
        );
        assert_eq!(
            move_text(12 << 32 | 54, 183, 185, true),
            "move_order={ unit={ id=12 type=54 } province={ 185 } location=183 cancel_autofleet=yes clear_all_but_next=yes }"
        );
        assert_eq!(stop_text(12 << 32 | 54), "cancel_movement={ unit={ id=12 type=54 } cancel_autofleet=yes reason=1 }");
        assert_eq!(
            transport_text(12 << 32 | 54, &[20 << 32 | 54, 21 << 32 | 54], 236),
            "start_auto_fleet_transport={ army={ id=12 type=54 } navy={ id=20 type=54 } navy={ id=21 type=54 } province_id=236 }"
        );
    }

    #[test]
    fn suffix_ownership_requires_origin_and_exact_nodes() {
        let p = path(&[2, 3, 4], &[20, 30, 40]);
        assert!(owned_suffix(1, &p, 1, &p));
        assert!(owned_suffix(1, &p, 2, &path(&[3, 4], &[30, 40])));
        assert!(!owned_suffix(1, &p, 1, &path(&[3, 4], &[30, 40])));
        assert!(!owned_suffix(1, &p, 2, &path(&[3, 4], &[300, 400])));
        assert!(owned_suffix(1, &path(&[2, 3], &[20, 30]), 3, &path(&[], &[])));
        assert!(!owned_suffix(1, &path(&[2], &[20]), 1, &path(&[2, 3], &[20, 30])));
    }

    #[test]
    fn only_an_extension_s_orders_wait_for_a_paused_game() {
        assert!(waits_for_time(Caller::Extension(0)));
        assert!(!waits_for_time(Caller::Remote(As::Player)));
    }

    #[test]
    fn a_remote_order_is_the_players() {
        let mut orders = Orders::default();
        let route = path(&[2, 3], &[20, 30]);
        let first = Caller::Extension(0);

        assert_eq!(orders.settle(first, 7, 1, route.clone()), None);
        assert_eq!(orders.source(7, 1, &route, first), RouteSource::Own);
        assert_eq!(orders.source(7, 1, &route, Caller::Extension(1)), RouteSource::OtherExtension);
        assert_eq!(orders.source(7, 1, &route, Caller::Remote(As::Player)), RouteSource::OtherExtension);

        // A remote client moves the army: it is taken back from the extension,
        // and one player's order comes out.
        let remote = path(&[4], &[40]);
        assert_eq!(orders.settle(Caller::Remote(As::Player), 7, 1, remote.clone()), Some(7));
        assert!(orders.receipts.is_empty());
        for caller in [first, Caller::Extension(1), Caller::Remote(As::Player)] {
            assert_eq!(orders.source(7, 1, &remote, caller), RouteSource::External);
        }

        // Stopping is an order too, whether or not anyone owned the army.
        assert_eq!(orders.settle(first, 7, 1, route.clone()), None);
        assert_eq!(orders.settle(Caller::Remote(As::Player), 7, 1, Path::default()), Some(7));
        assert_eq!(orders.settle(Caller::Remote(As::Player), 8, 1, Path::default()), Some(8));
        assert!(orders.receipts.is_empty());
        assert_eq!(orders.source(7, 1, &Path::default(), first), RouteSource::None);

        // An extension stopping its army gives the route up without an order.
        assert_eq!(orders.settle(first, 7, 1, route.clone()), None);
        assert_eq!(orders.settle(first, 7, 1, Path::default()), None);
        assert!(orders.receipts.is_empty());
    }

    #[test]
    fn reads_linked_path_and_rejects_corruption() {
        let m = Memory { base: 0 };
        let mut header = [0u64; 3];
        let mut first = [0u64; 4];
        let mut second = [0u64; 4];
        let h = header.as_mut_ptr() as usize;
        let a = first.as_mut_ptr() as usize;
        let b = second.as_mut_ptr() as usize;
        let put = |p: usize, v: u64| m.write(p, &v.to_le_bytes()).unwrap();
        put(h, a as u64);
        put(h + 8, b as u64);
        put(h + 16, 2);
        put(a, 2);
        put(a + 16, b as u64);
        put(b, 3);
        put(b + 8, a as u64);
        let list = ValList::<i32>::from_addr(h).unwrap();
        assert_eq!(read_path(&m, list).unwrap(), path(&[2, 3], &[a, b]));
        put(b + 8, 0);
        assert!(read_path(&m, list).is_err());
        put(b + 8, a as u64);
        m.write(b + 0x18, &[1]).unwrap();
        assert!(read_path(&m, list).is_err());
    }
}
