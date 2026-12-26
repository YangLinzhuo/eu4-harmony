//! Observe setters at entry and return. Only the value for the object being
//! changed lives across the call. Never run script inside a game setter.
mod combat;
mod diplomacy;
mod economy;
mod local;
pub(crate) mod modifiers;
mod opinions;
mod outcomes;
mod people;
pub(crate) mod wars;
use crate::{
    catalogue::{Action::*, Source},
    monitor::{self, Event},
};
use eu4_harmony_core_native::objects::World;
use eu4_harmony_core_native::{containers, objects::IdeaGroup};
use eu4_harmony_core_native::{
    hooks::Call,
    memory::Memory,
    objects::{campaign::classes, Unit},
    points::Point,
};
use eu4_harmony_core_world::{Country, Province, Tag};
use std::collections::BTreeMap;

// Rebel armies and occupied provinces carry the special country's tag.
// The tag kind used by rebel factions does not identify that country.
fn is_rebel(tag: Tag) -> bool {
    tag.valid() && tag.letters() == *b"REB"
}

fn province_id(id: i32) -> Option<u32> {
    u32::try_from(id).ok().filter(|&id| id != 0)
}

trait Watch: Sized {
    const SOURCE: Source;
    fn read(m: &Memory, address: usize) -> Option<Self>;
    fn report(self, now: Self, emit: impl FnMut(Event));
}

fn before<T: Watch>(call: &mut Call) {
    if monitor::watches(T::SOURCE) {
        if let Some(old) = T::read(&call.memory(), call.arg(0)) {
            call.set_state(Box::into_raw(Box::new(old)) as usize);
        }
    }
}

fn after<T: Watch>(call: &mut Call) {
    let state = call.state() as *mut T;
    if state.is_null() {
        return;
    }
    call.set_state(0);
    // Each registration pairs before and after for the same T. Reclaim
    // the call-local value even if the game exits through an exception.
    let old = unsafe { *Box::from_raw(state) };
    if call.result().is_some() {
        if let Some(now) = T::read(&call.memory(), call.arg(0)) {
            old.report(now, monitor::observe);
        }
    }
}

struct Stability {
    member: Tag,
    value: i32,
}
impl Watch for Stability {
    const SOURCE: Source = Source::Stability;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let c = Country::from_addr(address)?;
        Some(Self { member: c.tag(m).ok()?, value: c.stability(m).ok()? })
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        if self.value != now.value {
            emit(Event::country(if now.value > self.value { StabilityIncreased } else { StabilityDecreased }, self.member));
        }
    }
}

struct School {
    member: Tag,
    school: usize,
}
impl Watch for School {
    const SOURCE: Source = Source::School;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let c = Country::from_addr(address)?;
        Some(Self { member: c.tag(m).ok()?, school: c.school(m).ok()? })
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        if self.school != now.school {
            emit(Event::country(ReligiousSchoolChanged, self.member));
        }
    }
}

// The preferred target and its reverse list track AI preferences even
// after a member leaves. Only the member's coalition target counts.
const COALITION_TARGET: usize = 0x18f8;
struct Coalition {
    member: Tag,
    target: Option<Tag>,
}
impl Watch for Coalition {
    const SOURCE: Source = Source::Coalition;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let c = Country::from_addr(address)?;
        let t = Tag(m.u64(c.addr() + COALITION_TARGET).ok()?);
        Some(Self { member: c.tag(m).ok()?, target: t.normal().then_some(t) })
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        if self.target != now.target {
            if let Some(t) = self.target {
                emit(Event::country(CoalitionLeft, self.member).from(t));
            }
            if let Some(t) = now.target {
                emit(Event::country(CoalitionJoined, self.member).from(t));
            }
        }
    }
}

struct Command {
    owner: Tag,
    leader: Option<u32>,
}
impl Watch for Command {
    const SOURCE: Source = Source::Leadership;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let u = Unit::from_addr(address)?;
        // The shared null leader has no back-reference to this unit.
        let leader = match u.leader(m).ok()? {
            Some(l) if l.unit(m).ok()? == Some(u) => Some(l.number(m).ok()?),
            _ => None,
        };
        Some(Self { owner: u.owner(m).ok()?, leader })
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        if self.leader != now.leader {
            if self.leader.is_some() {
                emit(Event::country(LeaderUnassigned, self.owner));
            }
            if now.leader.is_some() {
                emit(Event::country(LeaderAssigned, now.owner));
            }
        }
    }
}

