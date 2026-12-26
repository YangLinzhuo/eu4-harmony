//! The scripts' flags, variables and events, read, set and fired as the
//! scripts' own effects do (docs/game/scripts/scripts.md).
//!
//! A flag is kept in a flag set of its scope's: a country's, a province's,
//! the world's, or a monarch's (a ruler's, an heir's or a consort's). The set
//! holds flag ids and, beside them, the day each was set; an id is the
//! flag's name's place among every flag name the game has met. A variable is
//! kept in a country's or a province's variables, by its name, in
//! thousandths. An event is found among the game's events by its id and
//! fired through the game's own `TriggerEvent` once its trigger holds, as
//! `country_event` and `province_event` fire one.
use super::{conditions, countries, country, with_state, Country, GResult, Status, Tag, World, WorldSession};
use eu4_harmony_core_native::containers;
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::layout::{NativeObject, SizedNativeObject};
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::{
    campaign::{
        functions::{TRIGGER_EVENT, TRIGGER_EVENT_BYTES},
        globals::WORLD,
    },
    Event, NativeString, Person, Province, RouteOptions, StructVec, ValVec,
};
use eu4_harmony_core_native::points::{GameFunction, Point};
use eu4_harmony_remote::checks::script::{self as checks, Use};
use eu4_harmony_remote::{
    script::{args, FlagState, Scope, VariableState},
    Date, ProvinceId,
};
use std::collections::HashMap;

/// Session-scoped lookup caches for global flag names (`FLAG_NAMES`) and the
/// static event registry (`EVENTS`). Every hit and incremental scan is
/// validated against live game memory; [`Cache::clear`] releases all buffers on
/// session end, world reset, and session forget.
#[derive(Default)]
pub(super) struct Cache {
    flag_begin: usize,
    flag_scanned: usize,
    flag_first: Option<Box<[u8]>>,
    flag_last: Option<Box<[u8]>>,
    flag_ids: HashMap<Box<[u8]>, u16>,
    events_map: usize,
    events_head: usize,
    events_first: usize,
    events: HashMap<Box<[u8]>, Event>,
}

impl Cache {
    pub fn clear(&mut self) {
        self.flag_begin = 0;
        self.flag_scanned = 0;
        self.flag_first = None;
        self.flag_last = None;
        self.flag_ids.clear();
        self.flag_ids.shrink_to_fit();
        self.events_map = 0;
        self.events_head = 0;
        self.events_first = 0;
        self.events.clear();
        self.events.shrink_to_fit();
    }
}

/// The flag names the game has met, a `std::vector` of `std::string`s: a
/// flag's id is its name's place here.
const FLAG_NAMES: usize = 0x2357d80;
/// The game's events, a pointer to an `std::unordered_map` from an event's
/// number to the event, a pointer to its items' list head at `+8`.
const EVENTS: usize = 0x2340308;

/// `(name: &std::string) -> u16`: a flag name's id, the name added to
/// [`FLAG_NAMES`] when the game has not met it yet.
const FLAG_ID: GameFunction<1> = GameFunction::at(0x737ea0);
/// `(flags, id, day)`: sets a flag in a flag set, on today's date when `day`
/// is before the game's start, as every `set_*_flag` passes
/// [`BEFORE_ANY_DAY`].
const SET_FLAG: GameFunction<3> = GameFunction::at(0x7371f0);
/// `(flags, id)`: clears a flag in a flag set; nothing when it is not set.
const CLEAR_FLAG: GameFunction<2> = GameFunction::at(0x7372f0);
/// `(variables, &name: &std::string, &value: &i32)`: sets a variable,
/// making it when there is none of that name.
const SET_VARIABLE: GameFunction<3> = GameFunction::at(0xd7c450);
/// `() -> manager`: the event manager.
const EVENT_MANAGER: GameFunction<0> = GameFunction::at(0x6f2fa0);

/// The day every `set_*_flag` effect hands [`SET_FLAG`]: 1.1.1, before the
/// game's start, which the flag set takes for today.
const BEFORE_ANY_DAY: usize = 0x29c77f8;

