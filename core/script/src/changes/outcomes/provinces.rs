//! Follow project membership and the country's share of a map area.
use super::*;
use eu4_harmony_core_native::objects::ProvinceState;

const BUILDING: u32 = 0x28c7;
const MISSIONARY: u32 = 0x28c9;
const CORE: u32 = 0x2dfd;
const CULTURE: u32 = 0x2dfe;
const AUTONOMY: usize = 0x428;
const TRADE_PORT: usize = 0x14d0;

fn start(kind: u32) -> Option<Action> {
    Some(match kind {
        BUILDING => BuildingStarted,
        MISSIONARY => ConversionStarted,
        CORE => CoreStarted,
        CULTURE => CultureConversionStarted,
        _ => return None,
    })
}

struct Projects {
    id: u32,
    entries: BTreeMap<usize, u32>,
}
impl Watch for Projects {
    const SOURCE: Source = Source::Projects;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let p = Province::from_addr(address)?;
        let id = province_id(p.id(m).ok()?)?;
        let mut entries = BTreeMap::new();
        for item in p.constructions().read(m, containers::MOST).ok()? {
            entries.insert(item.addr(), item.kind(m).ok()?);
        }
        Some(Self { id, entries })
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        for (key, kind) in now.entries {
            if !self.entries.contains_key(&key) {
                if let Some(a) = start(kind) {
                    emit(Event::province(a, self.id));
                }
            }
        }
    }
}

fn cancellation(kind: u32) -> Option<Action> {
    Some(match kind {
        BUILDING => BuildingCancelled,
        MISSIONARY => ConversionCancelled,
        CORE => CoreCancelled,
        CULTURE => CultureConversionCancelled,
        _ => return None,
    })
}

// RemoveConstruction, cancellation with destruction and missionary recall
// unlink nodes independently. Check the exact object, since the province
// can still have other projects of the same kind. Never read a freed item.
fn removal(call: &mut Call, missionary: bool) {
    if !monitor::watches(Source::Projects) {
        return;
    }
    let m = call.memory();
    if [0x24f6e4usize, 0x304b22].into_iter().any(|rva| call.caller() == m.at(rva)) {
        return;
    }
    let p = call.arg(0);
    let Some(before) = Projects::read(&m, p) else { return };
    let key = if missionary {
        let Some((&key, _)) = before.entries.iter().find(|(_, kind)| **kind == MISSIONARY) else { return };
        key
    } else {
        call.arg(1)
    };
    let Some(action) = before.entries.get(&key).copied().and_then(cancellation) else { return };
    let id = before.id;
    verify(call, move |m, _| {
        let province = Province::from_addr(p)?;
        let entries = province.constructions().read(m, containers::MOST).ok()?;
        entries.iter().all(|item| item.addr() != key).then(|| Event::province(action, id))
    });
}

fn demolish(call: &mut Call) {
    if !monitor::watches(Source::Projects) {
        return;
    }
    let m = call.memory();
    // The upgrade path clears a slot as well. Only the province's
    // removal routine calls the slot setter from this site.
    if call.caller() != m.at(0xa04a06usize) {
        return;
    }
    let Some(p) = call.arg(0).checked_sub(Province::BUILDINGS).and_then(Province::from_addr) else { return };
    let Some(building) = eu4_harmony_core_native::objects::Building::from_addr(call.arg(1)) else { return };
    let (Ok(id), Ok(index)) = (p.id(&m), building.index(&m)) else { return };
    if id <= 0 || index <= 0 {
        return;
    }
    let current = move |m: &Memory| {
        let slots = p.buildings().read(m, containers::MOST).ok()?;
        let slot = slots.get(index as usize)?;
        Some(slot.building(m).ok()?.map(|b| b.addr()))
    };
    if current(&m) == Some(Some(building.addr())) {
        verify(call, move |m, _| (current(m)? != Some(building.addr())).then(|| Event::province(BuildingDestroyed, id as u32)));
    }
}