struct Exile {
    owner: Tag,
    exiled: bool,
}
impl Watch for Exile {
    const SOURCE: Source = Source::Exile;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let u = Unit::from_addr(address)?;
        if u.vtable(m).ok()? != m.at(classes::ARMY) {
            return None;
        }
        Some(Self { owner: u.owner(m).ok()?, exiled: u.exiled(m).ok()? })
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        if self.exiled != now.exiled {
            emit(Event::country(if now.exiled { ArmyExiled } else { ArmyReturnedFromExile }, now.owner));
        }
    }
}

struct Movement {
    owner: Tag,
    province: u32,
    route: bool,
}
impl Watch for Movement {
    const SOURCE: Source = Source::Movement;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let u = Unit::from_addr(address)?;
        if u.vtable(m).ok()? != m.at(classes::ARMY) {
            return None;
        }
        let province = u.location(m).ok()??.id(m).ok()?;
        if province <= 0 {
            return None;
        }
        Some(Self { owner: u.owner(m).ok()?, province: province as u32, route: u.path().count(m).ok()? > 0 })
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        if self.province != now.province {
            emit(Event::province(ArmyLeaveProvince, self.province).from(self.owner));
            emit(Event::province(ArmyEnterProvince, now.province).from(now.owner));
            if !now.route {
                emit(Event::province(ArmyArrived, now.province).from(now.owner));
            }
        }
    }
}

struct IdeaBook {
    owner: Tag,
    ideas: BTreeMap<u32, Ideas>,
}
struct Ideas {
    count: i32,
    total: i32,
}
impl Watch for IdeaBook {
    const SOURCE: Source = Source::Ideas;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let c = Country::from_addr(address)?;
        let mut s = Self { owner: c.tag(m).ok()?, ideas: BTreeMap::new() };
        for entry in c.idea_groups().read(m, containers::MOST).ok()? {
            let Some(g) = entry.group(m).ok()? else { continue };
            if g.free(m).ok()? {
                continue;
            }
            let total = containers::pointers(m, g.addr() + IdeaGroup::IDEAS, containers::MOST).ok()?.len() as i32;
            s.ideas.insert(g.token(m).ok()?, Ideas { count: entry.count(m).ok()?, total });
        }

        Some(s)
    }
    fn report(self, n: Self, mut send: impl FnMut(Event)) {
        let mut emit = |a| send(Event::country(a, n.owner));
        for (id, group) in &n.ideas {
            let old = self.ideas.get(id);
            if old.is_none() {
                emit(IdeaGroupSelected);
            }
            let before = old.map_or(0, |g| g.count);
            for _ in before.max(0)..group.count.min(group.total) {
                emit(IdeaTaken);
            }
            if before < group.total && group.count == group.total {
                emit(IdeaGroupCompleted);
            }
        }
        for id in self.ideas.keys() {
            if !n.ideas.contains_key(id) {
                emit(IdeaGroupAbandoned);
            }
        }
    }
}

struct Disasters {
    owner: Tag,
    active: Vec<usize>,
}
const ACTIVE_DISASTERS: usize = 0xc98;
impl Watch for Disasters {
    const SOURCE: Source = Source::Disasters;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let c = Country::from_addr(address)?;
        Some(Self { owner: c.tag(m).ok()?, active: containers::pointers(m, c.addr() + ACTIVE_DISASTERS, containers::MOST).ok()? })
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        for (before, after, action) in [(&self.active, &now.active, DisasterStarted), (&now.active, &self.active, DisasterEnded)] {
            for item in after {
                if !before.contains(item) {
                    emit(Event::country(action, now.owner));
                }
            }
        }
    }
}

#[derive(PartialEq, Eq)]
struct Agenda {
    id: usize,
    expires: i32,
}
struct Diet {
    owner: Tag,
    agenda: Option<Agenda>,
}
impl Watch for Diet {
    const SOURCE: Source = Source::Agenda;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let c = Country::from_addr(address)?;
        let agenda = m.ptr(c.addr() + Country::ACTIVE_AGENDA).ok()?;
        let agenda = if agenda == 0 { None } else { Some(Agenda { id: m.ptr(agenda).ok()?, expires: m.i32(agenda + Country::AGENDA_EXPIRES).ok()? }) };
        Some(Self { owner: c.tag(m).ok()?, agenda })
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        if self.agenda != now.agenda && now.agenda.is_some() {
            emit(Event::country(EstateAgendaStarted, now.owner));
        }
    }
}