/// A flag set: the flags' ids, a `std::vector` of u16, and beside them the
/// days they were set, a `std::vector` of i32.
mod flags {
    pub const IDS: usize = 0x10;
    pub const DAYS: usize = 0x28;
}

/// Where each scope keeps its flags and variables.
mod kept {
    /// A country's flags, and its ruler's while it has none.
    pub const COUNTRY_FLAGS: usize = 0x270;
    pub const COUNTRY_RULERLESS_FLAGS: usize = 0x2b0;
    /// A country's variables.
    pub const COUNTRY_VARIABLES: usize = 0x330;
    /// A province's flags and variables.
    pub const PROVINCE_FLAGS: usize = 0x1b8;
    pub const PROVINCE_VARIABLES: usize = 0x238;
    /// The game's own flags, in the world.
    pub const GLOBAL_FLAGS: usize = 0xb38;
    /// A monarch's flags.
    pub const MONARCH_FLAGS: usize = 0xa0;
    /// A monarch's vtable: whether it is a person, not the placeholder a
    /// country has without one, and whether, a consort ruling as regent, it
    /// is its country's consort too (u8 each, through the vtable).
    pub const IS_PERSON: usize = 0x58;
    pub const IS_CONSORT_REGENT: usize = 0x60;
}

/// A variables map: an `std::unordered_map` from a name to a value, its
/// a pointer to its items' list head at [`HEAD`]; an item has its name, a `std::string`, at
/// [`NAME`] and its value, i32 thousandths, at [`VALUE`].
mod variables {
    pub const MAP: usize = 0x10;
    pub const HEAD: usize = MAP + 8;
    pub const NAME: usize = 0x10;
    pub const VALUE: usize = 0x30;
}

/// The game's events map: a pointer to its items' list head at [`HEAD`]; an item has the
/// event at [`EVENT`].
mod events {
    pub const HEAD: usize = 8;
    pub const EVENT: usize = 0x18;
}

/// The most flag names, variables of a scope and events believed.
const MOST: usize = 1 << 20;