#[derive(Default, PartialEq, Debug)]
struct Area {
    state: bool,
    edict: Option<usize>,
}
impl Area {
    // SetOwner already cleared the last province's state when RemoveState
    // starts. The country's vector still owns the entry until it is unlinked.
    fn read(m: &Memory, country: Country, area: usize) -> Option<Self> {
        for addr in containers::pointers(m, country.addr() + STATES, containers::MOST).ok()? {
            let runtime = m.ptr(addr + STATE_AREA).ok()?;
            if m.ptr(runtime + MAP_AREA).ok()? == area {
                return Self::current(m, ProvinceState::from_addr(addr)?);
            }
        }
        Some(Self::default())
    }
    fn current(m: &Memory, s: ProvinceState) -> Option<Self> {
        let edict = match s.edict(m).ok()? {
            Some(e) => Some(e.definition(m).ok()??.addr()),
            None => None,
        };
        Some(Self { state: true, edict })
    }
    fn report(&self, new: &Self, mut emit: impl FnMut(Action)) {
        if self.edict.is_some() && self.edict != new.edict {
            emit(EdictRemoved);
        }
        if self.state != new.state {
            emit(if new.state { StateCreated } else { StateRemoved });
        }
        if new.edict.is_some() && self.edict != new.edict {
            emit(EdictEnacted);
        }
    }
}

const STATES: usize = 0x24b0;
const STATE_AREA: usize = 0x10;
const STATE_OWNER: usize = 0x1c;
const MAP_AREA: usize = 0x10;
const MEMBERS: usize = 0x88;

// Match the game's edict effect scope: first province in map order
// belonging to this country, even when several countries share an area.
fn representative(m: &Memory, area: usize, owner: Tag) -> Option<Province> {
    if area == 0 || !owner.normal() {
        return None;
    }
    let provinces = world::province_array(m, World::current(m).ok()??).ok()?;
    for slot in containers::entries(m, area + MEMBERS, 4, containers::MOST).ok()? {
        let id = m.u32(slot).ok()?;
        let Some(p) = provinces.get(id as usize) else { continue };
        if id > 0 && p.owner(m).ok()?.index() == owner.index() {
            return Some(p);
        }
    }
    None
}

fn area(call: &mut Call, edict: bool) {
    if !monitor::watches(Source::Administration) {
        return;
    }
    let m = call.memory();
    let object = call.arg(0);
    let (area, owner) = if edict {
        let Ok(runtime) = m.ptr(object + STATE_AREA) else { return };
        let (Ok(area), Ok(owner)) = (m.ptr(runtime + MAP_AREA), m.u64(object + STATE_OWNER)) else { return };
        (area, Tag(owner))
    } else {
        let Some(owner) = Country::from_addr(object).and_then(|c| c.tag(&m).ok()) else { return };
        (call.arg(1), owner)
    };
    let Some(p) = representative(&m, area, owner) else { return };
    let Some(c) = country(&m, owner) else { return };
    let (Ok(id), Some(old)) = (p.id(&m), Area::read(&m, c, area)) else { return };
    if id <= 0 {
        return;
    }
    verify(call, move |m, _| {
        let now = Area::read(m, c, area)?;
        old.report(&now, |a| monitor::observe(Event::province(a, id as u32)));
        None
    });
}