// The resolver selects a different effect for invalidation. Select
// the outcome here, before running effects that can change the agenda.
const FAILING_EFFECT: usize = 0x300;
const COMPLETED_EFFECT: usize = 0x338;

fn resolved(address: usize, outcome: crate::catalogue::Action) {
    if monitor::watches(Source::Agenda) {
        let m = eu4_harmony_core_native::memory::hooked_memory();
        if let Some(owner) = Country::from_addr(address).and_then(|c| c.tag(&m).ok()) {
            monitor::observe(Event::country(outcome, owner));
        }
    }
}

eu4_harmony_core_native::mid_hook! {
    FAILED(ctx) -> Done = 0x2f0bb7 => {
        ctx.rcx = ctx.r12 + FAILING_EFFECT;
        resolved(ctx.r14, EstateAgendaFailed);
        Exit::Done
    }
}
eu4_harmony_core_native::mid_hook! {
    COMPLETED(ctx) -> Done = 0x2f0dcd => {
        ctx.rcx = ctx.r12 + COMPLETED_EFFECT;
        resolved(ctx.r14, EstateAgendaCompleted);
        Exit::Done
    }
}

// The daily resolver and the diet event pass the address of the owning
// slot, unlike the country's command methods. Save loading uses the same
// assignment helper with subscriptions disabled.
struct AgendaSlot(Diet);
impl Watch for AgendaSlot {
    const SOURCE: Source = Source::Agenda;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        Diet::read(m, address.checked_sub(Country::ACTIVE_AGENDA)?).map(Self)
    }
    fn report(self, now: Self, emit: impl FnMut(Event)) {
        self.0.report(now.0, emit);
    }
}

struct Loot {
    id: u32,
    remaining: i32,
}
const REMAINING_LOOT: usize = 0x8c8;
impl Watch for Loot {
    const SOURCE: Source = Source::Loot;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        Some(Self { id: province_id(Province::from_addr(address)?.id(m).ok()?)?, remaining: m.i32(address + REMAINING_LOOT).ok()? })
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        if now.remaining < self.remaining {
            emit(Event::province(ProvinceLooted, self.id));
        }
    }
}

// Both removal implementations can mark a node instead of freeing it
// while the list is in use. Treat the first mark as the logical removal.
const RIVAL_REMOVED: usize = 0x30;

fn active_rival(m: &Memory, node: usize) -> eu4_harmony_core_base::Result<Option<Tag>> {
    if m.u8(node + RIVAL_REMOVED)? != 0 {
        return Ok(None);
    }
    let t = Tag(m.u64(node + Country::RIVAL_TAG)?);
    Ok(t.normal().then_some(t))
}

struct Rivals {
    owner: Tag,
    targets: Vec<Tag>,
}
impl Watch for Rivals {
    const SOURCE: Source = Source::Relations;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let c = Country::from_addr(address)?;
        let mut targets = Vec::new();
        for node in containers::chain(m, c.rivals(m).ok()?, Country::RIVAL_NEXT, containers::MOST).ok()? {
            if let Some(target) = active_rival(m, node).ok()? {
                targets.push(target);
            }
        }
        Some(Self { owner: c.tag(m).ok()?, targets })
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        for (before, after, action) in [(&self.targets, &now.targets, RivalSet), (&now.targets, &self.targets, RivalRemoved)] {
            for &target in after {
                if !before.contains(&target) {
                    emit(Event::country(action, now.owner).from(target));
                }
            }
        }
    }
}
struct Fort {
    id: u32,
    mothballed: bool,
}
impl Watch for Fort {
    const SOURCE: Source = Source::Fort;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let p = Province::from_addr(address)?;
        let mothballed = p.is_mothballed(m).ok()?;
        if !mothballed && p.fort_level(m).ok()? <= 0 {
            return None;
        }
        Some(Self { id: province_id(p.id(m).ok()?)?, mothballed })
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        if self.mothballed != now.mothballed {
            emit(Event::province(if now.mothballed { FortMothballed } else { FortActivated }, self.id));
        }
    }
}