pub fn points() -> Vec<Point> {
    vec![
        Point::keep(FLAG_ID, "48 89 5c 24 08 48 89 74 24 10 57 48 83 ec 50 48 8b d9 e8 69 f2 ff ff 48", "flag id"),
        // A name met for the first time goes into the flag names.
        Point::keep(0x737f52usize, "48 8b d3 48 8d 0d 24 fe c1 01 e8 bf eb ab ff", "flag names").uses(&[FLAG_NAMES]),
        Point::keep(SET_FLAG, "48 89 5c 24 08 44 89 44 24 18 66 89 54 24 10 57 48 83 ec 20 48 8b f9 41 8b d8 48 8d 0d 43 b1 88", "set flag"),
        // A flag found among the ids has its day written beside it.
        Point::keep(0x73726dusize, "48 2b c8 48 8b 47 28 48 d1 f9 8b c9 89 1c 88", "a flag's day").uses(&[flags::DAYS]),
        Point::keep(CLEAR_FLAG, "4c 8b 51 10 4c 8b c9 48 8b 49 18 4d 8b c2 4c 3b d1 74 0f 66 41 39 10", "clear flag")
            .uses(&[flags::IDS, flags::IDS + 8]),
        // set_country_flag: the country's flags, set with the day before any.
        Point::keep(0x611bd7usize, "48 81 c1 70 02 00 00 41 b8 f8 77 9c 02", "a country's flags").uses(&[kept::COUNTRY_FLAGS, BEFORE_ANY_DAY]),
        // set_ruler_flag: the ruler's flags while it is a person, else the
        // country's for a ruler it has not.
        Point::keep(0x612381usize, "48 8b b0 80 12 00 00", "a country's ruler").uses(&[Country::RULER]),
        Point::keep(0x612397usize, "48 8b 16 48 8b ce ff 52 58", "a monarch being a person").uses(&[kept::IS_PERSON]),
        Point::keep(0x6123adusize, "48 8d 8e a0 00 00 00", "a monarch's flags").uses(&[kept::MONARCH_FLAGS]),
        Point::keep(0x6123c8usize, "48 81 c1 b0 02 00 00", "a rulerless country's ruler flags").uses(&[kept::COUNTRY_RULERLESS_FLAGS]),
        Point::keep(0x612b17usize, "48 8b b0 98 12 00 00", "a country's heir").uses(&[Country::HEIR]),
        // set_consort_flag: the ruler when it is a consort ruling as regent,
        // else the consort.
        Point::keep(0x613273usize, "ff 50 60 84 c0 74 09 48 8b 9b 80 12 00 00 eb 07 48 8b 9b b0 12 00 00", "a country's consort")
            .uses(&[kept::IS_CONSORT_REGENT, Country::RULER, Country::CONSORT]),
        // set_province_flag: the province by its number, and its flags.
        Point::keep(0x6139ccusize, "4c 69 c1 10 2e 00 00 48 8b 0d 9e c4 d2 01 48 8b 89 a8 1c 00 00 48 81 c1 b8 01 00 00", "a province's flags")
            .uses(&[Province::SIZE, WORLD, kept::PROVINCE_FLAGS]),
        Point::keep(0x61410dusize, "48 8b 0d 64 bd d2 01 41 b8 f8 77 9c 02 48 81 c1 38 0b 00 00", "the game's flags").uses(&[WORLD, BEFORE_ANY_DAY, kept::GLOBAL_FLAGS]),
        // The variables of a scope's country, else of its province.
        Point::keep(0xd7cc81usize, "48 05 30 03 00 00", "a country's variables").uses(&[kept::COUNTRY_VARIABLES]),
        Point::keep(0xd7cca8usize, "48 8d 81 38 02 00 00", "a province's variables").uses(&[kept::PROVINCE_VARIABLES]),
        Point::keep(SET_VARIABLE, "48 89 5c 24 08 48 89 74 24 10 48 89 7c 24 18 41 56 48 83 ec 30 48 83 7a 18 10 4d 8b f0 48 8b da", "set variable"),
        // Reading one: the map, its list head, an item's value.
        Point::keep(0xd7c3feusize, "48 83 c1 10 e8 99 0d 48 ff 48 8b 48 08 48 85 c9 75 04 48 8b 4f 18 48 3b 4f 18 74 18 8b 41 30", "a variable's value")
            .uses(&[variables::MAP, variables::HEAD, variables::VALUE]),
        Point::keep(0x1fd200usize, "48 83 7b 28 10 48 8d 53 10", "a variable's name").uses(&[variables::NAME]),
        // country_event: the events by number, the event an item holds, its
        // trigger's conditions, then TriggerEvent.
        Point::keep(0x6612bbusize, "4c 8b 0d 46 f0 cd 01", "the events").uses(&[EVENTS]),
        Point::keep(0x66132busize, "49 8b 51 08", "the events' list").uses(&[events::HEAD]),
        Point::keep(0x661360usize, "4c 8b 70 18 4d 85 f6", "an event of the events").uses(&[events::EVENT]),
        Point::keep(0x661376usize, "49 8b 5e 48 49 63 46 54", "an event's trigger").uses(&[Event::TRIGGER + 8, Event::TRIGGER + 0x14]),
        Point::keep(EVENT_MANAGER, "48 89 5c 24 10 57 48 83 ec 20 48 8b 05 3f 8c d3 01 48 85 c0 0f 85 f8 00", "event manager"),
        Point::keep(TRIGGER_EVENT, TRIGGER_EVENT_BYTES, "trigger event"),
    ]
}

/// The day a flag was set on `scope`, or none.
pub fn flag(WorldSession { m, world, .. }: WorldSession, args::Flag { scope, name }: args::Flag) -> GResult<FlagState> {
    checked(Use::Flag, scope, "flag", &name)?;
    let day = match (flag_set(m, &world, scope)?, flag_id(m, name.as_bytes())?) {
        (Some(set), Some(id)) => flag_day(m, set, id)?.map(Date),
        _ => None,
    };
    Ok(FlagState { set: day.is_some(), day })
}

