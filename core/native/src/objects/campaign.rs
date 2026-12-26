//! The campaign's objects: the world, countries, provinces and their map
//! data, units and their routes, battles, commands, the map manager, and the
//! game's events and diplomatic actions waiting for the player's answer
//! (docs/research/: provinces.md, armies.md, routes.md, defeat.md, time.md,
//! questions-and-offers.md).

/// Return from results calculation when one unit leaves combat.
pub const UNIT_TAKEN_OUT: usize = 0x23b304;

/// `CEventScope` field offsets verified against `0x6f7360` (`CEventScope::Write`)
/// and `0x6f4f40` (`CEventManager::TriggerEvent`).
pub mod scope_fields {
    /// `ROOT` scope pointer (`usize`); equals the scope's own address when unset.
    pub const ROOT: usize = 0x10;
    /// `FROM` scope pointer (`usize`); equals the scope's own address when unset.
    pub const FROM: usize = 0x18;
    /// `PREV` scope pointer (`usize`); equals the scope's own address when unset.
    pub const PREV: usize = 0x20;
    /// Province ID (`i32`, `0` when unset).
    pub const PROVINCE: usize = 0x28;
    /// Primary country tag (`u64`: 3 ASCII bytes in low bits, valid flag in byte 7).
    pub const TAG: usize = 0x2c;
    /// Override country tag (`u64`), used when [`OVERRIDE_VALID`] is nonzero.
    pub const OVERRIDE_TAG: usize = 0x44;
    /// Nonzero (`u8`) when [`OVERRIDE_TAG`] overrides [`TAG`].
    pub const OVERRIDE_VALID: usize = 0x4b;
}

/// Globals, by RVA.
pub mod globals {
    /// The world, the campaign's state. It is not null in the main menu
    /// either, so it is no sign of a game (docs/game/day/safe-points.md).
    pub const WORLD: usize = 0x233fe78;
    /// The country manager.
    pub const COUNTRY_MANAGER: usize = 0x233d8d0;
    /// The map.
    pub const MAP: usize = 0x233fed8;
    /// The indices (i32) of the rebel-like special countries, hostile to
    /// everyone.
    pub const SPECIAL_COUNTRIES: [usize; 3] = [0x233d8a4, 0x233d8d8, 0x233d8dc];
    /// The idle task units without one share, made on first use.
    pub const IDLE_TASK: usize = 0x2340020;
    /// The normal movement policy route queries take (its vtable).
    pub const ROUTE_POLICY: usize = 0x1c3af98;
    /// The game's end date, i32 (docs/game/day/time.md): past it, time
    /// stands still unless the player plays on ([`crate::objects::World::PLAY_ON`]).
    pub const END_DATE: usize = 0x1fc2328;
    /// The campaign's achievements ([`crate::objects::Achievements`]), made on
    /// first use and kept until the process ends.
    pub const ACHIEVEMENTS: usize = 0x233d890;
    /// The religions ([`crate::objects::ReligionDatabase`]), made on first use
    /// and kept until the process ends.
    pub const RELIGIONS: usize = 0x242bd98;
    /// Fixed-point zero army-strength constant used for attached units sharing
    /// their leader's province.
    pub const ZERO_STRENGTH_CONST: usize = 0x23582d0;
    /// Global random-forbidden flag (`u8`) toggled around `CSession::Update`
    /// and mid-day frames.
    pub const RANDOM_FORBIDDEN: usize = 0x1fd10c4;
}

/// Classes, by vtable RVA.
pub mod classes {
    pub const ARMY: usize = 0x1c42540;
    pub const FLEET: usize = 0x1cca7e0;
    pub const MAP_MANAGER: usize = 0x1cb8460;
    pub const IDLE_TASK: usize = 0x1d1e800;
    /// A kind of regiment or ship (see [`crate::objects::UnitType`]); the
    /// placeholder for none, `---`, has a class of its own.
    pub const UNIT_TYPE: usize = 0x1ce3830;
    pub const WAR: usize = 0x1d1f768;
    /// An active siege (see [`crate::objects::Siege`]).
    pub const SIEGE: usize = 0x1c4a168;
    /// A subject relation (see [`crate::objects::SubjectRelation`]).
    pub const SUBJECT_RELATION: usize = 0x1c81758;
    /// The window of one of the game's events, as the map manager shows it
    /// to the player (see [`crate::objects::EventWindow`]).
    pub const EVENT_WINDOW: usize = 0x1d590f8;
    /// A rebel faction, which a country holds among its
    /// [`crate::objects::Country::REBEL_FACTIONS`].
    pub const REBEL_FACTION: usize = 0x1cdfc80;
    /// A leader (see [`crate::objects::Leader`]), and the game's null leader.
    pub const LEADER: usize = 0x1cbc1b8;
    pub const NULL_LEADER: usize = 0x1cbc158;
    /// The agent at the top of a country's AI (see [`crate::objects::AiKing`]).
    pub const AI_KING: usize = 0x1c3e9e0;
    /// A set of modifiers, by value (see [`crate::objects::ModifierSet`]).
    pub const MODIFIER_SET: usize = 0x1c42ae0;
    /// The panels of the units the player selected (see [`crate::objects::UnitView`]).
    pub const UNIT_VIEW: usize = 0x1d87540;
}

/// The game's functions whose code the points here keep, which other parts
/// call or put in a vtable's slot.
pub mod functions {
    /// Run the named action's events and effects (manager, action, scope).
    pub const PERFORM_ACTION: crate::points::GameFunction<3> = crate::points::GameFunction::at(0x943d00);
    pub const PERFORM_ACTION_BYTES: &str = "48 85 d2 0f 84 70 01 00 00 48 89 5c 24 18 48 89 4c 24 08 55";