struct Control {
    id: u32,
    owner: Tag,
    controller: Tag,
}
impl Watch for Control {
    const SOURCE: Source = Source::Control;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let p = Province::from_addr(address)?;
        Some(Self { id: province_id(p.id(m).ok()?)?, owner: p.owner(m).ok()?, controller: p.controller(m).ok()? })
    }
    fn report(self, n: Self, mut emit: impl FnMut(Event)) {
        if self.controller == n.controller {
            return;
        }
        let mut control = |a| {
            let event = Event::province(a, self.id).from(self.controller);
            emit(if matches!(a, ProvinceOccupied | ProvinceLiberated | OccupationTransferred) { event.while_owned_by(self.owner) } else { event });
        };
        control(ProvinceControllerChanged);
        if is_rebel(n.controller) {
            control(RebelsOccupyProvince);
        } else if self.owner == n.owner && n.owner.normal() {
            if n.controller == n.owner {
                control(ProvinceLiberated);
            } else if n.controller.normal() {
                if self.controller == self.owner {
                    control(ProvinceOccupied);
                } else if self.controller.normal() && !is_rebel(self.controller) {
                    control(OccupationTransferred);
                }
            }
        }
    }
}

eu4_harmony_core_native::mid_hook! {
    PRUNE_RIVAL(ctx) -> Done = 0x36ca3d => {
        // The invalidity check succeeded. Both unlink and delayed removal
        // follow these moves. Keep the next link for the game's loop.
        ctx.rcx = ctx.rbx;
        ctx.rbx = ctx.rdx;
        if monitor::watches(Source::Relations) && ctx.rcx != 0 {
            let m = eu4_harmony_core_native::memory::hooked_memory();
            let owner = Country::from_addr(ctx.rdi).and_then(|c| c.tag(&m).ok());
            if let (Some(owner), Ok(Some(target))) = (owner, active_rival(&m, ctx.rcx)) {
                monitor::observe(Event::country(RivalRemoved, owner).from(target));
            }
        }
        Exit::Done
    }
}

fn setter<T: Watch>(rva: usize, bytes: &'static str, name: &'static str, args: u32) -> Point {
    Point::observe(rva, bytes, name, args, Some(before::<T>), Some(after::<T>))
}