/// Sets a flag on `scope`, today.
pub fn set_flag(WorldSession { m, world, .. }: WorldSession, args::SetFlag { scope, name }: args::SetFlag) -> GResult<()> {
    checked(Use::Flag, scope, "flag", &name)?;
    let Some(set) = flag_set(m, &world, scope)? else { return absent(scope) };
    let id = game_string::with_string(m, name.as_bytes(), |at| FLAG_ID.call(m, [at]))? as u16;
    SET_FLAG.call(m, [set, id as usize, BEFORE_ANY_DAY])?;
    eu4_harmony_core_native::speed_up::note_world_state_changed();
    Ok(())
}

/// Clears a flag of `scope`.
pub fn clear_flag(WorldSession { m, world, .. }: WorldSession, args::ClearFlag { scope, name }: args::ClearFlag) -> GResult<()> {
    checked(Use::Flag, scope, "flag", &name)?;
    let Some(set) = flag_set(m, &world, scope)? else { return Ok(()) };
    if let Some(id) = flag_id(m, name.as_bytes())? {
        CLEAR_FLAG.call(m, [set, id as usize])?;
        eu4_harmony_core_native::speed_up::note_world_state_changed();
    }
    Ok(())
}

/// A variable's value, 0 when there is none, and whether there is one.
pub fn variable(WorldSession { m, world, .. }: WorldSession, args::Variable { scope, name }: args::Variable) -> GResult<VariableState> {
    checked(Use::Variable, scope, "variable", &name)?;
    let held = variables_of(m, &world, scope)?;
    for item in containers::linked(m, m.ptr(held + variables::HEAD)?, MOST)? {
        if game_string::read(m, item + variables::NAME)? == name.as_bytes() {
            return Ok(VariableState { set: true, value: f64::from(m.i32(item + variables::VALUE)?) / 1000.0 });
        }
    }
    Ok(VariableState { set: false, value: 0.0 })
}

/// Sets a variable.
pub fn set_variable(WorldSession { m, world, .. }: WorldSession, args::SetVariable { scope, name, value }: args::SetVariable) -> GResult<()> {
    checked(Use::Variable, scope, "variable", &name)?;
    checks::value(value)?;
    let held = variables_of(m, &world, scope)?;
    let thousandths: i32 = (value * 1000.0).round() as i32;
    game_string::with_string(m, name.as_bytes(), |at| SET_VARIABLE.call(m, [held, at, &thousandths as *const i32 as usize]))?;
    eu4_harmony_core_native::speed_up::note_world_state_changed();
    Ok(())
}

/// Fires an event, once its trigger holds.
pub fn fire_event(WorldSession { m, world, .. }: WorldSession, args::FireEvent { scope, id }: args::FireEvent) -> GResult<()> {
    checked(Use::Event, scope, "event", &id)?;
    let (tag, province) = match scope {
        Scope::Country(tag) => (countries::named(m, &world, tag)?, 0),
        Scope::Province(ProvinceId(number)) => {
            let prov = province(m, &world, number)?;
            if !prov.owner(m)?.valid() {
                return super::fail(Status::NotFound, format!("no one owns province {number}, whose owner an event is for"));
            }
            (Tag(RouteOptions::NO_TAG), number)
        }
        _ => unreachable!("checked: an event's scope is a country or a province"),
    };
    let fired = find_event(m, id.as_bytes())?.ok_or_else(|| checks::no_event(&id))?;
    let mut scope = conditions::Scope::new(m, tag, province)?;
    if conditions::EVALUATE.call(m, [fired.trigger_addr(), scope.address()])? & 0xff == 0 {
        return Err(checks::trigger_fails(&id).into());
    }
    let manager = EVENT_MANAGER.call(m, [])?;
    TRIGGER_EVENT.call(m, [manager, fired.addr(), scope.address()])?;
    eu4_harmony_core_native::speed_up::note_world_state_changed();
    Ok(())
}

