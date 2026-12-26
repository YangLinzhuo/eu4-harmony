//! The player's armies and the armies they can see: reading them, the routes
//! the game would choose, and moving and stopping them.
//!
//! An extension's order installs a route that stays its own until someone
//! else changes it. A remote client's order is the player's: it takes the
//! army back from the extension that was moving it, and extensions hear that
//! the player gave the army an order, exactly once
//! (ADR remote-control-uses-capabilities).
use super::{army, geography, orders, signals, thousandths, with_state, Caller, GResult, Session};
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::{Province, Unit};
use eu4_harmony_remote::checks::armies as checks;
use eu4_harmony_remote::armies::{self as remote, args, ArmyKind, Blocked, RouteBy};
use eu4_harmony_remote::ArmyId;
use eu4_harmony_remote::CountryTag;
use eu4_harmony_remote::ProvinceId;

pub use super::army::Army;
pub use super::orders::RouteSource;

/// What a capability tells of an army's units beyond its record: its
/// regiments by kind, their strength, its morale, its leader and what it
/// costs, the last only where the caller sees its owner's budget.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Detail {
    units: remote::Units,
    strength: i32,
    max_strength: i32,
    morale: i32,
    max_morale: i32,
    leader: Option<u32>,
    maintenance: Option<i32>,
}

impl Detail {
    /// Of `unit`; its maintenance only `with_maintenance`.
    fn of(m: &Memory, unit: Unit, with_maintenance: bool) -> GResult<Self> {
        let mut units = remote::Units::default();
        let (mut strength, mut max_strength) = (0i32, 0i32);
        for r in army::regiments_of(m, unit)? {
            use army::UnitKind as K;
            let count = match r.kind {
                K::Infantry => &mut units.infantry,
                K::Cavalry => &mut units.cavalry,
                K::Artillery => &mut units.artillery,
                K::HeavyShip => &mut units.heavy_ship,
                K::LightShip => &mut units.light_ship,
                K::Galley => &mut units.galley,
                K::Transport => &mut units.transport,
            };
            *count += 1;
            strength = strength.saturating_add(r.strength);
            max_strength = max_strength.saturating_add(r.max_strength);
        }
        let (morale, max_morale) = army::morale(m, unit)?;
        Ok(Self {
            units,
            strength,
            max_strength,
            morale,
            max_morale,
            leader: super::leaders::leading(m, unit)?,
            maintenance: if with_maintenance { Some(army::maintenance(m, unit)?) } else { None },
        })
    }
}

/// An army as a capability answers it, with its route and who set it.
fn shown(a: &Army, detail: Detail, route: Vec<ProvinceId>, source: RouteSource) -> remote::Army {
    let blocked = if a.land {
        [
            (a.in_battle, Blocked::InBattle),
            (a.assaulting, Blocked::Assaulting),
            (a.retreating, Blocked::Retreating),
            (a.movement_locked, Blocked::MovementLocked),
            (a.attached_to.is_some(), Blocked::Attached),
        ]
        .into_iter()
        .filter_map(|(set, why)| set.then_some(why))
        .collect()
    } else {
        // Keep deprecated `blocked` empty on fleets for api 0.3 parity; read
        // dedicated state fields (`in_battle`, `movement_locked`, etc.) instead.
        Vec::new()
    };
    remote::Army {
        id: ArmyId(a.id),
        owner: CountryTag(a.owner.letters()),
        kind: if a.land { ArmyKind::Army } else { ArmyKind::Navy },
        province: (a.province != 0).then_some(ProvinceId(a.province)),
        regiments: a.regiments,
        in_battle: a.in_battle,
        sieging: a.sieging,
        assaulting: a.assaulting,
        retreating: a.retreating,
        exiled: a.exiled,
        movement_locked: a.movement_locked,
        attached_to: a.attached_to.map(ArmyId),
        mission: a.mission,
        mothballed: a.mothballed,
        blocked,
        route,
        // Remote control's orders are the player's, so to it a route is
        // never its own: only an extension's is.
        route_by: match source {
            RouteSource::None => None,
            RouteSource::External => Some(RouteBy::PlayerOrGame),
            RouteSource::Own => Some(RouteBy::ThisMod),
            RouteSource::OtherExtension => Some(RouteBy::OtherMod),
        },
        aboard: a.aboard.map(ArmyId),
        carrying: a.carrying,
        units: detail.units,
        strength: thousandths(detail.strength),
        max_strength: thousandths(detail.max_strength),
        morale: thousandths(detail.morale),
        max_morale: thousandths(detail.max_morale),
        leader: detail.leader,
        maintenance: detail.maintenance.map(thousandths),
    }
}

/// An own army with its route, as `caller` sees it.
fn own(m: &Memory, caller: Caller, unit: Unit, id: u64) -> GResult<remote::Army> {
    let army = army::record(m, &super::special_countries(m)?, unit)?;
    let route = orders::read_path(m, unit.path())?.ids.into_iter().map(ProvinceId).collect();
    let source = with_state(|s| s.orders.route_source(m, unit, id, caller))?;
    Ok(shown(&army, Detail::of(m, unit, true)?, route, source))
}

/// One of the player's armies or fleets, with its route.
pub fn get(Session { m, ctx, caller, .. }: Session, args::Get { army: ArmyId(id) }: args::Get) -> GResult<remote::Army> {
    let Some((_, unit, _)) = army::roster(m, &ctx)?.into_iter().find(|(i, _, _)| *i == id) else {
        return Err(checks::not_own(id).into());
    };
    own(m, caller, unit, id)
}

/// The regiments of one of the player's armies, or a fleet's ships.
pub fn regiments(Session { m, ctx, .. }: Session, args::Regiments { army: ArmyId(id) }: args::Regiments) -> GResult<Vec<remote::Regiment>> {
    let Some((_, unit, _)) = army::roster(m, &ctx)?.into_iter().find(|(i, _, _)| *i == id) else {
        return Err(checks::not_own(id).into());
    };
    Ok(army::regiments_of(m, unit)?
        .into_iter()
        .map(|r| remote::Regiment {
            id: r.number,
            name: r.name,
            kind: r.kind.into(),
            unit_type: r.unit_type,
            strength: thousandths(r.strength),
            morale: thousandths(r.morale),
        })
        .collect())
}