struct Autonomy {
    id: u32,
    value: i32,
}
impl Watch for Autonomy {
    const SOURCE: Source = Source::Administration;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        Some(Self { id: province_id(Province::from_addr(address)?.id(m).ok()?)?, value: m.i32(address + AUTONOMY).ok()? })
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        if self.value != now.value {
            emit(Event::province(if self.value < now.value { AutonomyIncreased } else { AutonomyDecreased }, self.id));
        }
    }
}
struct Port(i32);
impl Watch for Port {
    const SOURCE: Source = Source::Administration;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        Some(Self(m.i32(address + TRADE_PORT).ok()?))
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        if self.0 > 0 && now.0 > 0 && now.0 != self.0 {
            emit(Event::province(MainTradePortChanged, now.0 as u32));
        }
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        setter::<Projects>(0xa1a010usize, "48 89 5c 24 10 48 89 6c 24 18 56 57 41 56 48 83", "attach construction to province", 4),
        Point::keep(0x24f6dfusize, "e8 3c 22 7d 00", "construction destructor cleanup"),
        Point::keep(0x304b1dusize, "e8 fe cd 71 00", "transfer a construction between provinces"),
        Point::observe(
            0xa1b680usize,
            "48 89 5c 24 08 57 48 83 ec 20 48 8b 02 48 8b f9",
            "cancel and destroy a province project",
            2,
            Some(|c| removal(c, false)),
            Some(finish),
        ),
        Point::observe(
            0xa21920usize,
            "48 89 5c 24 10 48 89 74 24 18 57 48 83 ec 30 48",
            "unlink a province project",
            2,
            Some(|c| removal(c, false)),
            Some(finish),
        ),
        Point::observe(
            0xa1a1f0usize,
            "48 89 5c 24 10 48 89 74 24 18 57 48 83 ec 20 48",
            "remove the province missionary",
            1,
            Some(|c| removal(c, true)),
            Some(finish),
        ),
        Point::keep(0xa049ceusize, "48 81 c1 b0 03 00 00", "building slots on the province").uses(&[Province::BUILDINGS]),
        Point::keep(0xa04a01usize, "e8 5a a9 7e ff", "clear a building during demolition"),
        Point::observe(
            0x1ef360usize,
            "48 83 ec 28 4c 8b 01 48 8b 41 08 44 8b 4a 14 49",
            "clear a building slot",
            2,
            Some(demolish),
            Some(|call| {
                super::buildings::cleared(call);
                finish(call);
            }),
        ),
        Point::keep(0x3f0c77usize, "49 8b 96 b0 24 00 00 4d 8b 86 b8 24 00 00", "country state vector").uses(&[STATES, STATES + 8]),
        Point::keep(0xabd5c1usize, "48 8b 53 1c 48 8b 4b 10", "state country and runtime area").uses(&[STATE_OWNER, STATE_AREA]),
        Point::keep(0xac2785usize, "48 8b 41 10", "runtime area definition").uses(&[MAP_AREA]),
        Point::keep(0xac278cusize, "4c 8b 98 88 00 00 00 4c 8b 90 90 00 00 00", "map area province numbers").uses(&[MEMBERS, MEMBERS + 8]),
        Point::observe(0x3f0810usize, "48 89 5c 24 08 44 88 4c 24 20 55 56 57 41 54 41", "register a country state", 4, Some(|c| area(c, false)), Some(finish)),
        Point::observe(0x3f0b70usize, "44 88 44 24 18 48 89 4c 24 08 55 53 56 57 41 54", "remove a country state", 3, Some(|c| area(c, false)), Some(finish)),
        Point::observe(
            0xabd570usize,
            "48 89 5c 24 08 48 89 74 24 10 57 48 83 ec 20 48",
            "replace the active state edict",
            2,
            Some(|c| area(c, true)),
            Some(finish),
        ),
        Point::keep(0xa1a66ausize, "44 89 91 28 04 00 00", "write stored autonomy").uses(&[AUTONOMY]),
        setter::<Autonomy>(0xa1a460usize, "48 89 5c 24 08 48 89 6c 24 10 56 57 41 54 41 56", "set local autonomy", 3),
        setter::<Autonomy>(0xa1a630usize, "40 56 41 57 48 83 ec 28 44 8b 12 45 0f b6 f8 48", "add local autonomy", 5),
        Point::keep(0x3052bfusize, "89 91 d0 14 00 00", "write trade port").uses(&[TRADE_PORT]),
        setter::<Port>(0x305290usize, "48 89 5c 24 18 89 54 24 10 55 56 57 41 54 41 55", "change trade port", 4),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_move_between_existing_ports_counts() {
        let mut events = Vec::new();
        for (old, new) in [(0, 1), (-1, 1), (1, 1), (1, 0), (1, 2)] {
            Port(old).report(Port(new), |e| events.push(e));
        }
        assert_eq!(events, [Event::province(MainTradePortChanged, 2)]);
    }

    #[test]
    fn losing_a_state_also_ends_its_edict() {
        let a = Area { state: true, edict: Some(1) };
        let mut events = Vec::new();
        a.report(&a, |e| events.push(e));
        a.report(&Area { state: true, edict: Some(2) }, |e| events.push(e));
        a.report(&Area::default(), |e| events.push(e));
        assert_eq!(events, [EdictRemoved, EdictEnacted, EdictRemoved, StateRemoved]);
    }
    #[test]
    fn finishing_or_reinserting_a_project_is_not_a_start() {
        let old = Projects { id: 1, entries: [(7, CORE), (8, BUILDING)].into() };
        let new = Projects { id: 1, entries: [(8, BUILDING), (9, MISSIONARY)].into() };
        let mut events = Vec::new();
        old.report(new, |e| events.push(e.action));
        assert_eq!(events, [ConversionStarted]);
    }
}