/// The checks every call makes of its scope and name.
fn checked(use_: Use, scope: Scope, what: &str, name: &str) -> GResult<()> {
    checks::scope(use_, scope.kind(), scope == Scope::Global(true))?;
    checks::name(what, name)?;
    Ok(())
}

/// The refusal of a flag set on a monarch a country has not.
fn absent<T>(scope: Scope) -> GResult<T> {
    let (who, tag) = match scope {
        Scope::Heir(tag) => ("heir", tag),
        Scope::Consort(tag) => ("consort", tag),
        _ => ("ruler", eu4_harmony_remote::CountryTag(*b"---")),
    };
    super::fail(Status::Rejected, format!("{tag} has no {who}"))
}

/// The flag set `scope` keeps its flags in; none for an heir or a consort
/// its country has not.
fn flag_set(m: &Memory, world: &World, scope: Scope) -> GResult<Option<usize>> {
    let country_of = |tag| -> GResult<Country> { country(m, world, countries::named(m, world, tag)?) };
    Ok(match scope {
        Scope::Country(tag) => Some(country_of(tag)?.addr() + kept::COUNTRY_FLAGS),
        Scope::Province(ProvinceId(number)) => Some(province(m, world, number)?.addr() + kept::PROVINCE_FLAGS),
        Scope::Global(_) => Some(world.world.addr() + kept::GLOBAL_FLAGS),
        Scope::Ruler(tag) => {
            let at = country_of(tag)?;
            let ruler = at.ruler(m)?;
            Some(if let Some(p) = present_person(m, ruler)? { p.addr() + kept::MONARCH_FLAGS } else { at.addr() + kept::COUNTRY_RULERLESS_FLAGS })
        }
        Scope::Heir(tag) => {
            let heir = country_of(tag)?.heir(m)?;
            present_person(m, heir)?.map(|p| p.addr() + kept::MONARCH_FLAGS)
        }
        Scope::Consort(tag) => {
            let at = country_of(tag)?;
            let ruler = at.ruler(m)?;
            let consort = match ruler {
                Some(r) if asks(m, r, kept::IS_CONSORT_REGENT)? => Some(r),
                _ => at.consort(m)?,
            };
            present_person(m, consort)?.map(|p| p.addr() + kept::MONARCH_FLAGS)
        }
    })
}

/// Returns `Some(monarch)` when it is a real person rather than a placeholder.
fn present_person(m: &Memory, monarch: Option<Person>) -> GResult<Option<Person>> {
    match monarch {
        Some(p) if asks(m, p, Person::PRESENT)? => Ok(Some(p)),
        _ => Ok(None),
    }
}

/// What the method of `person`'s vtable at `slot` answers, a bool.
fn asks(m: &Memory, person: Person, slot: usize) -> GResult<bool> {
    Ok(m.call(person.vslot(m, slot)?, &[person.addr()])? & 0xff != 0)
}

/// The variables `scope` keeps.
fn variables_of(m: &Memory, world: &World, scope: Scope) -> GResult<usize> {
    match scope {
        Scope::Country(tag) => Ok(country(m, world, countries::named(m, world, tag)?)?.addr() + kept::COUNTRY_VARIABLES),
        Scope::Province(ProvinceId(number)) => Ok(province(m, world, number)?.addr() + kept::PROVINCE_VARIABLES),
        _ => unreachable!("checked: a variable's scope is a country or a province"),
    }
}

fn province(m: &Memory, world: &World, number: u32) -> GResult<Province> {
    if number == 0 {
        return Err(eu4_harmony_remote::checks::provinces::not_found(0).into());
    }
    Province::from_addr(with_state(|s| s.geography.province_address(m, world, number))?).ok_or_else(|| "null province".to_string().into())
}