    /// The subject type a country is to its overlord: `(country)`, null for
    /// none.
    pub const SUBJECT_TYPE: crate::points::GameFunction<1> = crate::points::GameFunction::at(0x3d79f0);
    /// The A* route query for an army or fleet.
    pub const ROUTE_QUERY: crate::points::GameFunction<8> = crate::points::GameFunction::at(0x96c520);
    /// `(country + MODIFIERS)`: the country's modifiers, brought up to date.
    pub const COUNTRY_MODIFIERS: crate::points::GameFunction<1> = crate::points::GameFunction::at(0x93d750);
    /// `(country + MODIFIERS + 8)`: the destructor of a country's modifiers.
    pub const MODIFIERS_DESTRUCTOR: crate::points::GameFunction<1> = crate::points::GameFunction::at(0x93ae10);
    /// `(papacy) -> curia`: the curia of the papacy's religion.
    pub const PAPACY_CURIA: crate::points::GameFunction<1> = crate::points::GameFunction::at(0xa47db0);
    /// `(unit, out_strength, ..., out_pips) -> *mut i64`: land army strength evaluation.
    pub const ARMY_STRENGTH: crate::points::GameFunction<6> = crate::points::GameFunction::at(0xd46800);
    /// `(p1, p2, width, height, spherical) -> i32`: squared planar or spherical map distance.
    pub const MAP_DISTANCE_SQ: crate::points::GameFunction<5> = crate::points::GameFunction::at(0x88a390);
    /// `(province, capital, check_sea) -> u8`: whether a province is separated (overseas) from a capital.
    pub const IS_SEPARATED: crate::points::GameFunction<3> = crate::points::GameFunction::at(0x9fabe0);
    /// `(out, tag, from_prov, target_prov, reached, which) -> *mut i32`: land/sea province distance.
    pub const PROVINCE_SEA_DIST: crate::points::GameFunction<6> = crate::points::GameFunction::at(0x2d2520);
    /// `(graphical_map, level, force)`: rebuild the 3D map's country/province name meshes.
    pub const MAKE_NAMES: crate::points::GameFunction<3> = crate::points::GameFunction::at(0x10a9be0);
    /// `(province, out, tag, explanation, flag) -> out`: a province's supply limit for a country.
    pub const SUPPLY_LIMIT: crate::points::GameFunction<5> = crate::points::GameFunction::at(0x9fbce0);
    /// `(province, country_tag) -> fort_province_or_null`: province enemy fort zone-of-control check.
    pub const PROVINCE_FORT_ZOC: crate::points::GameFunction<2> = crate::points::GameFunction::at(0xa275d0);
    /// `(unit, modifier_id, flag) -> u8`: unit boolean modifier check.
    pub const UNIT_HAS_MODIFIER: crate::points::GameFunction<3> = crate::points::GameFunction::at(0xd40ae0);
    /// `()`: answers yes; answers no. Many classes' methods are one of them.
    pub const YES: usize = 0x8f440;
    pub const NO: usize = 0x8f450;
    /// `CInGameIdler::Update(idler, is_normal)`: the in-game frame method
    /// (`MAP_MANAGER` vtable slot `+0x20`).
    pub const MAP_MANAGER_FRAME: usize = 0x8137c0;
    /// `CWorld::DailyUpdate(world)`: advances the campaign by one day.
    pub const DAILY_UPDATE: usize = 0x758430;
    pub const DAILY_UPDATE_BYTES: &str = "48 8b c4 55 53 56 57 41 54 41 55 41 56 41 57 48";
    /// Finish a building construction, including temporary ones created by effects.
    pub const FINISH_BUILDING: usize = 0x253810;
    pub const FINISH_BUILDING_BYTES: &str = "48 89 5c 24 18 55 56 57 41 54 41 55 41 56 41 57 48 8d 6c 24";
    /// Autosave entry point (`()`) tail-called by `CInGameIdler::CheckAutoSave`.
    pub const DO_AUTOSAVE: usize = 0x5cbb00;
    pub const DO_AUTOSAVE_BYTES: &str = "48 89 5c 24 10 48 89 6c 24 18 56 57 41 56 48 83";
    /// Local non-ironman save (`(save_context)`).
    pub const LOCAL_SAVE: usize = 0x5c6500;
    pub const LOCAL_SAVE_BYTES: &str = "48 89 5c 24 10 48 89 74 24 18 57 41 54 41 55";
    /// Local ironman save (`(save_context)`).
    pub const IRONMAN_SAVE: usize = 0x5c7ac0;
    pub const IRONMAN_SAVE_BYTES: &str = "48 89 5c 24 18 48 89 74 24 20 57 41 54 41 55";
    /// `(from, to) -> bool`: the game's file move, both paths in the folder the
    /// game writes to.
    pub const MOVE_FILE: usize = 0x1715bb0;
    pub const MOVE_FILE_BYTES: &str = "48 89 5c 24 08 48 89 74 24 10 48 89 7c 24 20";
    /// `(pause_state)`: whether the session is currently paused.
    pub const IS_PAUSED: crate::points::GameFunction<1> = crate::points::GameFunction::at(0x7e01b0);
    /// The date as month and year, moved on to the first of the next month,
    /// with a comma: `(&date, out string)`.
    pub const NEXT_MONTH_YEAR: crate::points::GameFunction<2> = crate::points::GameFunction::at(0x6e5b40);
    /// `() -> logger`: OOS static logger singleton initializer (`0x14d4c80`).
    pub const STATIC_LOGGER_INIT: crate::points::GameFunction<0> = crate::points::GameFunction::at(0x14d4c80);
    /// `(province)`: rebuilds a province's cached modifier set (`0x9f9500`).
    pub const REBUILD_PROVINCE_MODIFIERS: crate::points::GameFunction<1> = crate::points::GameFunction::at(0x9f9500);
    /// `(country) -> u8`: whether a country is primitive (`0x40d2b0`).
    pub const IS_PRIMITIVE: usize = 0x40d2b0;
    /// `(country + MODIFIERS, out, flag) -> *mut i64`: sums a country's army strength (`0x93c790`).
    pub const COUNTRY_ARMY_STRENGTH: usize = 0x93c790;
    /// `(manager, event, scope)`: fires an event in a scope (`eventmanager.cpp`
    /// "TriggerEvent"; docs/game/diplomacy/questions-and-offers.md).
    pub const TRIGGER_EVENT: crate::points::GameFunction<3> = crate::points::GameFunction::at(0x6f4f40);
    pub const TRIGGER_EVENT_BYTES: &str = "48 89 5c 24 18 48 89 4c 24 08 55 56 57 41 54 41 55 41 56 41 57 48 83 ec 30 4d 8b f8 48 8b f2";
    /// Frees what a `CEventScope` owns, without freeing the scope itself (`0x947f0`).
    pub const SCOPE_DESTROY: crate::points::GameFunction<1> = crate::points::GameFunction::at(0x947f0);
    /// Deep-copies a `CEventScope` into `dst`: `(dst, src) -> dst` (`0xcf6a0`).
    pub const SCOPE_COPY: crate::points::GameFunction<2> = crate::points::GameFunction::at(0xcf6a0);
    /// `CInGameIdler::ShowEvent(idler, event, scope, pending_id)` (`0x828c00`,
    /// `MAP_MANAGER` vtable slot `+0x108`).
    pub const SHOW_EVENT: usize = 0x828c00;
}

/// A country tag, a u64: three letters, then at these bit positions the
/// country's index (i16), its kind (u8) and a byte that is nonzero when the
/// tag is valid.
pub mod tag {
    pub const INDEX: usize = 32;
    pub const KIND: usize = 48;
    pub const VALID: usize = 56;
    /// The kind of rebel factions.
    pub const REBELS: u8 = 7;
}

/// Country tag as stored by the game (see [`tag`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tag(pub u64);
impl Tag {
    pub fn index(self) -> i16 {
        (self.0 >> tag::INDEX) as u16 as i16
    }
    pub fn kind(self) -> u8 {
        (self.0 >> tag::KIND) as u8
    }
    pub fn valid(self) -> bool {
        self.0 >> tag::VALID != 0
    }
    /// A real country (not a rebel faction or an empty tag).
    pub fn normal(self) -> bool {
        self.valid() && self.index() > 0 && self.kind() != tag::REBELS
    }
    pub fn letters(self) -> [u8; 3] {
        let b = self.0.to_le_bytes();
        [b[0], b[1], b[2]]
    }
}

pub use super::list;
use crate::points::Point;