/// All the player's armies and fleets, each with its route.
pub fn list(Session { m, ctx, caller, .. }: Session) -> GResult<Vec<remote::Army>> {
    army::roster(m, &ctx)?.into_iter().map(|(id, unit, _)| own(m, caller, unit, id)).collect()
}

/// Filters an army's state for `session`'s view: in the player's view, another
/// country's army only exposes states shown directly on the map (battle,
/// siege/assault, retreat, and exile), hiding private states.
fn visible_state(session: Session, a: Army) -> Army {
    if session.sees_all_of(a.owner) {
        a
    } else {
        Army { movement_locked: false, attached_to: None, mission: None, mothballed: false, ..a }
    }
}

/// Land armies in a province: in the player's view those the player can see,
/// none under fog, and [`Status::NotReady`] while visibility is not current,
/// and of another country's only what the map shows (in battle, sieging,
/// assaulting, retreating, and exiled); in the full view every one, as the game
/// keeps it.
pub fn in_province(session: Session, args::At { province: ProvinceId(province) }: args::At) -> GResult<Vec<remote::Army>> {
    session.require_current_visibility()?;
    let Session { m, ctx, view, .. } = session;
    let prov = Province::from_addr(with_state(|s| s.geography.province_address(m, &ctx, province))?).ok_or_else(|| "null province".to_string())?;
    army::in_province(m, &ctx, prov, view)?
        .into_iter()
        .map(|(a, unit)| Ok(shown(&visible_state(session, a), Detail::of(m, unit, session.sees_inside(Some(a.owner)))?, Vec::new(), RouteSource::None)))
        .collect()
}

/// Whether an own land army may attack an army the player sees, wherever
/// that is.
pub fn can_attack_seen(Session { m, ctx, .. }: Session, args::CanAttack { army: ArmyId(army), target: ArmyId(target) }: args::CanAttack) -> GResult<bool> {
    if !signals::visibility_current(m, &ctx) {
        return Err(checks::visibility_not_current().into());
    }
    let army = army::own_land(m, &ctx, army)?;
    let other = army::seen(m, &ctx, target)?;
    Ok(other != army && army::can_attack(m, army, other)?)
}

/// Whether an own land army may go from a province to a neighboring one
/// now: the neighbor is open to it (military access and terrain; forts are
/// not considered), and so is the strait between them, if any.
pub fn can_step(Session { m, ctx, .. }: Session, args::CanStep { army: ArmyId(id), from: ProvinceId(from), to: ProvinceId(to) }: args::CanStep) -> GResult<bool> {
    let army = army::own_land(m, &ctx, id)?;
    let to_prov = Province::from_addr(with_state(|s| s.geography.province_address(m, &ctx, to))?).ok_or_else(|| "null province".to_string())?;
    if !army::can_enter(m, army, to_prov)? {
        return Ok(false);
    }
    let Some(strait) = with_state(|s| s.geography.strait_edge(m, &ctx, from, to))? else {
        return Ok(true);
    };
    let military = army::military_tag(m, &ctx, army)?;
    geography::strait_open(m, military, strait)
}

/// The route the game itself would choose for an own army or fleet; empty when
/// `goal` is where an unlocked unit is, or keeping the locked first step when
/// movement-locked. [`Status::NotFound`] when there is none. Asked by an
/// extension, [`Status::NotReady`] while the game is paused, as the orders
/// below; remote control asks as the player, paused or not.
pub fn find_route(Session { m, ctx, caller, .. }: Session, args::RouteTo { army: ArmyId(id), province: ProvinceId(goal) }: args::RouteTo) -> GResult<Vec<u32>> {
    let army = army::own(m, &ctx, id)?;
    with_state(|s| s.orders.find_route(m, &ctx, &mut s.geography, army, goal, caller))
}

pub fn travel_time(Session { m, ctx, caller, .. }: Session, args::TravelTime { army: ArmyId(id), province: ProvinceId(goal) }: args::TravelTime) -> GResult<remote::MarchEstimate> {
    let unit = army::own_land(m, &ctx, id)?;
    if unit.fleet(m)?.is_some() {
        return super::fail(super::Status::Unavailable, "travel time requires an army on land");
    }
    with_state(|state| {
        let route = state.orders.find_route(m, &ctx, &mut state.geography, unit, goal, caller)?;
        let days = orders::march_days(m, &ctx, &mut state.geography, unit, &route)?;
        let arrival_date = eu4_harmony_remote::Date(ctx.date).days_later(days).ok_or_else(|| "arrival date out of range".to_string())?;
        Ok(remote::MarchEstimate { days, arrival_date, route: route.into_iter().map(ProvinceId).collect() })
    })
}

/// Orders an own army or fleet along the game's route to `goal`. Done means
/// the route is installed, not that the army has arrived. An extension's
/// order is [`Status::NotReady`] while the game is paused; remote control's
/// is the player's, given while the game is paused as the player gives one.
/// With `transports`, an own land army is carried there by the player's
/// fleets, as the player's automatic transport carries it.
pub fn move_to(session: Session, args::Move { army: ArmyId(id), province: ProvinceId(goal), transports }: args::Move) -> GResult<()> {
    let Session { m, ctx, .. } = session;
    if transports.unwrap_or(false) {
        let army = army::own_land(m, &ctx, id)?;
        return orders::transport(&session, army, id, goal);
    }
    let army = army::own(m, &ctx, id)?;
    let ordered = with_state(|s| s.orders.move_army(&session, &mut s.geography, army, id, goal))?;
    if let Some(ordered) = ordered.filter(|_| session.acts_as_human_player()) {
        signals::raise(signals::Change::Ordered(ordered));
    }
    Ok(())
}

/// Stops an own land army where it is.
pub fn stop(session: Session, args::Stop { army: ArmyId(id) }: args::Stop) -> GResult<()> {
    let Session { m, ctx, .. } = session;
    let army = army::own_land(m, &ctx, id)?;
    let ordered = with_state(|s| s.orders.stop_army(&session, army, id))?;
    if let Some(ordered) = ordered.filter(|_| session.acts_as_human_player()) {
        signals::raise(signals::Change::Ordered(ordered));
    }
    Ok(())
}