/// The id of the flag named `name`, when the game has met the name; the
/// framework only looks, so that asking for a flag no script names leaves
/// the game's names as they are.
fn flag_id(m: &Memory, name: &[u8]) -> GResult<Option<u16>> {
    let names = StructVec::<NativeString>::from_addr(m.at(FLAG_NAMES)).ok_or_else(|| "null flag names".to_string())?;
    let (begin, end) = names.bounds(m)?;
    let count = containers::span(begin, end, NativeString::SIZE, MOST)?;
    enum Probe {
        Hit(u16),
        ScanFrom { scanned: usize, first: Option<Box<[u8]>>, last: Option<Box<[u8]>> },
        Rebuild,
    }
    let probe = with_state(|s| {
        let c = &s.scripts;
        if c.flag_begin == begin && c.flag_scanned <= count && (count == 0 || begin != 0) {
            if let Some(&id) = c.flag_ids.get(name) {
                Probe::Hit(id)
            } else {
                Probe::ScanFrom { scanned: c.flag_scanned, first: c.flag_first.clone(), last: c.flag_last.clone() }
            }
        } else {
            Probe::Rebuild
        }
    });
    match probe {
        Probe::Hit(id) => {
            if let Some(entry) = names.get(m, id as usize, MOST)? {
                if entry.read(m)? == name {
                    return Ok(Some(id));
                }
            }
        }
        Probe::ScanFrom { scanned, first, last } => {
            // Verify boundary canary entries before trusting that `0..scanned`
            // was not cleared and repopulated in place at the same `_Myfirst`.
            let intact = if scanned == 0 {
                true
            } else {
                let first_ok = first.as_deref().is_some_and(|expected| {
                    names.get(m, 0, MOST).ok().flatten().and_then(|e| e.read(m).ok()).is_some_and(|live| live.as_slice() == expected)
                });
                let last_ok = last.as_deref().is_some_and(|expected| {
                    names.get(m, scanned - 1, MOST).ok().flatten().and_then(|e| e.read(m).ok()).is_some_and(|live| live.as_slice() == expected)
                });
                first_ok && last_ok
            };
            if intact {
                if scanned == count {
                    return Ok(None);
                }
                let mut added = Vec::with_capacity(count - scanned);
                let mut found = None;
                let mut new_first = first;
                let mut new_last = last;
                for idx in scanned..count {
                    let Some(entry) = names.get(m, idx, MOST)? else { continue };
                    let bytes = entry.read(m)?;
                    let boxed = bytes.into_boxed_slice();
                    if idx == 0 {
                        new_first = Some(boxed.clone());
                    }
                    if idx + 1 == count {
                        new_last = Some(boxed.clone());
                    }
                    if let Ok(id) = u16::try_from(idx) {
                        if found.is_none() && boxed.as_ref() == name {
                            found = Some(id);
                        }
                        added.push((boxed, id));
                    }
                }
                with_state(|s| {
                    let c = &mut s.scripts;
                    if c.flag_begin == begin && c.flag_scanned == scanned {
                        for (k, id) in added {
                            c.flag_ids.entry(k).or_insert(id);
                        }
                        c.flag_scanned = count;
                        c.flag_first = new_first;
                        c.flag_last = new_last;
                    }
                });
                return Ok(found);
            }
        }
        Probe::Rebuild => {}
    }
    // Full rebuild (first lookup, vector reallocated/shrunk, or validation failed).
    let mut rebuilt = HashMap::with_capacity(count);
    let mut found = None;
    let mut first = None;
    let mut last = None;
    for (idx, entry) in names.read(m, MOST)?.into_iter().enumerate() {
        let boxed = entry.read(m)?.into_boxed_slice();
        if idx == 0 {
            first = Some(boxed.clone());
        }
        if idx + 1 == count {
            last = Some(boxed.clone());
        }
        if let Ok(id) = u16::try_from(idx) {
            if found.is_none() && boxed.as_ref() == name {
                found = Some(id);
            }
            rebuilt.entry(boxed).or_insert(id);
        }
    }
    with_state(|s| {
        let c = &mut s.scripts;
        c.flag_begin = begin;
        c.flag_scanned = count;
        c.flag_first = first;
        c.flag_last = last;
        c.flag_ids = rebuilt;
    });
    Ok(found)
}