pub fn points() -> Vec<Point> {
    use self::{functions::*, globals::*, *};
    use super::{
        country::{
            AiKing, Battle, BattleSide, Country, CountryDiplomacy, CountryModifiers, CountryRelation, Leader, MercenaryCompany, OpinionModifier,
            OpinionModifierType, ReligionDatabase, Siege, SubjectEntry, SubjectRelation, SubjectType, Unit, UnitType, War,
        },
        province::{Adjacency, Building, Map, ModifierSet, Province, ProvinceGeometry, Terrain},
        world::{
            Achievements, CountryManager, Event, EventOption, EventWindow, InGameIdler, LoadRequest, MessageWindow, Outliner, OutlinerCategory, PauseState,
            PendingEvent, UnitView, World,
        },
    };
    vec![
        // The player's country, as the game's own getter reads it.
        Point::keep(
            0x811b20usize,
            "48 8b 05 51 e3 b2 01 80 b8 66 1e 00 00 07 75 17 80 b8 6f 1e 00 00 00 74 0e 48 8b 80 68 1e 00 00 48 89 02 48 8b c2 c3 \
             48 8b 80 60 1e 00 00 48 89 02 48 8b c2 c3",
            "player country",
        )
        .uses(&[WORLD, World::PLAYER_KIND, World::OBSERVE as usize, World::IN_VIEW_VALID, World::IN_VIEW, World::PLAYER]),
        Point::keep(0x9c376usize, "48 8b 0d fb 3a 2a 02 8b 44 24 60 39 81 d0 1d 00 00", "world date").uses(&[WORLD, World::DATE]),
        Point::keep(0x10a5213usize, "48 8b 05 5e ac 29 01 80 b8 10 1e 00 00 00", "daily update flag").uses(&[WORLD, World::DAILY_UPDATE]),
        Point::keep(0xa3595usize, "48 8b 05 dc c8 29 02 48 8b 88 00 1e 00 00", "world map manager").uses(&[WORLD, World::MAP_MANAGER]),
        // The panel button strip, fetched from the menubar as the interface
        // is made.
        Point::keep(0x81c19dusize, "49 89 86 98 11 00 00", "panel button strip").uses(&[InGameIdler::PANEL_BUTTONS]),
        Point::keep(0x80b241usize, "48 89 86 e0 10 00 00", "map manager minimap").uses(&[InGameIdler::MINIMAP]),
        // The interface rebuild keeping what the map manager's destructor
        // never lets go.
        Point::keep(0x81b2e1usize, "49 89 86 e0 12 00 00", "map manager window 0x12e0").uses(&[0x12e0]),
        Point::keep(0x81b453usize, "49 89 86 58 05 00 00", "map manager window 0x558").uses(&[0x558]),
        Point::keep(0x81c902usize, "49 89 86 50 14 00 00", "map manager window 0x1450").uses(&[0x1450]),
        Point::keep(0x81cd5eusize, "49 89 86 b8 11 00 00", "map manager window 0x11b8").uses(&[0x11b8]),
        Point::keep(0x81cdb5usize, "49 89 86 80 1b 00 00", "map manager window 0x1b80").uses(&[0x1b80]),
        Point::keep(0x81cdefusize, "49 89 86 a0 5b 00 00", "map manager window 0x5ba0").uses(&[0x5ba0]),
        Point::keep(0x81d091usize, "49 89 86 58 14 00 00", "map manager window 0x1458").uses(&[0x1458]),
        Point::keep(0x81d200usize, "49 89 86 80 12 00 00", "map manager window 0x1280").uses(&[0x1280]),
        Point::keep(0x81d224usize, "49 89 86 88 12 00 00", "map manager window 0x1288").uses(&[0x1288]),
        Point::keep(0x81d248usize, "49 89 86 90 12 00 00", "map manager window 0x1290").uses(&[0x1290]),
        Point::keep(0x81d26cusize, "49 89 86 70 12 00 00", "map manager window 0x1270").uses(&[0x1270]),
        Point::keep(0x81d290usize, "49 89 86 78 12 00 00", "map manager window 0x1278").uses(&[0x1278]),
        Point::keep(0x81d2d5usize, "49 89 86 c0 12 00 00", "map manager window 0x12c0").uses(&[0x12c0]),
        Point::keep(0x81d31ausize, "49 89 86 a8 12 00 00", "map manager window 0x12a8").uses(&[0x12a8]),
        Point::keep(0x81d33eusize, "49 89 86 b0 12 00 00", "map manager window 0x12b0").uses(&[0x12b0]),
        Point::keep(0x81d495usize, "49 89 86 28 12 00 00", "map manager window 0x1228").uses(&[0x1228]),
        Point::keep(0x81d4b6usize, "49 89 86 30 12 00 00", "map manager window 0x1230").uses(&[0x1230]),
        Point::keep(0x81d4dausize, "49 89 86 08 14 00 00", "map manager window 0x1408").uses(&[0x1408]),
        Point::keep(0x81cd7busize, "49 89 b6 b0 11 00 00", "map manager window 0x11b0").uses(&[0x11b0]),
        Point::keep(0x81b7c0usize, "49 89 86 18 14 00 00", "map manager window 0x1418").uses(&[0x1418]),
        Point::keep(0x81c509usize, "49 89 86 48 24 00 00", "map manager window 0x2448").uses(&[0x2448]),
        // The unit view makes its selection's bar again: the old one off the
        // map manager's windows first.
        Point::keep(
            0x14756f4usize,
            "48 8b d9 48 8b 79 08 40 32 f6 48 8b 91 00 02 00 00 48 85 d2 74 0f 0f b6 b2 f5 00 00 00 48 8b cf e8 67 75 27 ff",
            "unit view selection bar",
        )
        .uses(&[UnitView::MAP_MANAGER, UnitView::SELECTION_BAR]),
        Point::keep(0x81d568usize, "49 89 86 00 14 00 00", "map manager message icon holder").uses(&[InGameIdler::MESSAGE_ICON_HOLDER]),
        Point::keep(0x814824usize, "49 8b 8d b8 04 00 00", "map manager message windows").uses(&[InGameIdler::MESSAGE_WINDOWS]),
        // A message window that is not closed has its popup closed as it
        // goes out of date; it holds the popup it is made with.
        Point::keep(
            0x8147f5usize,
            "80 bf d0 01 00 00 00 75 26 8b 8f cc 01 00 00 48 8b 05 6d b6 b2 01 39 88 d0 1d 00 00 0f 8e a5 00 00 00 48 8b 8f 30 01 00 00",
            "message window popup",
        )
        .uses(&[MessageWindow::CLOSING, MessageWindow::POPUP]),
        Point::keep(0x123f9e1usize, "4c 89 a6 30 01 00 00", "message window keeps its popup").uses(&[MessageWindow::POPUP]),
        // The country tags' setup gives a country its array of bytes.
        Point::keep(0x283d8dusize, "48 89 83 a0 10 00 00", "country entry bytes").uses(&[Country::ENTRY_BYTES]),
        // A rebel faction's destructor leaves its provinces be while the
        // world is being cleared.
        Point::keep(0xaa02cbusize, "48 8b 35 a6 fb 89 01 80 be 85 74 00 00 00 0f 85 e9 00 00 00", "rebel faction provinces").uses(&[WORLD, World::CLEARING]),
        // The country's clear lets its rebel factions' vector go.
        Point::keep(0x2e2209usize, "48 8d 9f 68 0e 00 00 48 8d 45 0f 48 3b d8 74 13 48 8b cb e8 9f c8 da ff 4c 89 2b 4c 89 6b 08 4c 89 6b 10", "country rebel factions")
            .uses(&[Country::REBEL_FACTIONS]),
        // A mercenary company's leader, which the game takes for one only
        // when it answers that it is.
        Point::keep(0x8fe37cusize, "48 8b 49 48 48 85 c9 0f 84 2e 0a 00 00 48 8b 01 ff 50 50 84 c0", "mercenary company leader")
            .uses(&[MercenaryCompany::LEADER, Leader::REAL]),
        // The outliner's refresh deletes every category's entries; its
        // function that lets it go lets only the nodes go.
        Point::keep(
            0x1290640usize,
            "48 0f be c6 48 8d 0c 80 49 8d 3c ce 48 8b 5f 08 48 85 db 74 1e 48 8b 0b 48 85 c9 74 0a 48 8b 01 ba 01 00 00 00 ff 10",
            "outliner entries deleted",
        )
        .uses(&[OutlinerCategory::ENTRIES]),
        Point::keep(0x12906a2usize, "ff c6 83 fe 1a", "outliner categories").uses(&[Outliner::CATEGORY_COUNT]),
        Point::keep(0x1290618usize, "49 8b 8f b0 04 00 00 48 85 c9 74 06 48 8b 01 ff 50 48", "outliner view emptied").uses(&[Outliner::VIEW, Outliner::VIEW_EMPTIED]),
        Point::keep(0x81dcb8usize, "48 8d 4b 18 4c 8d 0d 1d f0 a6 00 ba 28 00 00 00 44 8d 42 f2", "outliner categories' nodes let go")
            .uses(&[Outliner::CATEGORIES, OutlinerCategory::SIZE]),
        // A country's modifiers keep the sets they copy, and their destructor
        // frees only the vector.
        Point::keep(0x931d69usize, "48 8b 5d 67 48 8b 0b 48 81 c1 40 64 00 00 48 8b 51 08 48 3b 51 10 74 14 4c 89 2a", "modifier copies kept")
            .uses(&[CountryModifiers::COPIES]),
        Point::keep(0x93ae6dusize, "48 8d 8b 40 64 00 00 e8 47 3c 75 ff", "modifier copies' vector freed").uses(&[CountryModifiers::COPIES]),
        Point::keep(0x3eaf2busize, "48 8d 05 ae 7b 85 01", "modifier set copied").uses(&[classes::MODIFIER_SET]),
        Point::keep(0x931da2usize, "48 8b 0b 48 83 c1 08 49 8b d5 e8 6f 86 fb ff", "modifier copy added to the modifiers' own set").uses(&[CountryModifiers::OWN]),
        Point::keep(0x8ea5ccusize, "48 8b 55 40 48 8d 4d 38 4c 8b 7c 24 20", "modifier set added to a set's list").uses(&[ModifierSet::ADDED]),
        Point::keep(0x943bdusize, "48 8d 4b 38 48 89 43 50 c7 43 64 00 00 00 00 e8 ef a6 ff ff", "modifier set's list freed").uses(&[ModifierSet::ADDED]),
        // The modifiers' copy copies their own set by a set's copy, which
        // copies its name, its shared sets and its values, and leaves the
        // destination's list of sets added as it was.
        Point::keep(0x3296c9usize, "48 8b f9 48 83 c1 08 48 83 c2 08 e8 f7 0b 5c 00", "modifiers' own set copied").uses(&[CountryModifiers::OWN]),
        Point::keep(0x8ea2d0usize, "40 53 55 57 48 83 ec 20 48 8b 02 48 8b e9 48 8b ca 48 8b fa ff 50 40", "modifier set copy"),
        Point::keep(0x8ea316usize, "33 db 48 8d 97 a8 00 00 00 48 8d 8d a8 00 00 00 89 5d 64", "modifier set copy's shared sets and values"),
        // An agent of the AI that retires leaves its parent's agents for
        // those retired, which the parent's update deletes; the parent's
        // destructor lets both lists' nodes go.
        Point::keep(0x14a1f0usize, "48 8d 8f 50 0c 00 00", "AI agent retires").uses(&[AiKing::AGENTS]),
        Point::keep(0x14b2e5usize, "48 8b 9f c8 0a 00 00", "AI retired agents deleted").uses(&[AiKing::RETIRED]),
        Point::keep(0x14833fusize, "48 8b 8f 50 0c 00 00", "AI agents' nodes let go").uses(&[AiKing::AGENTS]),
        Point::keep(0x148422usize, "48 8b 8f c8 0a 00 00", "AI retired agents' nodes let go").uses(&[AiKing::RETIRED]),
        // The saver writes the Empire's religious status, and the
        // achievements' lists.
        Point::keep(0x75117busize, "45 8b 86 18 24 00 00", "world religious status").uses(&[World::HRE_RELIGION_STATUS]),
        Point::keep(0x96080usize, "48 83 ec 28 48 8b 05 05 78 2a 02 48 85 c0", "achievements").uses(&[ACHIEVEMENTS]),
        Point::keep(0x751b07usize, "84 db 74 06 48 83 c0 38 eb 06 48 05 88 00 00 00", "achievement lists")
            .uses(&[Achievements::WHEN_POSSIBLE, Achievements::WHEN_NOT]),
        Point::keep(0x751b2cusize, "4c 8d 40 50 ba 8a 33 00 00", "completed achievements").uses(&[Achievements::COMPLETED]),
        Point::keep(0x9694dusize, "48 8b 89 80 00 00 00 48 c1 e9 20 66 85 c9", "achievement expected player tag").uses(&[Achievements::PLAYER_TAG]),
        // A religion's saver, which says which of the Empire's religions it is.
        Point::keep(0x99b60usize, "48 89 5c 24 10 57 48 83 ec 20 48 8b 05 27 22 39 02 48 85 c0", "religions").uses(&[RELIGIONS]),
        Point::keep(0xa7bdb4usize, "48 39 68 60", "Empire religion").uses(&[ReligionDatabase::HRE]),
        Point::keep(0xa7be0ausize, "48 39 68 68", "Empire heretic religion").uses(&[ReligionDatabase::HRE_HERETIC]),
        Point::keep(0xa7be5ausize, "48 39 68 70", "original Empire religion").uses(&[ReligionDatabase::ORIGINAL_HRE]),
        Point::keep(0xa7beaausize, "48 39 68 78", "original Empire heretic religion").uses(&[ReligionDatabase::ORIGINAL_HRE_HERETIC]),
        // The ironman exit save, which writes only for an ironman session.
        Point::keep(0x5cc17ausize, "48 8b 3d f7 3c d7 01 80 bf d0 24 00 00 00", "world ironman").uses(&[WORLD, World::IRONMAN]),
        // The in-game load reading its request.
        Point::keep(0x5d059fusize, "4c 8b 71 38", "load request map manager").uses(&[LoadRequest::MAP_MANAGER]),
        Point::keep(0x5d0714usize, "80 7e 40 00", "load request cloud").uses(&[LoadRequest::CLOUD]),
        Point::keep(0x5d093busize, "4c 8d 46 20", "load request folders").uses(&[LoadRequest::FOLDERS]),
        Point::keep(0x5d0a08usize, "48 8b 46 48", "load request context").uses(&[LoadRequest::CONTEXT]),
        Point::keep(0x9b811usize, "4c 8b 25 60 46 2a 02 48 8b bb 88 00 00 00 48 63 07 48 69 c0 10 2e 00 00 49 03 84 24 a8 1c 00 00", "province by ID")
            .uses(&[WORLD, Province::SIZE, World::PROVINCES]),
        // The fog of war refresh reads the player and whether there is fog.
        Point::keep(
            0x827610usize,
            "80 bb 66 1e 00 00 07 75 12 80 bb 6f 1e 00 00 00 74 09 48 8b bb 68 1e 00 00 eb 07 48 8b bb 60 1e 00 00 80 bb a6 23 00 00 00",
            "world fog",
        )
        .uses(&[World::PLAYER, World::FOG]),
        // A country finding itself by its tag.
        Point::keep(0xb239cusize, "4c 8b 05 2d b5 28 02 48 8b 41 20 48 c1 e8 20 48 0f bf d0 49 8b 80 18 01 00 00 48 8b 1c d0", "country by tag")
            .uses(&[COUNTRY_MANAGER, Country::TAG, tag::INDEX, CountryManager::LIST]),
        // The country manager, made, hands its country array to 0xb510f0,
        // which walks it to its length, reading each country's tag.
        Point::keep(0xb510c6usize, "48 89 05 03 c8 7e 01 48 8d 90 10 01 00 00", "country array").uses(&[COUNTRY_MANAGER, CountryManager::ARRAY]),
        Point::keep(
            0xb5113fusize,
            "41 8b 46 14 4d 8b 76 08 48 98 49 8d 2c c6 4c 3b f5 0f 84 1c 01 00 00 48 89 74 24 50 4c 89 64 24 58 4c 8d 25 39 ea 15 01              4c 89 7c 24 60 45 33 ff 90 8b 57 14 49 8b 1e 8b 77 10 8d 42 01 48 8b 5b 20",
            "country array walk",
        )
        .uses(&[CountryManager::COUNT - CountryManager::ARRAY, CountryManager::LIST - CountryManager::ARRAY, Country::TAG]),
        Point::keep(0xb252eusize, "49 8b 89 48 15 00 00 4d 63 81 54 15 00 00 49 c1 e0 04 4c 03 c1", "country wars")
            .uses(&[Country::HOSTILE, Country::HOSTILE_COUNT, 4]),
        // The country snapshot (docs/game/countries/countries.md). The country
        // writer in saves: each field, then its key's token.
        Point::keep(
            0x2df116usize,
            "49 8d 97 f8 0c 00 00 48 8d 8d 00 11 00 00 e8 c7 65 db ff 4c 8b c0 ba a1 29 00 00 48 8b ce e8 a7 89 42 01 \
             49 8d 97 d8 0b 00 00 48 8d 8d 10 11 00 00 e8 a4 65 db ff 4c 8b c0 ba 86 28 00 00 48 8b ce e8 84 89 42 01 \
             49 8d 97 b0 0b 00 00 48 8d 8d 18 11 00 00 e8 81 65 db ff 4c 8b c0 ba 76 28 00 00",
            "country prestige, stability and treasury",
        )
        .uses(&[Country::PRESTIGE, Country::STABILITY, Country::TREASURY]),
        Point::keep(
            0x2e00a9usize,
            "49 8d 97 b8 0d 00 00 48 8d 8d 00 11 00 00 e8 34 56 db ff 4c 8b c0 ba 3f 28 00 00 48 8b ce e8 14 7a 42 01 \
             49 8d 97 bc 0d 00 00 48 8d 8d 10 11 00 00 e8 11 56 db ff 4c 8b c0 ba 73 29 00 00",
            "country manpower",
        )
        .uses(&[Country::MANPOWER, Country::MAX_MANPOWER]),
        Point::keep(0x2e0b23usize, "4d 8d 87 60 02 00 00 ba b2 2a 00 00", "country monarch points").uses(&[Country::POWER]),
        Point::keep(
            0x2ddee6usize,
            "49 8d 8f f0 18 00 00 e8 ce a6 db ff 84 c0 74 1c 49 8d 8f f0 18 00 00 e8 1e 70 db ff 4c 8b c0 ba b6 2c 00 00",
            "country overlord",
        )
        .uses(&[Country::OVERLORD]),
        Point::keep(
            0x2def0cusize,
            "49 8d 97 18 1a 00 00 41 b8 db 2e 00 00 48 8b ce e8 9f 20 14 00 49 8d 97 b8 19 00 00 41 b8 9b 2e 00 00",
            "country subjects and allies",
        )
        .uses(&[Country::SUBJECTS, Country::ALLIES]),
        // The triggers on monarch points, one for each kind: the country by
        // its tag, then its points of that kind.
        Point::keep(
            0xcb4197usize,
            "48 8b 4f 48 48 8b 05 2e 97 68 01 48 c1 e9 20 48 0f bf c9 48 8b 80 18 01 00 00 48 8b 14 c8 8b 8a 60 02 00 00",
            "administrative points",
        )
        .uses(&[COUNTRY_MANAGER, tag::INDEX, CountryManager::LIST, Country::POWER]),
        Point::keep(0xcb4c0dusize, "48 8b 05 bc 8c 68 01 48 0f bf c9 48 8b 80 18 01 00 00 48 8b 34 c8 48 81 c6 64 02 00 00", "diplomatic points")
            .uses(&[COUNTRY_MANAGER, CountryManager::LIST, Country::POWER_DIP]),
        Point::keep(0xcb566dusize, "48 8b 05 5c 82 68 01 48 0f bf c9 48 8b 80 18 01 00 00 48 8b 34 c8 48 81 c6 68 02 00 00", "military points")
            .uses(&[COUNTRY_MANAGER, CountryManager::LIST, Country::POWER_MIL]),
        // The trade favors for trust window's button: the record the other
        // country keeps of the player, the trust and the favors in it.
        Point::keep(0xeebc95usize, "49 8b 82 10 15 00 00 8b 4c d0 20 44 0f b6 4c d0 1e", "relation's trust and favors").uses(&[
            Country::RELATIONS,
            CountryRelation::FAVORS,
            CountryRelation::TRUST,
        ]),
        // A relation's writer in saves: its country's opinion modifiers
        // toward the other, by the other's index, each written in turn.
        Point::keep(
            0xa66935usize,
            "41 3b 88 14 03 00 00 7d 5f 48 8b d1 49 8b 88 08 03 00 00 48 8d 04 52 83 7c c1 14 00 74 4a 48 8d 04 52 4d 89 7b 20 48 8b 74 c1 08 48 63 44 c1 14",
            "opinion modifiers toward a country",
        )
        .uses(&[CountryDiplomacy::OPINIONS_ITEMS, CountryDiplomacy::OPINIONS, CountryDiplomacy::OPINIONS_COUNT, CountryDiplomacy::OPINIONS_LIST]),
        // An opinion modifier's writer in saves: its type's key, then (after
        // the date) the token of `current_opinion` and its value.
        Point::keep(0x94963fusize, "48 8b 59 10 48 8b fa 48 8b f1 ba 68 29 00 00 48 8b cf 48 83 c3 10", "opinion modifier type key")
            .uses(&[OpinionModifier::TYPE, OpinionModifierType::KEY]),
        Point::keep(0x94969busize, "8b 5e 20 ba ca 2d 00 00", "opinion modifier value").uses(&[OpinionModifier::VALUE]),
        // The sell province window leaving out the capital.
        Point::keep(0x13a3397usize, "48 8b 80 18 01 00 00 48 8b 0c d0 48 8b 03 48 39 81 b0 14 00 00", "country capital").uses(&[Country::CAPITAL]),
        // Walking a country's allies, as the AI does.
        Point::keep(0x3a37a7usize, "48 8b bf b8 19 00 00 48 85 ff 0f 84 19 07 00 00 44 8b 45 d8 0f 1f 44 00 00 48 8b 0f 48 8b 7f 10", "country allies")
            .uses(&[Country::ALLIES, list::ITEM, list::NEXT]),
        // The subject type a country is to its overlord, as the game's getter
        // finds it: its record of its overlord, the record's diplomacy, the
        // subject relation it keeps for the overlord, that relation's type.
        Point::keep(
            SUBJECT_TYPE,
            "80 b9 f7 18 00 00 00 74 4c 48 8b 81 f0 18 00 00 48 c1 e8 20 98 4c 8d 04 c0 48 8b 81 10 15 00 00 4a 8b 14 c0 4a 8b 44 c0 10 \
             48 c1 e8 20 98 48 8b 8a 28 01 00 00 4c 63 82 34 01 00 00 49 c1 e0 04 4c 03 c1 49 3b c8 74 0d 39 01 74 0c 48 83 c1 10 49 3b c8 \
             75 f3 33 c0 c3 48 8b 41 08 48 85 c0 74 f4 48 8b 40 40 c3",
            "subject type",
        )
        .uses(&[
            Country::OVERLORD + tag::VALID / 8,
            Country::OVERLORD,
            Country::RELATIONS,
            CountryRelation::OTHER,
            CountryDiplomacy::SUBJECTS,
            CountryDiplomacy::SUBJECT_COUNT,
            SubjectEntry::SIZE,
            SubjectEntry::RELATION,
            SubjectRelation::TYPE,
        ]),
        Point::keep(NO, "32 c0 c3", "answers no"),
        // A subject relation made: its class, its subject type.
        Point::keep(0x4e5d4busize, "48 8d 05 06 ba 79 01 48 89 03 4c 89 63 40", "subject relation")
            .uses(&[classes::SUBJECT_RELATION, SubjectRelation::TYPE]),
        // A subject relation's writer in saves: its subject type's key, then
        // the token of `subject_type`.
        Point::keep(0xa62b6cusize, "48 8b 7b 40 48 85 ff 74 2c 48 83 c7 10 ba 2a 35 00 00", "subject type key")
            .uses(&[SubjectRelation::TYPE, SubjectType::KEY]),
        // A country's diplomacy cleared: no subjects, their storage kept.
        Point::keep(0x2e2ca7usize, "48 8b 87 18 1a 00 00 48 89 87 20 1a 00 00", "country subjects").uses(&[Country::SUBJECTS, Country::SUBJECTS + 8]),
        // The `is_rival` trigger walking the country's rivals.
        Point::keep(
            0xc848d6usize,
            "48 8b 83 48 22 00 00 48 85 c0 74 aa 48 c1 ea 20 66 66 0f 1f 84 00 00 00 00 00 48 8b 48 10 48 c1 e9 20 66 3b ca 74 0b 48 8b 40 28",
            "country rivals",
        )
        .uses(&[Country::RIVALS, Country::RIVAL_TAG, Country::RIVAL_NEXT]),
        // The wars going on, walked; a war made: its class, its name, its
        // sides; the leaders of the sides, the first of each.
        Point::keep(0x291997usize, "48 8b 05 da e4 0a 02 48 8b b8 30 1e 00 00 48 63 80 3c 1e 00 00", "wars").uses(&[WORLD, World::WARS, World::WAR_COUNT]),
        Point::keep(
            0xd856ceusize,
            "48 8d 05 93 a0 f9 00 48 89 01 66 c7 41 10 00 00 33 f6 48 89 71 18 40 88 71 20 c7 41 24 f8 77 9c 02 48 89 71 28 48 89 71 38 \
             48 c7 41 40 0f 00 00 00 40 88 71 28 48 89 71 48 48 89 71 50 48 89 71 58 48 89 71 60 48 89 71 68 48 89 71 70 48 89 71 78 \
             48 89 b1 80 00 00 00 48 89 b1 88 00 00 00",
            "war",
        )
        .uses(&[
            classes::WAR,
            War::NAME,
            War::NAME + crate::game_string::SIZE,
            War::NAME + crate::game_string::CAPACITY,
            War::ATTACKERS,
            War::ATTACKERS + 8,
            War::DEFENDERS,
            War::DEFENDERS + 8,
        ]),
        Point::keep(
            0xd8950ausize,
            "48 8b 41 48 48 8b fa 48 8b da 48 c1 ef 20 41 0f b6 e8 48 8b f1 48 8b 10 48 c1 ea 20 66 3b d7 0f 84 b1 01 00 00 48 8b 41 78",
            "war leaders",
        )
        .uses(&[War::ATTACKERS, War::DEFENDERS]),
        // The fog of war refresh walks a country's units.
        Point::keep(
            0x827c59usize,
            "48 8b 9d 18 0d 00 00 48 85 db 0f 84 0f 01 00 00 0f 1f 80 00 00 00 00 48 8b 33 48 8b 5b 10 48 8b 06 48 8b ce ff 90 80 00 00 00 \
             84 c0 74 49 48 8b 8e d0 00 00 00 48 8b c1",
            "country units",
        )
        .uses(&[Country::UNITS, list::ITEM, list::NEXT, Unit::OWNER]),
        Point::keep(0x15d443usize, "4c 8b 35 8e 2a 1e 02 49 8b 8e f0 06 00 00 49 8b 86 f8 06 00 00", "map provinces").uses(&[MAP, Map::PROVINCES, Map::PROVINCES + 8]),
        // Whether a unit is exiled: its owner's tag, the special countries,
        // the flag.
        Point::keep(
            0x99cb6usize,
            "48 8b 93 d0 00 00 00 48 8b c2 48 c1 e8 38 84 c0 74 37 48 8b c2 48 c1 e8 30 3c 07 74 2c 48 c1 ea 20 0f bf c2 \
             3b 05 c4 3b 2a 02 74 1d 3b 05 f0 3b 2a 02 74 15 3b 05 ec 3b 2a 02 74 0d 0f b6 83 07 02 00 00",
            "unit exiled",
        )
        .uses(&[Unit::OWNER, tag::VALID, tag::KIND, tag::REBELS as usize, tag::INDEX, SPECIAL_COUNTRIES[0], SPECIAL_COUNTRIES[1], SPECIAL_COUNTRIES[2], Unit::EXILED]),
        // The unit constructor.
        Point::keep(0xd3ace9usize, "48 89 69 30 48 89 69 38", "unit regiments").uses(&[Unit::REGIMENTS, Unit::REGIMENTS + 8]),
        Point::keep(0xd3ad0busize, "48 8b 05 96 51 60 01 48 89 41 20", "unit ID").uses(&[Unit::ID]),
        Point::keep(0xd3ad1eusize, "48 89 69 50", "unit attached to").uses(&[Unit::ATTACHED_TO]),
        // The army panel's Attach to Transport button, toggled on; the fleet
        // panel's automatic transportation, toggled on, and its refusal of a
        // mothballed fleet.
        Point::keep(0x1487313usize, "0f b6 80 0d 02 00 00", "army attached to transport").uses(&[Unit::TO_TRANSPORT]),
        Point::keep(0x14868abusize, "0f b6 80 80 02 00 00", "fleet auto transport").uses(&[Unit::AUTO_TRANSPORT]),
        Point::keep(0x14863c2usize, "80 bd 81 02 00 00 00", "fleet mothballed").uses(&[Unit::MOTHBALLED]),
        Point::keep(0xd3ad6eusize, "48 89 a9 98 00 00 00 48 89 a9 a0 00 00 00 48 89 a9 a8 00 00 00 48 89 a9 b0 00 00 00", "unit contexts")
            .uses(&[Unit::CONTEXTS, Unit::CONTEXTS + 8, Unit::CONTEXT_VECTOR, Unit::CONTEXT_VECTOR + 8]),
        Point::keep(0xd3ae28usize, "48 89 af 00 01 00 00 48 89 af 08 01 00 00 89 af 10 01 00 00 c6 87 14 01 00 00 00", "unit route")
            .uses(&[Unit::PATH + list::HEAD, Unit::PATH + list::TAIL, Unit::PATH + list::COUNT, Unit::PATH + list::CHANGING]),
        // Stopping an army: its followers, where they are and what they are
        // in, its lock and its route.
        Point::keep(0xd4fcebusize, "48 8b 59 58 4c 8d 3d a2 b2 ee 00 45 33 f6 48 85 db 0f 84 9b 00 00 00 48 8b 3b 48 8b 5b 10", "army followers")
            .uses(&[Unit::FOLLOWERS, ROUTE_POLICY, list::ITEM, list::NEXT]),
        Point::keep(
            0xd4fd28usize,
            "4c 8b bf e8 00 00 00 4d 85 ff 74 59 4c 8b b6 e8 00 00 00 4d 85 f6 74 4a 80 bf 04 02 00 00 00 75 41 80 bf 03 02 00 00 00 \
             0f 85 24 02 00 00 48 8b 8f c8 00 00 00 48 85 c9 74 0a 48 8b 01 ff 50 70 84 c0 74 1e 48 8b 8f c0 00 00 00",
            "army state",
        )
        .uses(&[Unit::LOCATION, Unit::RETREATING + 1, Unit::RETREATING, Unit::SIEGE, Unit::BATTLE]),
        // `CSiege` slot `+0x70`: whether a besieging unit may move out (not assaulting).
        Point::method(classes::SIEGE, Siege::ALLOWS_MOVEMENT, 0x2192d0, "siege allows movement method"),
        Point::keep(0x2192d0usize, "80 79 74 00 0f 94 c0 c3", "siege assault").uses(&[Siege::ASSAULT]),
        Point::keep(0xd4fda4usize, "c6 86 02 02 00 00 00", "army movement lock").uses(&[Unit::MOVEMENT_LOCKED]),
        Point::keep(
            0xd4fdf2usize,
            "48 8b 8e 00 01 00 00 48 85 c9 74 18 66 90 48 8b 59 10 ba 20 00 00 00 e8 e2 96 9e 00 48 8b cb 48 85 db 75 ea \
             4c 89 b6 00 01 00 00 4c 89 b6 08 01 00 00 44 89 b6 10 01 00 00",
            "army route clear",
        )
        .uses(&[Unit::PATH + list::HEAD, list::NEXT, list::NODE_SIZE, Unit::PATH + list::TAIL, Unit::PATH + list::COUNT]),
        // Giving a unit the idle task.
        Point::keep(
            0x2dc549usize,
            "48 8b 05 d0 3a 06 02 48 85 c0 75 20 8d 48 10 e8 77 6d 75 01 c7 40 08 65 01 00 00 48 8d 0d 95 22 a4 01 48 89 08 48 89 05 ab 3a 06 02 \
             48 8b 8f f8 01 00 00",
            "idle task",
        )
        .uses(&[IDLE_TASK, classes::IDLE_TASK, Unit::TASK]),
        // Moving an army: where it is, and a province added to its route.
        Point::keep(0xd5060dusize, "49 8b 87 e8 00 00 00 8b 58 20", "army location").uses(&[Unit::LOCATION, Province::ID]),
        Point::keep(
            0xd50733usize,
            "49 8b 9f 08 01 00 00 b9 20 00 00 00 e8 90 2b ce 00 89 30 48 89 58 08 48 c7 40 10 00 00 00 00 c6 40 18 00 49 89 87 08 01 00 00 \
             41 8b 97 10 01 00 00 8d 4a 01 41 89 8f 10 01 00 00 85 d2 74 06 48 89 43 10 eb 07 49 89 87 00 01 00 00",
            "route node",
        )
        .uses(&[
            Unit::PATH + list::TAIL,
            list::NODE_SIZE,
            list::ITEM,
            list::PREVIOUS,
            list::NEXT,
            list::REMOVED,
            Unit::PATH + list::COUNT,
            Unit::PATH + list::HEAD,
        ]),
        // A route query's options, as the rebel hunt fills them.
        Point::keep(
            0x1c878eusize,
            "48 c7 45 c7 00 00 00 00 66 c7 45 cf 01 01 c7 45 d3 ff ff ff ff 44 89 65 d7 66 c7 45 db 2d 2d c7 45 dd 2d 00 00 00",
            "route options",
        ),
        // Fog of war on a province: its map data's bit and its own.
        Point::keep(0xa0b15ausize, "4c 8b 41 28 0f b6 c2 c0 e0 02 0f b6 fa 48 8b d9 41 80 a0 28 02 00 00 fb 41 08 80 28 02 00 00", "province map data")
            .uses(&[Province::GEOMETRY, ProvinceGeometry::TERRAIN]),
        Point::keep(0xa075d1usize, "f6 81 59 09 00 00 20 74 23 f6 81 58 09 00 00 02", "province fog")
            .uses(&[Province::FOGGED, Province::FOGGED_BIT as usize, Province::HIDDEN, Province::HIDDEN_BIT as usize]),
        // The fog of war refresh's test of whether the player discovered a
        // province.
        Point::keep(0x827c0cusize, "44 0f b6 91 59 09 00 00 41 f6 c2 10 0f 84 44 04 00 00 45 8b ce 49 c1 e9 05 4c 8b 81 e0 05 00 00", "province discovery")
            .uses(&[Province::FOGGED, Province::UNDISCOVERED_BIT as usize, Province::DISCOVERED_BY]),
        // A strait's sea zone and the units in it.
        Point::keep(
            0x96f691usize,
            "48 63 43 08 85 c0 0f 84 0f 01 00 00 48 8b 0d 34 08 9d 01 48 8b d0 e8 d4 b3 72 ff 48 8b 98 50 03 00 00",
            "strait units",
        )
        .uses(&[Adjacency::THROUGH, Province::UNITS]),
        // The province writer in saves.
        Point::keep(0x9d70fbusize, "49 8d 97 68 04 00 00", "province owner").uses(&[Province::OWNER]),
        Point::keep(0x9d71adusize, "49 8d 97 70 04 00 00", "province controller").uses(&[Province::CONTROLLER]),
        Point::keep(0x9d7d67usize, "45 8b 67 20", "province ID").uses(&[Province::ID]),
        // The route edge check: impassable, the kind of connection, the
        // neighbors, land.
        Point::keep(0x96f88dusize, "49 8b 47 28 f6 80 29 02 00 00 08 0f 85 81 03 00 00 48 8b 9c 24 a8 00 00 00 8b 43 1c", "province impassable")
            .uses(&[Province::GEOMETRY, ProvinceGeometry::CLIMATE, ProvinceGeometry::IMPASSABLE as usize, Adjacency::KIND]),
        Point::keep(0x96fa7busize, "4d 8b a6 70 01 00 00 4d 2b a6 68 01 00 00", "province neighbors")
            .uses(&[ProvinceGeometry::ADJACENT + 8, ProvinceGeometry::ADJACENT]),
        // The map's set-up: the ID, land and not lake.
        Point::keep(0x87bd78usize, "89 bb 50 01 00 00", "map data ID").uses(&[ProvinceGeometry::ID]),
        Point::keep(0x87be67usize, "80 a3 28 02 00 00 ef 80 8b 28 02 00 00 08", "map data land").uses(&[ProvinceGeometry::TERRAIN, ProvinceGeometry::LAND as usize]),
        // Reading adjacencies.csv: a new connection.
        Point::keep(
            0x8802d6usize,
            "49 8b 57 08 49 3b 57 10 0f 84 dc 01 00 00 44 89 1a 44 89 72 04 8b 8d a0 00 00 00 89 4a 08 4c 89 52 0c 8b 4c 24 5c 89 4a 14 \
             89 42 18 44 89 62 1c 44 88 52 20 49 83 47 08 24",
            "adjacency record",
        )
        .uses(&[Adjacency::TO, Adjacency::FROM, Adjacency::THROUGH, Adjacency::KIND, Adjacency::SIZE]),
        // Settling a battle; a side losing a unit.
        Point::keep(
            0x23a066usize,
            "80 7f 44 00 0f 85 e1 04 00 00 c6 47 44 01 4c 8b 05 fd 5d 10 02 45 84 f6 0f 85 e6 01 00 00 48 8b 57 20",
            "battle result",
        )
        .uses(&[Battle::SETTLED, WORLD, Battle::SIDES]),
        Point::keep(0x23a0e3usize, "4c 8d 67 28", "battle loser").uses(&[Battle::SIDES + 8]),
        Point::keep(0x21eb42usize, "48 8b b9 e8 00 00 00", "battle side units").uses(&[BattleSide::UNITS]),
        Point::keep(0x21ec87usize, "41 ff 8f f8 00 00 00", "battle side count").uses(&[BattleSide::COUNT]),
        // The map manager.
        Point::keep(0xb7f874usize, "49 8b 8e 18 04 00 00 e8 30 09 c6 ff", "map manager pause").uses(&[InGameIdler::PAUSE]),
        Point::keep(0x7e01cdusize, "48 8b 49 50", "pause owner").uses(&[PauseState::MANAGER]),
        Point::keep(0x82205cusize, "8b 5e 2c 8d 45 fe 83 f8 41 77 60", "map mode").uses(&[InGameIdler::MODE]),
        Point::keep(0x6ec52eusize, "8b 47 2c 3b c6 74 0d 83 fe 49 74 08 83 f8 49 74 03 89 47 30 89 77 2c", "map mode change")
            .uses(&[InGameIdler::MODE, InGameIdler::PREVIOUS_MODE]),
        // Classes, where their constructors set them.
        Point::keep(0x1a20aeusize, "48 8d 05 8b 04 aa 01 48 89 03", "army class").uses(&[classes::ARMY]),
        Point::keep(0x909600usize, "48 8d 05 d9 11 3c 01 48 89 03", "fleet class").uses(&[classes::FLEET]),
        Point::keep(0x8032deusize, "48 8d 05 7b 51 4b 01 48 89 06", "map manager class").uses(&[classes::MAP_MANAGER]),
        // Returning to the main menu: the question's answer sets the flag,
        // the map manager's frame acts on it.
        Point::keep(0x11bde0busize, "48 8b 83 b8 01 00 00 c6 83 14 01 00 00 01 c6 80 e9 12 00 00 01", "return to main menu answer")
            .uses(&[InGameIdler::RETURN]),
        Point::keep(0x815c9fusize, "41 80 bd e9 12 00 00 00", "return to main menu").uses(&[InGameIdler::RETURN]),
        // The player's pause key, resuming: refused past the end date
        // unless the player plays on (docs/game/day/time.md).
        Point::keep(0x8105bbusize, "8b 05 67 1d 7b 01 39 87 d0 1d 00 00 7e 0d 80 bf d8 1d 00 00 00 0f 84 25 02 00 00", "resume past the end date")
            .uses(&[END_DATE, World::DATE, World::PLAY_ON]),
        // The same, with no country to play: refused unless the game lets
        // an observer run time.
        Point::keep(
            0x8105d6usize,
            "80 bf 66 1e 00 00 07 75 12 80 bf 6f 1e 00 00 00 74 09 0f b6 87 6f 1e 00 00 eb 07 0f b6 87 67 1e 00 00 84 c0 75 0c              38 87 dc 74 00 00 0f 84 f3 01 00 00",
            "resume with no country",
        )
        .uses(&[World::PLAYER_KIND, World::OBSERVE as usize, World::IN_VIEW_VALID, World::PLAYER + 7, World::OBSERVER_RUNS_TIME]),
        // A province's snapshot (docs/game/provinces/provinces.md). The province
        // writer in saves: its name.
        Point::keep(0x9d6fb0usize, "49 8b 5f 28 48 83 c3 10", "province name").uses(&[Province::GEOMETRY, ProvinceGeometry::NAME]),
        // The has_terrain trigger compares the province's terrain; the
        // map finds a terrain by its key among its terrains.
        Point::keep(0xcd915eusize, "48 8b 54 0a 28 48 8b 47 68 48 39 42 30", "province terrain").uses(&[Province::GEOMETRY, ProvinceGeometry::TERRAIN_TYPE]),
        Point::keep(0x88a10ausize, "4c 8b b1 58 07 00 00 33 db 48 8b a9 60 07 00 00", "map terrains").uses(&[Map::TERRAINS, Map::TERRAINS + 8]),
        Point::keep(0x88a139usize, "48 81 c1 18 01 00 00", "terrain name").uses(&[Terrain::NAME]),
        // The fort's defense: the level left while mothballed, or the
        // level.
        Point::keep(0xa0e890usize, "80 b9 f4 08 00 00 02 75 08 8b 81 dc 2d 00 00 eb 06 8b 81 e0 2d 00 00", "province fort level")
            .uses(&[Province::MOTHBALL, Province::MOTHBALLED as usize, Province::FORT_LEVEL_MOTHBALLED, Province::FORT_LEVEL]),
        // Whether a province has a building: the slot at the building's
        // index holds a building whose index is not 0.
        Point::keep(
            0x26a3dfusize,
            "4c 8b 8c 0a b0 03 00 00 48 8b 84 0a b8 03 00 00 49 2b c1 48 c1 f8 04 44 3b c0 7d 13 41 8b c0 48 03 c0 49 8b 04 c1 83 78 14 00",
            "province buildings",
        )
        .uses(&[Province::BUILDINGS, Province::BUILDINGS + 8, Building::INDEX]),
        // The building database finds a building by its key.
        Point::keep(0x1e5ea0usize, "48 8b 33 48 8b d7 48 8d 4e 28", "building name").uses(&[Building::NAME]),
        // The country writer in saves: each kind's unit type by its key,
        // for the seven kinds, in the order of the kinds' tokens.
        Point::keep(
            0x2e0191usize,
            "8b d7 49 8d 8f 48 0d 00 00 e8 81 de e3 ff 48 8b 08 e8 99 79 f8 ff 4c 8b c0 45 33 c9 41 8b d5 48 8b ce e8 08 7f 42 01 ff c7 83 ff 07",
            "country unit types",
        )
        .uses(&[Country::UNIT_TYPES, Country::UNIT_KINDS]),
        Point::keep(0x267b40usize, "48 8d 41 60 c3", "unit type name").uses(&[UnitType::NAME]),
        // infantry, cavalry, artillery, heavy_ship (these four in data),
        // light_ship, galley, transport.
        Point::keep(0x1dc2380usize, "81 27 00 00 80 27 00 00 82 27 00 00 84 27 00 00", "unit kind tokens"),
        Point::keep(
            0x2c7341usize,
            "66 0f 6f 05 37 b0 af 01 48 8d 0d 8c 39 19 02 f3 0f 7f 05 88 39 19 02 c7 05 8e 39 19 02 85 27 00 00 \
             c7 05 88 39 19 02 87 27 00 00 c7 05 82 39 19 02 86 27 00 00",
            "unit kind tokens",
        ),
        Point::keep(0xad8c5eusize, "48 8d 05 cb ab 20 01 48 89 01", "unit type class").uses(&[classes::UNIT_TYPE]),
        // Questions and offers (docs/game/diplomacy/questions-and-offers.md).
        // Removing a pending event: the world's array, each record's id.
        Point::keep(
            0x7570b8usize,
            "4c 63 81 ac 1e 00 00 33 ed 4c 8b f1 45 85 c0 0f 8e 82 01 00 00 4c 8b 91 a0 1e 00 00 45 33 c9 49 8d 42 24 0f 1f 44 00 00 \
             39 10 74 16 ff c5 49 ff c1 48 83 c0 28",
            "pending events",
        )
        .uses(&[World::PENDING_EVENT_COUNT, World::PENDING_EVENTS, PendingEvent::ID, PendingEvent::SIZE]),
        // Adding one: the event, its scope, the deadline and the id.
        Point::keep(
            0x757058usize,
            "49 63 c0 48 8d 0c 80 48 8b 45 08 48 8d 14 c8 41 8d 40 01 89 45 14 8b 44 24 28 89 42 08 4c 89 22 48 8b 44 24 30 48 89 42 10 \
             4c 89 72 18 8b 44 24 40 89 42 20 89 7a 24",
            "pending event record",
        )
        .uses(&[PendingEvent::EVENT, PendingEvent::DEADLINE, PendingEvent::ID]),
        // The map manager asking each popup whether it stays.
        Point::keep(0x6ea4e7usize, "49 8b 5c 24 78 48 85 db 74 58 48 8b 75 f7 48 8b 0b 48 8b 01 ff 50 18", "popups")
            .uses(&[InGameIdler::POPUPS, InGameIdler::POPUP_UPDATE]),
        // Adding a popup walks the list for one of its kind.
        Point::keep(
            0x6ecb14usize,
            "48 8b 5e 78 48 85 db 74 1c 0f 1f 00 48 8b 0b 48 8b 01 ff 50 08 84 c0 75 60 48 8b 43 10 48 8b d8 48 85 c0 75 e7",
            "map manager popups",
        )
        .uses(&[InGameIdler::POPUPS + list::HEAD, list::ITEM, list::NEXT]),
        // A popup that closes while the list is being walked is marked to go
        // later.
        Point::keep(0x6ea583usize, "41 80 bc 24 8c 00 00 00 00 74 06 c6 41 18 01", "popup gone").uses(&[InGameIdler::POPUPS + list::CHANGING, list::REMOVED]),
        // The event window's constructor: its class, the event, the scope,
        // the pending event's id, open.
        Point::keep(
            0x10b9b3busize,
            "48 8d 05 b6 f5 c9 00 48 89 03 48 8d 05 94 f5 c9 00 48 89 43 08 c7 43 30 ff ff ff ff 33 f6 48 89 73 38 48 89 7b 40 \
             4c 89 7b 48 48 8d 4b 50 49 8b d6 e8 2f 5b 01 ff 90 8b 45 60 89 83 20 01 00 00 40 88 b3 24 01 00 00",
            "event window",
        )
        .uses(&[classes::EVENT_WINDOW, EventWindow::EVENT, EventWindow::SCOPE, EventWindow::PENDING, EventWindow::OPEN]),
        // Choosing an option logs the event's id, and closes the window.
        Point::keep(0x10bc44cusize, "48 8b 56 48 48 83 c2 20", "event id").uses(&[EventWindow::EVENT, Event::NAME]),
        Point::keep(0x10bc54busize, "c6 86 24 01 00 00 00", "event window closed").uses(&[EventWindow::OPEN]),
        // The event window's title and options.
        Point::keep(0x10ba2bfusize, "49 8b 57 48 48 81 c2 e0 07 00 00", "event title").uses(&[EventWindow::EVENT, Event::TITLE]),
        Point::keep(0x6f2778usize, "48 8b 80 98 07 00 00 48 2b 87 90 07 00 00 48 c1 f8 03", "event options").uses(&[Event::OPTIONS + 8, Event::OPTIONS]),
        Point::keep(0x10bb6a8usize, "48 8d 97 88 00 00 00 48 8d 4d b8 e8 c8 9b fd fe", "event option text").uses(&[EventOption::NAME]),
        // A popup that goes leaves the open dialogs too.
        Point::keep(0x6ea5deusize, "49 8b 8c 24 70 03 00 00 48 85 c9 74 79 0f 1f 44 00 00 48 39 39 74 0e", "open dialogs").uses(&[InGameIdler::OPEN_DIALOGS]),
        // In-game frame drawing checks whether the in-game menu window is open.
        Point::keep(0x81892dusize, "49 8b 87 f0 12 00 00 80 b8 f5 00 00 00 00", "in-game menu open check")
            .uses(&[InGameIdler::MENU, super::GuiWindow::OPEN]),
        Point::keep(InGameIdler::TAKE_WINDOW_OFF, "40 53 48 83 ec 20 48 8b d9 48 8b 89 90 00 00 00 48 85 c9", "take a window off the map manager's windows")
            .uses(&[InGameIdler::WINDOWS]),
        Point::keep(0x5cc282usize, "80 bf 81 74 00 00 00", "ironman exit save checks cloud flag").uses(&[World::CLOUD_IRONMAN]),
        Point::keep(ARMY_STRENGTH, "44 88 4c 24 20 4c 89 44 24 18 48 89 4c 24 08 55", "army strength evaluation"),
        Point::keep(MAP_DISTANCE_SQ, "40 53 48 81 ec 80 00 00 00 41 8b d8 4c 8b da 44", "squared map distance between two points"),
        Point::keep(IS_SEPARATED, "48 83 ec 28 48 8b 82 60 05 00 00 48 39 81 60 05 00 00", "province capital separation predicate"),
        Point::keep(PROVINCE_SEA_DIST, "4c 89 4c 24 20 4c 89 44 24 18 48 89 54 24 10 48", "province land/sea distance"),
        Point::keep(MAKE_NAMES, "48 89 4c 24 08 55 56 57 41 54 41 55 41 56 41 57", "the map's names made"),
        Point::keep(
            0xd1a671usize,
            "48 8b 05 00 58 62 01 4c 8b a0 b0 1c 00 00 4c 8b b0 a8 1c 00 00 49 81 c6 10 2e 00 00",
            "world province vector bounds",
        )
        .uses(&[WORLD, World::PROVINCES + 8, World::PROVINCES, Province::SIZE]),
        Point::keep(0x3528e4usize, "49 8b 8a 10 15 00 00 49 8b 82 18 15 00 00", "country relations vector bounds")
            .uses(&[Country::RELATIONS, Country::RELATIONS + 8]),
        Point::keep(0x1067e9usize, "4c 8b 05 e0 1a 25 02", "zero strength constant").uses(&[ZERO_STRENGTH_CONST]),
        Point::keep(STATIC_LOGGER_INIT, "48 83 ec 28 65 48 8b 04 25 58 00 00 00 ba 08 00", "OOS static logger singleton"),
        Point::keep(REBUILD_PROVINCE_MODIFIERS, "48 89 5c 24 10 57 b8 90 24 00 00 e8 e0 a2 03 01", "rebuild province modifiers"),
        Point::keep(0x2ca75eusize, "49 8d 8e f8 14 00 00 e8 e6 f3 fb ff", "country embedded diplomacy sub-object").uses(&[Country::DIPLOMACY]),
        Point::keep(0xaedf36usize, "48 8b ba 10 02 00 00 48 63 82 1c 02 00 00", "special unit modifiers array")
            .uses(&[Country::SPECIAL_MODS, Country::SPECIAL_MODS_COUNT]),
        Point::keep(0x941f45usize, "4c 8b b6 a0 08 00 00", "province colonial region").uses(&[Province::COLONIAL_REGION]),
        Point::keep(0x9fa1adusize, "4c 8b 89 a0 00 00 00 48 8b 81 a8 00 00 00", "province core history vector bounds")
            .uses(&[Province::CORE_HISTORY, Province::CORE_HISTORY + 8]),
        Point::keep(0x9fa1dbusize, "48 8b 51 58 48 c1 ea 20", "history entry tag offset").uses(&[Province::HISTORY_ENTRY_TAG]),
        Point::keep(0x9fa1ffusize, "44 8b 58 10 49 8b ca 45 89 1a", "history entry date offset").uses(&[Province::HISTORY_ENTRY_DATE]),
        Point::keep(0x93d77fusize, "48 83 c3 08 48 39 18 0f 84 3f 02 00 00 83 3b 01", "country modifiers calculating state check")
            .uses(&[CountryModifiers::STATE]),
        Point::keep(
            SUPPLY_LIMIT,
            "48 89 5c 24 18 48 89 54 24 10 48 89 4c 24 08 55 56 57 41 54 41 55 41 56 41 57 48 8d 6c 24 e0 48 81 ec 20 01 00 00",
            "province supply limit getter",
        ),
        Point::keep(PROVINCE_FORT_ZOC, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 48", "province fort zone of control"),
        Point::keep(UNIT_HAS_MODIFIER, "48 89 5c 24 08 48 89 74 24 10 4c 89 4c 24 20 55", "unit boolean modifier check"),
        Point::keep(0xd4535busize, "ff 90 18 01 00 00 84 c0", "unit locked-in-movement vtable slot").uses(&[Unit::LOCKED_IN_MOVE_SLOT]),
        Point::method(classes::ARMY, Unit::LOCKED_IN_MOVE_SLOT, 0xd4f2a0, "army movement lock method"),
        Point::keep(0xd4f2a0usize, "0f b6 81 02 02 00 00 c3", "army movement lock getter").uses(&[Unit::MOVEMENT_LOCKED]),
        Point::method(classes::FLEET, Unit::LOCKED_IN_MOVE_SLOT, 0x90f210, "fleet movement lock method"),
        Point::keep(
            0x90f210usize,
            "40 53 48 83 ec 20 80 b9 02 02 00 00 00 75 32 48 8b 99 18 02 00 00 48 85 db 74 1e 0f 1f 44 00 00 48 8b 0b 48 8b 01 ff 90 18 01 00 00",
            "fleet movement lock getter",
        )
        .uses(&[Unit::MOVEMENT_LOCKED, Unit::ABOARD, Unit::LOCKED_IN_MOVE_SLOT]),
        Point::keep(SCOPE_DESTROY, "48 89 5c 24 08 57 48 83 ec 20 48 8b 99 c0 00 00 00 48 8b f9 48 85 db", "scope destructor"),
        Point::keep(SCOPE_COPY, "48 89 5c 24 18 48 89 4c 24 08 55 56 57 41 54 41 55 41 56 41 57 48 83 ec 20 48 8b ea 48 8b f1 c7 41 08 65 01", "scope copy"),
    ]
}