/// The own land army shown in the open single-army panel.
pub fn selected(Session { m, ctx, .. }: Session) -> GResult<u64> {
    let army = match eu4_harmony_core_interface::ui::selected_army_ptr(m)? {
        eu4_harmony_core_interface::ui::SelectedArmyPanel::Open(army) => army,
        eu4_harmony_core_interface::ui::SelectedArmyPanel::NotOpen => return Err(eu4_harmony_remote::checks::armies::panel_not_open().into()),
    };
    let unit = Unit::from_addr(army).ok_or_else(eu4_harmony_remote::checks::armies::none_selected)?;
    if !super::army::is_own_army(m, ctx.player, unit)? {
        return Err(eu4_harmony_remote::checks::armies::none_selected().into());
    }
    Ok(unit.id(m)?)
}

/// The group's dependency points: none of its own.
pub fn points() -> Vec<eu4_harmony_core_native::points::Point> {
    Vec::new()
}

crate::catalogue::bind! {
    eu4_harmony_remote::armies: ArmyRequest => ArmyAnswer;
    Get => get;
    List => list;
    Regiments => regiments;
    At => in_province;
    RouteTo => find_route;
    TravelTime => travel_time;
    CanStep => can_step;
    CanAttack => can_attack_seen;
    Move => move_to;
    Stop => stop;
    Selected => selected;
    Options => super::units::options;
    Split => super::units::split;
    Merge => super::units::merge;
    Disband => super::units::disband;
    Consolidate => super::units::consolidate;
    Drill => super::units::drill;
    StopDrill => super::units::stop_drill;
    DetachKind => super::units::detach_kind;
    Attach => super::units::attach;
    Detach => super::units::detach;
    AttachToTransport => super::units::attach_to_transport;
    DetachFromTransport => super::units::detach_from_transport;
    DetachSpecialUnits => super::units::detach_special_units;
    AutoTransport => super::units::auto_transport;
    StopAutoTransport => super::units::stop_auto_transport;
    Mission => super::units::mission;
    StopMission => super::units::stop_mission;
    ScorchEarth { army } => session super::spendings::press_by_army(army, super::spendings::ByArmy::ScorchEarth);
    SeizeColony { army } => session super::spendings::press_by_army(army, super::spendings::ByArmy::SeizeColony);
    BurnColony { army } => session super::spendings::press_by_army(army, super::spendings::ByArmy::BurnColony);
    AttackNatives { army } => session super::spendings::press_by_army(army, super::spendings::ByArmy::AttackNatives);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_game::buffers::{byz, tur};
    use crate::game::As;
    use crate::game::{
        buffers::{self, Image, Object, Provinces},
        commands::record,
        Fail, Status, Tag,
    };
    use eu4_harmony_core_native::objects::{
        campaign::{classes, globals},
        list, Country, Regiment, UnitType,
    };
    use std::cell::RefCell;

    thread_local! {
        /// The units the game's lookup finds in this test's thread, by ID.
        static UNITS: RefCell<Vec<(u64, usize)>> = const { RefCell::new(Vec::new()) };
    }

    /// The game's morale of a unit, and its most: 2.5 of 3.
    extern "C" fn morale(_: usize, out: *mut i32, _: usize) -> *mut i32 {
        unsafe { *out = 2500 };
        out
    }
    extern "C" fn max_morale(_: usize, out: *mut i32, _: usize, _: usize) -> *mut i32 {
        unsafe { *out = 3000 };
        out
    }
    /// What a unit costs a month: 0.75 ducats.
    extern "C" fn maintenance(_: usize, out: *mut i32) -> *mut i32 {
        unsafe { *out = 750 };
        out
    }

    /// The game's lookup of an object by its ID: where a unit keeps it.
    extern "C" fn find_id(key: *const u64) -> usize {
        let id = unsafe { *key };
        UNITS.with(|u| u.borrow().iter().find(|(i, _)| *i == id).map_or(0, |(_, at)| at + Unit::ID_HOLDER))
    }

    /// The units: the Ottomans' army 11 in province 1, of `regiments`
    /// regiments, fighting or not; their fleet 12 there; Byzantium's army 21
    /// in province 2.
    struct Units {
        _image: Image,
        _provinces: Provinces,
        _objects: Vec<Object>,
        session: Session,
    }

    fn units(regiments: usize, fighting: bool) -> Units {
        let image = Image::new();
        let m = image.memory();
        image.function(army::FIND_ID.rva(), find_id as *const ());
        image.function(army::MORALE.rva(), morale as *const ());
        for (rva, function) in army::unit_functions(max_morale as *const (), maintenance as *const ()) {
            image.function(rva, function);
        }
        for rva in globals::SPECIAL_COUNTRIES {
            image.i32(rva, 0);
        }
        let provinces = Provinces::new(&image, 3);
        provinces.owner(1, tur()).owner(2, byz());
        // A regiment of infantry at 900 men, its type full at 1000.
        let unit_type = Object::new(0x80).i32(UnitType::KIND, 0).i32(UnitType::MAX_STRENGTH, 1000).string(UnitType::NAME, "tercio");
        let regiment = Object::new(0x88)
            .u32(Regiment::NUMBER, 7)
            .u64(Regiment::TYPE, unit_type.at() as u64)
            .i32(Regiment::STRENGTH, 900)
            .i32(Regiment::MORALE, 2500)
            .string(Regiment::NAME, "1st Regiment");
        let unit = |class: usize, id: u64, owner: Tag, province: u32, regiments: usize| {
            Object::new(0x290)
                .u64(0, m.at(class) as u64)
                .u64(Unit::ID, id)
                .u64(Unit::OWNER, owner.0)
                .u64(Unit::LOCATION, provinces.province(province) as u64)
                .vector(Unit::REGIMENTS, &vec![regiment.at() as u64; regiments])
        };
        let army = unit(classes::ARMY, 11, tur(), 1, regiments).u64(Unit::BATTLE, fighting.into());
        let (fleet, theirs) = (unit(classes::FLEET, 12, tur(), 1, 1), unit(classes::ARMY, 21, byz(), 2, 1));
        UNITS.with(|u| *u.borrow_mut() = vec![(11, army.at()), (12, fleet.at()), (21, theirs.at())]);
        let second = Object::new(list::NODE_SIZE).u64(list::ITEM, fleet.at() as u64);
        let first = Object::new(list::NODE_SIZE).u64(list::ITEM, army.at() as u64).u64(list::NEXT, second.at() as u64);
        let player = Object::country(tur(), Country::UNITS + 8).u64(Country::UNITS, first.at() as u64);
        let countries = Object::countries(&[&player]);
        let session = buffers::session(m, provinces.world(), tur(), player.at(), countries.at(), Caller::Remote(As::Player));
        Units { _image: image, _provinces: provinces, _objects: vec![unit_type, regiment, army, fleet, theirs, second, first, player, countries], session }
    }

    /// An order to move `id` to `goal`, on land.
    fn ordered(id: u64, goal: u32) -> args::Move {
        args::Move { army: ArmyId(id), province: ProvinceId(goal), transports: None }
    }

    fn refused(result: GResult<()>) -> (Status, String) {
        let Err(Fail { status, message }) = result else { panic!("{result:?} was ordered") };
        (status, message)
    }

    #[test]
    fn the_player_s_armies_and_fleets_are_read_with_their_routes() {
        let units = units(2, false);
        let all = list(units.session).unwrap();
        let summary: Vec<_> = all.iter().map(|a| (a.id.0, a.kind, a.province, a.regiments, a.route.len(), a.route_by)).collect();
        assert_eq!(summary, [(11, ArmyKind::Army, Some(ProvinceId(1)), 2, 0, None), (12, ArmyKind::Navy, Some(ProvinceId(1)), 1, 0, None)]);
        assert_eq!(get(units.session, args::Get { army: ArmyId(11) }).unwrap(), all[0]);
        assert_eq!(get(units.session, args::Get { army: ArmyId(21) }).unwrap_err().message, "no own army 21");
        // Its two regiments of infantry at 900 men each, as their panel
        // shows them.
        let army = &all[0];
        assert_eq!(army.units, remote::Units { infantry: 2, ..Default::default() });
        assert_eq!((army.strength, army.max_strength, army.morale, army.max_morale), (1.8, 2.0, 2.5, 3.0));
        assert_eq!((army.leader, army.maintenance), (None, Some(0.75)));
        let read = regiments(units.session, args::Regiments { army: ArmyId(11) }).unwrap();
        assert_eq!(read.len(), 2);
        assert_eq!(
            read[0],
            remote::Regiment {
                id: 7,
                name: "1st Regiment".into(),
                kind: eu4_harmony_remote::recruiting::UnitKind::Infantry,
                unit_type: "tercio".into(),
                strength: 0.9,
                morale: 2.5,
            }
        );
        assert_eq!(regiments(units.session, args::Regiments { army: ArmyId(21) }).unwrap_err().message, "no own army 21");
    }

    #[test]
    fn an_army_without_a_route_is_stopped_where_it_is_with_no_command() {
        let units = units(2, false);
        stop(units.session, args::Stop { army: ArmyId(11) }).unwrap();
        // Moving it to where it is stops it, as the right click there does.
        move_to(units.session, ordered(11, 1)).unwrap();
        assert!(record::posted().is_empty());
    }

    #[test]
    fn an_order_for_an_army_not_the_player_s_or_one_that_cannot_move_is_refused() {
        let some = units(2, false);
        assert_eq!(refused(stop(some.session, args::Stop { army: ArmyId(12) })), (Status::InvalidArgument, "not a land army".into()));
        assert_eq!(refused(stop(some.session, args::Stop { army: ArmyId(21) })), (Status::NotFound, "no own army 21".into()));
        assert_eq!(refused(move_to(some.session, ordered(99, 2))), (Status::NotFound, "no own army 99".into()));
        drop(some);
        assert_eq!(refused(stop(units(2, true).session, args::Stop { army: ArmyId(11) })), (Status::Rejected, "army is in battle".into()));
        assert_eq!(refused(move_to(units(0, false).session, ordered(11, 1))), (Status::Rejected, "army has no regiments".into()));

        assert!(record::posted().is_empty());
    }

    #[test]
    fn can_step_reuses_army_lookup_and_resolves_military_tag_only_for_straits() {
        use eu4_harmony_core_native::objects::{Adjacency, ProvinceGeometry};
        use std::cell::Cell;

        thread_local! {
            static FIND_CALLS: Cell<u32> = const { Cell::new(0) };
            static MILITARY_CALLS: Cell<u32> = const { Cell::new(0) };
            static STRAIT_CALLS: Cell<u32> = const { Cell::new(0) };
            static LAST_ENTER_ARGS: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
            static LAST_STRAIT_ARGS: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
            static ENTER_ALLOWED: Cell<bool> = const { Cell::new(true) };
            static STRAIT_IS_BLOCKED: Cell<bool> = const { Cell::new(false) };
        }
        extern "C" fn counted_find_id(key: *const u64) -> usize {
            FIND_CALLS.with(|c| c.set(c.get() + 1));
            find_id(key)
        }
        extern "C" fn fake_can_enter(army: usize, prov: usize, _: usize, _: usize, _: usize, _: usize, _: usize, _: usize, _: usize) -> usize {
            LAST_ENTER_ARGS.with(|c| c.set((army, prov)));
            usize::from(ENTER_ALLOWED.with(Cell::get))
        }
        extern "C" fn fake_military_tag(_: usize, out: *mut u64) -> *mut u64 {
            MILITARY_CALLS.with(|c| c.set(c.get() + 1));
            unsafe { *out = tur().0 };
            out
        }
        extern "C" fn fake_strait_blocked(military: usize, edge: usize) -> usize {
            STRAIT_CALLS.with(|c| c.set(c.get() + 1));
            LAST_STRAIT_ARGS.with(|c| c.set((military, edge)));
            usize::from(STRAIT_IS_BLOCKED.with(Cell::get))
        }

        let image = Image::new();
        let m = image.memory();
        image.function(army::FIND_ID.rva(), counted_find_id as *const ());
        image.function(army::CAN_ENTER.rva(), fake_can_enter as *const ());
        image.function(army::MILITARY_TAG.rva(), fake_military_tag as *const ());
        image.function(geography::STRAIT_BLOCKED.rva(), fake_strait_blocked as *const ());
        image.u64(classes::ARMY + Unit::CAN_ENTER, m.at(army::CAN_ENTER) as u64);
        image.u64(classes::ARMY + Unit::MILITARY_TAG, m.at(army::MILITARY_TAG) as u64);
        for rva in globals::SPECIAL_COUNTRIES {
            image.i32(rva, 0);
        }

        // Provinces 1, 2, 3, 5 are land; province 4 is the sea crossed by the strait 1 -> 3.
        let provinces = Provinces::new(&image, 6);
        provinces.owner(1, tur()).owner(2, tur()).owner(3, byz()).owner(5, tur());
        let sea_geom = m.ptr(provinces.province(4) + Province::GEOMETRY).unwrap();
        m.write(sea_geom + ProvinceGeometry::TERRAIN, &[0]).unwrap();

        let mut edges = vec![0u8; Adjacency::SIZE * 3];
        let write_edge = |buf: &mut [u8], to: u32, from: u32, through: i32, kind: i32| {
            buf[Adjacency::TO..Adjacency::TO + 4].copy_from_slice(&to.to_le_bytes());
            buf[Adjacency::FROM..Adjacency::FROM + 4].copy_from_slice(&from.to_le_bytes());
            buf[Adjacency::THROUGH..Adjacency::THROUGH + 4].copy_from_slice(&through.to_le_bytes());
            buf[Adjacency::KIND..Adjacency::KIND + 4].copy_from_slice(&kind.to_le_bytes());
        };
        write_edge(&mut edges[..Adjacency::SIZE], 2, 1, 0, Adjacency::LAND);
        write_edge(&mut edges[Adjacency::SIZE..Adjacency::SIZE * 2], 3, 1, 4, Adjacency::STRAIT);
        write_edge(&mut edges[Adjacency::SIZE * 2..], 5, 1, 0, Adjacency::RIVER);
        let edge_buf = Object::new(edges.len());
        edge_buf.set(0, &edges);
        let geom1 = m.ptr(provinces.province(1) + Province::GEOMETRY).unwrap();
        m.write(geom1 + ProvinceGeometry::ADJACENT, &(edge_buf.at() as u64).to_le_bytes()).unwrap();
        m.write(geom1 + ProvinceGeometry::ADJACENT + 8, &((edge_buf.at() + edges.len()) as u64).to_le_bytes()).unwrap();

        let army_obj = Object::new(0x240)
            .u64(0, m.at(classes::ARMY) as u64)
            .u64(Unit::ID, 11)
            .u64(Unit::OWNER, tur().0)
            .u64(Unit::LOCATION, provinces.province(1) as u64);
        let fleet_obj = Object::new(0x290)
            .u64(0, m.at(classes::FLEET) as u64)
            .u64(Unit::ID, 12)
            .u64(Unit::OWNER, tur().0)
            .u64(Unit::LOCATION, provinces.province(4) as u64);
        UNITS.with(|u| *u.borrow_mut() = vec![(11, army_obj.at()), (12, fleet_obj.at())]);
        let player = Object::country(tur(), Country::UNITS + 8);
        let countries = Object::countries(&[&player]);
        let session = buffers::session(m, provinces.world(), tur(), player.at(), countries.at(), Caller::Remote(As::Player));

        let reset = || {
            FIND_CALLS.with(|c| c.set(0));
            MILITARY_CALLS.with(|c| c.set(0));
            STRAIT_CALLS.with(|c| c.set(0));
            LAST_ENTER_ARGS.with(|c| c.set((0, 0)));
            LAST_STRAIT_ARGS.with(|c| c.set((0, 0)));
        };

        // Plain land neighbor: one army lookup, exact CAN_ENTER args, zero military_tag/strait calls.
        ENTER_ALLOWED.with(|c| c.set(true));
        reset();
        assert!(can_step(session, args::CanStep { army: ArmyId(11), from: ProvinceId(1), to: ProvinceId(2) }).unwrap());
        assert_eq!((FIND_CALLS.with(Cell::get), MILITARY_CALLS.with(Cell::get), STRAIT_CALLS.with(Cell::get)), (1, 0, 0));
        assert_eq!(LAST_ENTER_ARGS.with(Cell::get), (army_obj.at(), provinces.province(2)));

        // River neighbor: also skips military_tag and strait blockade checks.
        reset();
        assert!(can_step(session, args::CanStep { army: ArmyId(11), from: ProvinceId(1), to: ProvinceId(5) }).unwrap());
        assert_eq!((FIND_CALLS.with(Cell::get), MILITARY_CALLS.with(Cell::get), STRAIT_CALLS.with(Cell::get)), (1, 0, 0));
        assert_eq!(LAST_ENTER_ARGS.with(Cell::get), (army_obj.at(), provinces.province(5)));

        // Open strait neighbor: resolves military_tag and queries strait blockade once with exact edge address.
        STRAIT_IS_BLOCKED.with(|c| c.set(false));
        reset();
        assert!(can_step(session, args::CanStep { army: ArmyId(11), from: ProvinceId(1), to: ProvinceId(3) }).unwrap());
        assert_eq!((FIND_CALLS.with(Cell::get), MILITARY_CALLS.with(Cell::get), STRAIT_CALLS.with(Cell::get)), (1, 1, 1));
        assert_eq!(LAST_STRAIT_ARGS.with(Cell::get), (tur().0 as usize, edge_buf.at() + Adjacency::SIZE));

        // Blocked strait neighbor returns false.
        STRAIT_IS_BLOCKED.with(|c| c.set(true));
        reset();
        assert!(!can_step(session, args::CanStep { army: ArmyId(11), from: ProvinceId(1), to: ProvinceId(3) }).unwrap());
        assert_eq!((FIND_CALLS.with(Cell::get), MILITARY_CALLS.with(Cell::get), STRAIT_CALLS.with(Cell::get)), (1, 1, 1));

        // Denied entry short-circuits before checking adjacency or straits.
        ENTER_ALLOWED.with(|c| c.set(false));
        reset();
        assert!(!can_step(session, args::CanStep { army: ArmyId(11), from: ProvinceId(1), to: ProvinceId(4) }).unwrap());
        assert_eq!((FIND_CALLS.with(Cell::get), MILITARY_CALLS.with(Cell::get), STRAIT_CALLS.with(Cell::get)), (1, 0, 0));

        // Non-neighbor with entry allowed returns NotFound without touching military_tag/straits.
        ENTER_ALLOWED.with(|c| c.set(true));
        reset();
        let err = can_step(session, args::CanStep { army: ArmyId(11), from: ProvinceId(1), to: ProvinceId(4) }).unwrap_err();
        assert_eq!(err.status, Status::NotFound);
        assert_eq!((FIND_CALLS.with(Cell::get), MILITARY_CALLS.with(Cell::get), STRAIT_CALLS.with(Cell::get)), (1, 0, 0));

        // Non-land unit (fleet) and out-of-range provinces are refused cleanly.
        let err = can_step(session, args::CanStep { army: ArmyId(12), from: ProvinceId(1), to: ProvinceId(2) }).unwrap_err();
        assert_eq!(err.status, Status::InvalidArgument);
        let err = can_step(session, args::CanStep { army: ArmyId(11), from: ProvinceId(1), to: ProvinceId(99) }).unwrap_err();
        assert_eq!(err.status, Status::NotFound);
        let err = can_step(session, args::CanStep { army: ArmyId(11), from: ProvinceId(99), to: ProvinceId(2) }).unwrap_err();
        assert_eq!(err.status, Status::NotFound);
    }

    #[test]
    fn an_army_with_followers_is_orderable_while_an_attached_follower_is_blocked() {
        let some = units(2, false);
        let m = some.session.m;
        let leader = UNITS.with(|u| u.borrow().iter().find(|(id, _)| *id == 11).unwrap().1);
        let follower_node = Object::new(list::NODE_SIZE);
        // Mark army 11 as having attached followers: it must not report blocked and remains orderable.
        m.write(leader + Unit::FOLLOWERS, &(follower_node.at() as u64).to_le_bytes()).unwrap();
        let shown_leader = get(some.session, args::Get { army: ArmyId(11) }).unwrap();
        assert!(shown_leader.blocked.is_empty(), "{:?}", shown_leader.blocked);
        stop(some.session, args::Stop { army: ArmyId(11) }).unwrap();
        move_to(some.session, ordered(11, 1)).unwrap();

        // Mark army 11 as attached to another army: reports attached_to + deprecated Blocked::Attached and refuses move/stop.
        let target_unit = Object::new(0x40).u64(Unit::ID, 77);
        m.write(leader + Unit::FOLLOWERS, &0u64.to_le_bytes()).unwrap();
        m.write(leader + Unit::ATTACHED_TO, &(target_unit.at() as u64).to_le_bytes()).unwrap();
        let shown_attached = get(some.session, args::Get { army: ArmyId(11) }).unwrap();
        assert_eq!(shown_attached.attached_to, Some(ArmyId(77)));
        assert_eq!(shown_attached.blocked, [Blocked::Attached]);
        assert_eq!(refused(stop(some.session, args::Stop { army: ArmyId(11) })), (Status::Rejected, "army is attached to another army".into()));
        assert_eq!(refused(move_to(some.session, ordered(11, 2))), (Status::Rejected, "army is attached to another army".into()));
    }

    #[test]
    fn an_exiled_land_army_reports_exiled_and_remains_orderable() {
        let some = units(2, false);
        let m = some.session.m;
        let army_addr = UNITS.with(|u| u.borrow().iter().find(|(id, _)| *id == 11).unwrap().1);
        let fleet_addr = UNITS.with(|u| u.borrow().iter().find(|(id, _)| *id == 12).unwrap().1);
        // Mark both the army and the fleet with Unit::EXILED = 1.
        m.write(army_addr + Unit::EXILED, &[1]).unwrap();
        m.write(fleet_addr + Unit::EXILED, &[1]).unwrap();

        let shown_army = get(some.session, args::Get { army: ArmyId(11) }).unwrap();
        assert!(shown_army.exiled);
        assert!(shown_army.blocked.is_empty(), "{:?}", shown_army.blocked);
        stop(some.session, args::Stop { army: ArmyId(11) }).unwrap();
        move_to(some.session, ordered(11, 1)).unwrap();

        // Fleets never report exiled.
        let shown_fleet = get(some.session, args::Get { army: ArmyId(12) }).unwrap();
        assert!(!shown_fleet.exiled);
    }

    #[test]
    fn a_besieging_army_is_orderable_unless_assaulting_a_fort() {
        use eu4_harmony_core_native::objects::Siege;

        let some = units(2, false);
        let m = some.session.m;
        let army_addr = UNITS.with(|u| u.borrow().iter().find(|(id, _)| *id == 11).unwrap().1);
        let siege = Object::new(0x80);
        m.write(army_addr + Unit::SIEGE, &(siege.at() as u64).to_le_bytes()).unwrap();

        // Ordinary siege (`assault == 0`): reports sieging=true, not blocked, and remains orderable.
        let shown_sieging = get(some.session, args::Get { army: ArmyId(11) }).unwrap();
        assert!(shown_sieging.sieging);
        assert!(shown_sieging.blocked.is_empty(), "{:?}", shown_sieging.blocked);
        stop(some.session, args::Stop { army: ArmyId(11) }).unwrap();
        move_to(some.session, ordered(11, 1)).unwrap();

        // Active assault (`assault == 1`): reports sieging=true, assaulting=true, Blocked::Assaulting, and refuses move/stop.
        m.write(siege.at() + Siege::ASSAULT, &[1]).unwrap();
        let shown_assaulting = get(some.session, args::Get { army: ArmyId(11) }).unwrap();
        assert!(shown_assaulting.sieging && shown_assaulting.assaulting);
        assert_eq!(shown_assaulting.blocked, [Blocked::Assaulting]);
        assert_eq!(refused(stop(some.session, args::Stop { army: ArmyId(11) })), (Status::Rejected, "army is assaulting a fort".into()));
        assert_eq!(refused(move_to(some.session, ordered(11, 2))), (Status::Rejected, "army is assaulting a fort".into()));
    }

    #[test]
    fn travel_time_is_zero_at_home_and_only_for_own_land_armies() {
        extern "C" fn same_province(_: usize, _: usize, origin: usize, goal: usize, _: usize, _: usize, _: usize, _: usize) -> usize {
            usize::from(origin == goal)
        }
        let some = units(2, false);
        some._image.function(orders::ROUTE_QUERY.rva(), same_province as *const ());
        let estimate = |id| travel_time(some.session, args::TravelTime { army: ArmyId(id), province: ProvinceId(1) });
        assert_eq!(estimate(11).unwrap(), remote::MarchEstimate { days: 0, arrival_date: eu4_harmony_remote::Date(some.session.ctx.date), route: vec![] });
        assert!(estimate(12).is_err());
        assert!(estimate(21).is_err());
    }

    #[test]
    fn march_through_a_sea_zone_is_unavailable() {
        use eu4_harmony_core_native::objects::ProvinceGeometry;
        let some = units(2, false);
        let memory = some.session.m;
        let geometry = memory.ptr(some._provinces.province(2) + Province::GEOMETRY).unwrap();
        memory.write(geometry + ProvinceGeometry::TERRAIN, &[0]).unwrap();
        let ctx = some.session.ctx;
        let unit = army::own_land(memory, &ctx, 11).unwrap();
        let result = with_state(|state| orders::march_days(memory, &ctx, &mut state.geography, unit, &[2, 1]));
        assert_eq!(refused(result.map(drop)), (Status::Unavailable, "travel time requires an overland route".into()));
    }

    #[test]
    fn movement_locked_army_refuses_stop_and_routes_after_locked_first_step() {
        let some = units(2, false);
        let m = some.session.m;
        let army_addr = UNITS.with(|u| u.borrow().iter().find(|(id, _)| *id == 11).unwrap().1);
        m.write(army_addr + Unit::MOVEMENT_LOCKED, &[1]).unwrap();

        // Locked without a route is rejected defensively on both stop and move.
        assert_eq!(refused(stop(some.session, args::Stop { army: ArmyId(11) })), (Status::Rejected, "army movement is locked".into()));
        assert_eq!(refused(move_to(some.session, ordered(11, 2))), (Status::Rejected, "army movement is locked without a route".into()));

        // Locked with first step = 2: route_to(2) keeps [2] without calling the native query.
        let step_node = Object::new(list::NODE_SIZE).u32(list::ITEM, 2);
        m.write(army_addr + Unit::PATH + list::HEAD, &(step_node.at() as u64).to_le_bytes()).unwrap();
        m.write(army_addr + Unit::PATH + list::TAIL, &(step_node.at() as u64).to_le_bytes()).unwrap();
        m.write(army_addr + Unit::PATH + list::COUNT, &1i32.to_le_bytes()).unwrap();

        let shown_locked = get(some.session, args::Get { army: ArmyId(11) }).unwrap();
        assert!(shown_locked.movement_locked);
        assert_eq!(shown_locked.blocked, [Blocked::MovementLocked]);
        assert_eq!(find_route(some.session, args::RouteTo { army: ArmyId(11), province: ProvinceId(2) }).unwrap(), [2]);
        assert_eq!(refused(stop(some.session, args::Stop { army: ArmyId(11) })), (Status::Rejected, "army movement is locked".into()));

        // Locked with first step = 2 querying back to origin (1) queries from province 2 with read_route = 1 and prepends 2.
        use eu4_harmony_core_native::objects::RouteOptions;
        use std::cell::Cell;
        thread_local! {
            static LAST_QUERY: Cell<(usize, usize, u8)> = const { Cell::new((0, 0, 0)) };
            static FREED_NODE: Cell<usize> = const { Cell::new(0) };
            static NEXT_GOAL_ID: Cell<u32> = const { Cell::new(1) };
        }
        extern "C" fn fake_route_query(
            _: usize,
            _: usize,
            origin: usize,
            goal: usize,
            out_list: usize,
            opts: usize,
            _: usize,
            _: usize,
        ) -> usize {
            let read_route = unsafe { *((opts + RouteOptions::READ_ROUTE) as *const u8) };
            LAST_QUERY.with(|c| c.set((origin, goal, read_route)));
            let goal_id = NEXT_GOAL_ID.with(Cell::get) as u64;
            if goal_id == 0 {
                return 0;
            }
            let node = Box::into_raw(Box::new([goal_id, 0, 0, 0])) as usize;
            unsafe {
                *(out_list as *mut usize) = node;
                *((out_list + list::TAIL) as *mut usize) = node;
                *((out_list + list::COUNT) as *mut i32) = 1;
            }
            1
        }
        extern "C" fn fake_delete(ptr: usize, _: usize) {
            FREED_NODE.with(|c| c.set(ptr));
            unsafe { drop(Box::from_raw(ptr as *mut [u64; 4])) };
        }
        some._image.function(orders::ROUTE_QUERY.rva(), fake_route_query as *const ());
        some._image.function(eu4_harmony_core_native::game_heap::DELETE.rva(), fake_delete as *const ());
        NEXT_GOAL_ID.with(|c| c.set(1));
        let route = find_route(some.session, args::RouteTo { army: ArmyId(11), province: ProvinceId(1) }).unwrap();
        assert_eq!(route, [2, 1]);
        assert_eq!(LAST_QUERY.with(Cell::get), (some._provinces.province(2), some._provinces.province(1), 1));
        assert_ne!(FREED_NODE.with(Cell::get), 0);

        extern "C" fn remaining(_: usize, output: *mut i32, _: usize) -> usize {
            unsafe { *output = 1250 };
            output as usize
        }
        extern "C" fn full(_: usize, output: *mut i32, destination: usize, origin: usize) -> usize {
            LAST_QUERY.with(|query| query.set((origin, destination, 0)));
            unsafe { *output = 2500 };
            output as usize
        }
        some._image.function(orders::FIRST_LEG.rva(), remaining as *const ());
        some._image.function(orders::NEXT_LEG.rva(), full as *const ());
        let estimate = travel_time(some.session, args::TravelTime { army: ArmyId(11), province: ProvinceId(1) }).unwrap();
        assert_eq!(estimate.route, [ProvinceId(2), ProvinceId(1)]);
        assert_eq!(estimate.days, 4);
        assert_eq!(estimate.arrival_date, eu4_harmony_remote::Date(some.session.ctx.date).days_later(4).unwrap());
        assert_eq!(LAST_QUERY.with(Cell::get), (some._provinces.province(2), some._provinces.province(1), 0));

        let march = |goal| travel_time(some.session, args::TravelTime { army: ArmyId(11), province: ProvinceId(goal) });
        NEXT_GOAL_ID.set(0);
        assert_eq!(refused(march(1).map(drop)), (Status::NotFound, "no route to 1".into()));

        extern "C" fn nearly_there(_: usize, output: *mut i32, _: usize) -> usize {
            unsafe { *output = 0 };
            output as usize
        }
        extern "C" fn stopped(_: usize, output: *mut i32, _: usize, _: usize) -> usize {
            unsafe { *output = -1 };
            output as usize
        }
        some._image.function(orders::FIRST_LEG.rva(), nearly_there as *const ());
        assert_eq!(march(2).unwrap().days, 1);
        assert_eq!(LAST_QUERY.get(), (some._provinces.province(1), some._provinces.province(2), 0));
        NEXT_GOAL_ID.set(1);
        assert_eq!(march(1).unwrap().days, 3);
        assert_eq!(LAST_QUERY.get(), (some._provinces.province(2), some._provinces.province(1), 0));
        some._image.function(orders::NEXT_LEG.rva(), stopped as *const ());
        assert_eq!(refused(march(2).map(drop)), (Status::Unavailable, "march duration unavailable".into()));
        some._image.function(orders::FIRST_LEG.rva(), remaining as *const ());
        assert_eq!(refused(march(1).map(drop)), (Status::Unavailable, "march duration unavailable".into()));

        // Stationary fleet carrying a locked army is not treated as movement-locked for fleet route continuation.
        let fleet_addr = UNITS.with(|u| u.borrow().iter().find(|(id, _)| *id == 12).unwrap().1);
        let aboard_node = Object::new(list::NODE_SIZE).u64(list::ITEM, army_addr as u64);
        m.write(army_addr + Unit::FLEET, &(fleet_addr as u64).to_le_bytes()).unwrap();
        assert_eq!(refused(march(2).map(drop)), (Status::Unavailable, "travel time requires an army on land".into()));
        m.write(fleet_addr + Unit::ABOARD + list::HEAD, &(aboard_node.at() as u64).to_le_bytes()).unwrap();
        m.write(fleet_addr + Unit::ABOARD + list::COUNT, &1i32.to_le_bytes()).unwrap();
        let shown_fleet = get(some.session, args::Get { army: ArmyId(12) }).unwrap();
        assert!(shown_fleet.movement_locked);
        assert!(shown_fleet.blocked.is_empty(), "deprecated blocked stays empty on fleets");
        NEXT_GOAL_ID.with(|c| c.set(2));
        assert_eq!(find_route(some.session, args::RouteTo { army: ArmyId(12), province: ProvinceId(2) }).unwrap(), [2]);
        assert_eq!(LAST_QUERY.with(Cell::get), (some._provinces.province(1), some._provinces.province(2), 0));
    }

    #[test]
    fn in_province_visibility_keeps_map_states_and_masks_private_states_in_player_view() {
        use crate::game::View;
        use eu4_harmony_core_native::objects::Siege;

        extern "C" fn fake_drill_kind(_: usize) -> usize {
            15
        }

        let some = units(2, false);
        let m = some.session.m;
        let theirs_addr = UNITS.with(|u| u.borrow().iter().find(|(id, _)| *id == 21).unwrap().1);
        let siege = Object::new(0x80).u8(Siege::ASSAULT, 1);
        let target_unit = Object::new(0x40).u64(Unit::ID, 88);
        let mission_vt = Object::new(Unit::MISSION_KIND_SLOT + 8).u64(Unit::MISSION_KIND_SLOT, fake_drill_kind as *const () as u64);
        let mission_obj = Object::new(0x10).u64(0, mission_vt.at() as u64);
        m.write(theirs_addr + Unit::EXILED, &[1]).unwrap();
        m.write(theirs_addr + Unit::SIEGE, &(siege.at() as u64).to_le_bytes()).unwrap();
        m.write(theirs_addr + Unit::MOVEMENT_LOCKED, &[1]).unwrap();
        m.write(theirs_addr + Unit::ATTACHED_TO, &(target_unit.at() as u64).to_le_bytes()).unwrap();
        m.write(theirs_addr + Unit::TASK, &(mission_obj.at() as u64).to_le_bytes()).unwrap();

        // Register Byzantium's country entry and attach its army to province 2's unit list.
        let byz_country = Object::country(byz(), Country::UNITS + 8);
        let tur_country = Object::country(tur(), Country::UNITS + 8);
        let countries = Object::countries(&[&tur_country, &byz_country]);
        let prov2_node = Object::new(list::NODE_SIZE).u64(list::ITEM, theirs_addr as u64);
        some._provinces.u64(2, Province::UNITS, prov2_node.at() as u64);
        let full_session = buffers::session(m, some._provinces.world(), tur(), tur_country.at(), countries.at(), Caller::Remote(As::Player));
        let player_session = full_session.with_view(View::Player);

        // Full view (`army.at`) sees every state on another country's army.
        let full_armies = in_province(full_session, args::At { province: ProvinceId(2) }).unwrap();
        assert_eq!(full_armies.len(), 1);
        assert!(full_armies[0].exiled && full_armies[0].sieging && full_armies[0].assaulting && full_armies[0].movement_locked);
        assert_eq!(full_armies[0].attached_to, Some(ArmyId(88)));
        assert_eq!(full_armies[0].mission, Some(remote::UnitMission::Drill));
        assert_eq!(full_armies[0].blocked, [Blocked::Assaulting, Blocked::MovementLocked, Blocked::Attached]);

        // Player view keeps map-visible states (exiled, sieging, assaulting) and masks private ones.
        let specials = crate::game::special_countries(m).unwrap();
        let raw = army::record(m, &specials, Unit::from_addr(theirs_addr).unwrap()).unwrap();
        let masked = shown(&visible_state(player_session, raw), Detail::default(), Vec::new(), RouteSource::None);
        assert!(masked.exiled && masked.sieging && masked.assaulting);
        assert!(!masked.movement_locked && masked.attached_to.is_none() && masked.mission.is_none());
        assert_eq!(masked.blocked, [Blocked::Assaulting]);

        // Player view keeps all states for the player's own army.
        let own_raw = Army { owner: tur(), ..raw };
        let own_shown = shown(&visible_state(player_session, own_raw), Detail::default(), Vec::new(), RouteSource::None);
        assert!(own_shown.exiled && own_shown.sieging && own_shown.assaulting && own_shown.movement_locked);
        assert_eq!(own_shown.attached_to, Some(ArmyId(88)));
        assert_eq!(own_shown.mission, Some(remote::UnitMission::Drill));
        assert_eq!(own_shown.blocked, [Blocked::Assaulting, Blocked::MovementLocked, Blocked::Attached]);
    }
}