/// The day the flag `id` was set in the flag set at `set`, or none.
fn flag_day(m: &Memory, set: usize, id: u16) -> GResult<Option<i32>> {
    let ids = ValVec::<u16>::from_addr(set + flags::IDS).ok_or_else(|| "null flag ids".to_string())?.read(m, MOST)?;
    let days = ValVec::<i32>::from_addr(set + flags::DAYS).ok_or_else(|| "null flag days".to_string())?.read(m, MOST)?;
    for (i, found) in ids.into_iter().enumerate() {
        if found == id {
            let day = days.get(i).ok_or_else(|| format!("flag set at {set:#x}: fewer days than ids"))?;
            return Ok(Some(*day));
        }
    }
    Ok(None)
}

/// The event whose id is `id`, or none.
pub(super) fn find_event(m: &Memory, id: &[u8]) -> GResult<Option<Event>> {
    let map = m.ptr(m.at(EVENTS))?;
    if map == 0 {
        return Ok(None);
    }
    let head = m.ptr(map + events::HEAD)?;
    let first = m.ptr(head)?;
    let cached = with_state(|s| {
        let c = &s.scripts;
        (c.events_map == map && c.events_head == head && c.events_first == first).then(|| c.events.get(id).copied()).flatten()
    });
    if let Some(found) = cached {
        if found.name().read(m)? == id {
            return Ok(Some(found));
        }
    }
    // Never negative-cache unknown event IDs: rescan live memory on miss or
    // when the map/head/first node changed.
    let mut rebuilt = HashMap::new();
    let mut found = None;
    for item in containers::linked(m, head, MOST)? {
        let Some(event) = Event::from_addr(m.ptr(item + events::EVENT)?) else {
            continue;
        };
        let bytes = event.name().read(m)?;
        if found.is_none() && bytes == id {
            found = Some(event);
        }
        rebuilt.entry(bytes.into_boxed_slice()).or_insert(event);
    }
    with_state(|s| {
        let c = &mut s.scripts;
        c.events_map = map;
        c.events_head = head;
        c.events_first = first;
        c.events = rebuilt;
    });
    Ok(found)
}