pub(super) fn points() -> Vec<Point> {
    let mut points = vec![
        Point::keep(0x2ddf7cusize, "49 8d 8f f8 18 00 00 e8 38 a6 db ff", "country writer checks the coalition target").uses(&[COALITION_TARGET]),
        setter::<IdeaBook>(0x32e6a0, "48 89 5c 24 10 48 89 74 24 18 55 57 41 54 41 56", "select idea group", 4),
        setter::<IdeaBook>(0x32f060, "48 89 5c 24 10 48 89 74 24 18 48 89 7c 24 20 55", "abandon idea group", 2),
        setter::<IdeaBook>(0x331b90, "48 89 5c 24 08 48 89 74 24 18 48 89 7c 24 20 55", "take an idea", 4),
        Point::keep(0x2dfc73usize, "49 8d 8f 98 0c 00 00 e8 91 a3 db ff", "country active disasters").uses(&[ACTIVE_DISASTERS]),
        setter::<Disasters>(0x3e0ab0, "48 89 5c 24 18 48 89 6c 24 20 48 89 54 24 10 56", "start a disaster", 3),
        setter::<Disasters>(0x3e1510, "4c 8b dc 49 89 5b 10 49 89 73 18 57 48 83 ec 60", "end a disaster", 2),
        setter::<Disasters>(0x3e15d0, "48 89 5c 24 10 48 89 74 24 18 48 89 7c 24 20 55", "clear active disasters", 1),
        setter::<AgendaSlot>(0x416a90, "48 89 5c 24 08 48 89 74 24 10 57 48 83 ec 20", "install an estate agenda from script", 2),
        Point::mid_hook(0x2f0bafusize, "49 8d 8c 24 00 03 00 00", "apply agenda failure", &FAILED).uses(&[FAILING_EFFECT]),
        Point::mid_hook(0x2f0dc5usize, "49 8d 8c 24 38 03 00 00", "apply agenda completion", &COMPLETED).uses(&[COMPLETED_EFFECT]),
        setter::<Diet>(0x40ec70, "48 89 5c 24 08 48 89 74 24 10 48 89 7c 24 18 55", "start an estate agenda", 4),
        Point::keep(0x9fce3busize, "4c 63 87 c8 08 00 00", "remaining provincial loot").uses(&[REMAINING_LOOT]),
        setter::<Loot>(0x9fce10, "48 89 5c 24 10 48 89 6c 24 18 48 89 74 24 20 57", "loot a province", 3),
        Point::keep(0x3d23c2usize, "c6 42 30 00", "initialize a rival node").uses(&[RIVAL_REMOVED]),
        Point::keep(0x41998dusize, "c6 42 30 01", "mark a rival for deferred removal").uses(&[RIVAL_REMOVED]),
        Point::keep(0x36ca4busize, "c6 41 30 01", "mark an invalid rival for deferred removal").uses(&[RIVAL_REMOVED]),
        Point::mid_hook(0x36ca37usize, "48 8b cb 48 8b da", "prune an invalid rival", &PRUNE_RIVAL),
        Point::keep(0x36ca20usize, "48 8b 53 10", "rival node tag").uses(&[Country::RIVAL_TAG]),
        setter::<Rivals>(0x3d2320, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18", "add rival", 3),
        setter::<Rivals>(0x3d25a0, "40 53 56 41 56 48 83 ec 40", "remove rival", 4),
        setter::<Command>(0xd405b0, "48 89 5c 24 18 48 89 74 24 20 57 48 83 ec 50", "set unit leader", 2),
        // Movement can clear exile with a word store covering two flags.
        setter::<Exile>(0xd4bbf0, "48 89 5c 24 10 57 48 83 ec 20", "clear exile after movement", 1),
        setter::<Exile>(0xd4bab0, "48 89 5c 24 10 48 89 74 24 18 57 48 83 ec 20", "set army exile", 2),
        setter::<Movement>(0xd3fd30, "48 89 5c 24 10 55 56 57 41 54 41 55 41 56 41 57", "move unit to province", 3),
        setter::<Stability>(0x337a40, "48 89 5c 24 10 44 89 44 24 18 55 56 57", "change stability", 3),
        setter::<Stability>(0x337b80, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57", "set stability", 2),
        setter::<School>(0x36e3d0, "48 89 5c 24 10 48 89 74 24 18 57 48 83 ec 30", "set religious school", 2),
        setter::<Coalition>(0x373880, "48 89 5c 24 18 57 48 83 ec 20", "set coalition target", 2),
        setter::<Control>(0xa015c0, "44 88 4c 24 20 4c 89 44 24 18 48 89 54 24 10", "change province controller", 5),
        setter::<Control>(0xa24110, "48 89 74 24 10 57 48 83 ec 20", "assign province controller", 2),
        setter::<Fort>(0xa0fcc0, "40 53 48 83 ec 20 0f b6 81 f4 08 00 00", "set fort activity", 2),
    ];
    points.extend(combat::points());
    points.extend(economy::points());
    points.extend(opinions::points());
    points.extend(wars::points());
    points.extend(people::points());
    points.extend(diplomacy::points());
    points.extend(outcomes::points());
    points.extend(local::points());
    points.extend(modifiers::points());
    points
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_positive_ids_form_province_scopes() {
        assert_eq!(province_id(-1), None);
        assert_eq!(province_id(0), None);
        assert_eq!(province_id(1), Some(1));
    }

    #[test]
    fn removing_or_replacing_an_agenda_does_not_decide_its_outcome() {
        let active = |id| Diet { owner: Tag(1), agenda: Some(Agenda { id, expires: 42 }) };
        let mut events = Vec::new();
        active(1).report(active(2), |e| events.push(e.action));
        active(2).report(Diet { owner: Tag(1), agenda: None }, |e| events.push(e.action));
        assert_eq!(events, [EstateAgendaStarted]);
    }

    #[test]
    fn loot_counts_each_debit_and_ignores_empty_requests_and_recovery() {
        let loot = |remaining| Loot { id: 149, remaining };
        let mut events = Vec::new();
        for pair in [3, 2, 1, 0, 0, 3].windows(2) {
            loot(pair[0]).report(loot(pair[1]), |e| events.push(e));
        }
        assert_eq!(events.len(), 3);
        assert!(events.iter().all(|e| *e == Event::province(ProvinceLooted, 149)));
    }

    fn tag(index: u64) -> Tag {
        Tag(1 << 56 | index << 32)
    }
    #[test]
    fn rebels_are_a_special_country_and_do_not_count_as_foreign_occupiers() {
        let rebels = Tag(u64::from_le_bytes([b'R', b'E', b'B', 0, 0, 0, 0, 1]));
        let province = |controller| Control { id: 149, owner: tag(1), controller };
        let mut events = Vec::new();
        province(tag(1)).report(province(rebels), |e| events.push(e));
        province(rebels).report(province(rebels), |e| events.push(e));
        assert_eq!(events, [Event::province(ProvinceControllerChanged, 149).from(tag(1)), Event::province(RebelsOccupyProvince, 149).from(tag(1)),]);
        assert!(!is_rebel(tag(7)));
    }

    #[test]
    fn a_change_of_owner_does_not_count_as_occupation() {
        let province = |owner, controller| Control { id: 149, owner: tag(owner), controller: tag(controller) };
        let mut events = Vec::new();
        province(1, 1).report(province(2, 2), |e| events.push(e));
        assert_eq!(events, [Event::province(ProvinceControllerChanged, 149).from(tag(1))]);
        for (old, new, kind) in [(1, 2, ProvinceOccupied), (2, 3, OccupationTransferred), (3, 1, ProvinceLiberated)] {
            events.clear();
            province(1, old).report(province(1, new), |e| events.push(e));
            assert_eq!(
                events,
                [Event::province(ProvinceControllerChanged, 149).from(tag(old)), Event::province(kind, 149).from(tag(old)).while_owned_by(tag(1))]
            );
        }
    }
    #[test]
    fn leader_replacement_reports_both_changes_and_ignores_repeated_assignment() {
        let unit = |leader| Command { owner: Tag(1), leader };
        let mut events = Vec::new();
        for pair in [None, None, Some(17), Some(17), Some(19), None].windows(2) {
            unit(pair[0]).report(unit(pair[1]), |e| events.push(e.action));
        }
        assert_eq!(events, [LeaderAssigned, LeaderUnassigned, LeaderAssigned, LeaderUnassigned]);
    }
    #[test]
    fn a_marked_rival_is_inactive_before_the_node_is_freed() {
        let mut node = [0u8; 0x38];
        let other = tag(2);
        node[Country::RIVAL_TAG..Country::RIVAL_TAG + 8].copy_from_slice(&other.0.to_le_bytes());
        let m = Memory { base: 0 };
        assert_eq!(active_rival(&m, node.as_ptr() as usize).unwrap(), Some(other));
        node[RIVAL_REMOVED] = 1;
        assert_eq!(active_rival(&m, node.as_ptr() as usize).unwrap(), None);
    }
    #[test]
    fn losing_multiple_rivals_preserves_both_scopes_and_does_not_replay() {
        let list = |ids: &[u64]| Rivals { owner: tag(1), targets: ids.iter().copied().map(tag).collect() };
        let mut out = vec![];
        list(&[2, 3, 4]).report(list(&[3]), |e| out.push(e));
        list(&[3]).report(list(&[3]), |e| out.push(e));
        assert_eq!(out, [Event::country(RivalRemoved, tag(1)).from(tag(2)), Event::country(RivalRemoved, tag(1)).from(tag(4))]);
    }
    #[test]
    fn coalition_changes_keep_the_member_as_root() {
        let member = Tag(1);
        let first = Tag(2);
        let second = Tag(3);
        let nation = |target| Coalition { member, target };
        let mut events = Vec::new();
        for (before, after) in [(None, Some(first)), (Some(first), Some(first)), (Some(first), Some(second)), (Some(second), None)] {
            nation(before).report(nation(after), |e| events.push(e));
        }
        assert_eq!(
            events,
            [
                Event::country(CoalitionJoined, member).from(first),
                Event::country(CoalitionLeft, member).from(first),
                Event::country(CoalitionJoined, member).from(second),
                Event::country(CoalitionLeft, member).from(second),
            ]
        );
    }
}