crate::catalogue::bind! {
    eu4_harmony_remote::script: ScriptRequest => ScriptAnswer;
    Flag => flag;
    SetFlag => set_flag;
    ClearFlag => clear_flag;
    Variable => variable;
    SetVariable => set_variable;
    FireEvent => fire_event;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_game::buffers::{Image, Object};
    use std::sync::Mutex;

    static SCRIPT_CACHE_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn clear_script_cache() {
        with_state(|s| s.scripts.clear());
    }

    #[test]
    fn flag_id_cache_hits_increments_on_append_and_rebuilds_on_overwrite_or_reallocation() {
        let _guard = SCRIPT_CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_script_cache();
        let image = Image::new();
        let m = image.memory();
        let names = Object::new(NativeString::SIZE * 3).string(0, "alpha").string(NativeString::SIZE, "beta");
        image.u64(FLAG_NAMES, names.at() as u64);
        image.u64(FLAG_NAMES + 8, (names.at() + NativeString::SIZE * 2) as u64);

        assert_eq!(flag_id(m, b"alpha").unwrap(), Some(0));
        assert_eq!(flag_id(m, b"beta").unwrap(), Some(1));
        assert_eq!(flag_id(m, b"gamma").unwrap(), None);

        // Appending a third flag in place is picked up incrementally.
        let gamma = Object::new(NativeString::SIZE).string(0, "gamma");
        let gamma_bytes = unsafe { std::slice::from_raw_parts(gamma.at() as *const u8, NativeString::SIZE) };
        names.set(NativeString::SIZE * 2, gamma_bytes);
        image.u64(FLAG_NAMES + 8, (names.at() + NativeString::SIZE * 3) as u64);
        assert_eq!(flag_id(m, b"gamma").unwrap(), Some(2));
        assert_eq!(flag_id(m, b"alpha").unwrap(), Some(0));

        // Clearing and repopulating in place at the same `begin` trips the canary check and rebuilds.
        let omega = Object::new(NativeString::SIZE).string(0, "omega");
        let omega_bytes = unsafe { std::slice::from_raw_parts(omega.at() as *const u8, NativeString::SIZE) };
        names.set(0, omega_bytes);
        assert_eq!(flag_id(m, b"omega").unwrap(), Some(0));
        assert_eq!(flag_id(m, b"alpha").unwrap(), None);

        // Shrinking the vector triggers a rebuild.
        image.u64(FLAG_NAMES + 8, (names.at() + NativeString::SIZE) as u64);
        assert_eq!(flag_id(m, b"omega").unwrap(), Some(0));
        assert_eq!(flag_id(m, b"beta").unwrap(), None);

        // Relocating the backing vector triggers a clean rebuild.
        let moved = Object::new(NativeString::SIZE * 2).string(0, "delta").string(NativeString::SIZE, "epsilon");
        image.u64(FLAG_NAMES, moved.at() as u64);
        image.u64(FLAG_NAMES + 8, (moved.at() + NativeString::SIZE * 2) as u64);
        assert_eq!(flag_id(m, b"omega").unwrap(), None);
        assert_eq!(flag_id(m, b"epsilon").unwrap(), Some(1));
        clear_script_cache();
    }

    #[test]
    fn find_event_cache_hits_and_rebuilds_when_head_or_first_node_changes() {
        let _guard = SCRIPT_CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_script_cache();
        let image = Image::new();
        let m = image.memory();
        let ev1 = Object::new(Event::NAME + game_string::OBJECT).string(Event::NAME, "flavor_mng.1");
        let ev2 = Object::new(Event::NAME + game_string::OBJECT).string(Event::NAME, "flavor_fra.2");
        let head = Object::new(16);
        let node2 = Object::new(events::EVENT + 8).u64(0, head.at() as u64).u64(events::EVENT, ev2.at() as u64);
        let node1 = Object::new(events::EVENT + 8).u64(0, node2.at() as u64).u64(events::EVENT, ev1.at() as u64);
        head.set(0, &(node1.at() as u64).to_le_bytes());
        let map = Object::new(events::HEAD + 8).u64(events::HEAD, head.at() as u64);
        image.u64(EVENTS, map.at() as u64);

        assert_eq!(find_event(m, b"flavor_mng.1").unwrap().map(Event::addr), Some(ev1.at()));
        assert_eq!(find_event(m, b"flavor_fra.2").unwrap().map(Event::addr), Some(ev2.at()));
        assert_eq!(find_event(m, b"missing.99").unwrap(), None);

        // Mutating `head->next` in place (same sentinel address) invalidates stale cache entries.
        let ev3 = Object::new(Event::NAME + game_string::OBJECT).string(Event::NAME, "flavor_eng.3");
        let node3 = Object::new(events::EVENT + 8).u64(0, node2.at() as u64).u64(events::EVENT, ev3.at() as u64);
        head.set(0, &(node3.at() as u64).to_le_bytes());
        assert_eq!(find_event(m, b"flavor_mng.1").unwrap(), None);
        assert_eq!(find_event(m, b"flavor_eng.3").unwrap().map(Event::addr), Some(ev3.at()));

        // Replacing the list head also rebuilds the cache.
        let head2 = Object::new(16);
        let node4 = Object::new(events::EVENT + 8).u64(0, head2.at() as u64).u64(events::EVENT, ev1.at() as u64);
        head2.set(0, &(node4.at() as u64).to_le_bytes());
        map.set(events::HEAD, &(head2.at() as u64).to_le_bytes());
        assert_eq!(find_event(m, b"flavor_eng.3").unwrap(), None);
        assert_eq!(find_event(m, b"flavor_mng.1").unwrap().map(Event::addr), Some(ev1.at()));
        clear_script_cache();
    }
}
