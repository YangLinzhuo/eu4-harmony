//! Strongly typed handles for countries (`CCountry`) and their directly
//! referenced sub-objects (`CReligion`, `CTechGroup`, `CTechnology`,
//! `CCountryDiplomacy`).
use crate::{
    layout::{InlineArray, NativeMap, NativeObject, NativeString, PtrCArray, PtrList, PtrVec, StructVec, ValList, ValVec},
    memory::Memory,
    objects::{
        campaign::{globals, Tag},
        province::{Culture, ModifierSet, Province},
        world::World,
    },
    points::Point,
};
use eu4_harmony_core_base::Result;
use eu4_harmony_core_macros::native_object;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};

const UNIT_KINDS: usize = 7;
const INCOME_CATEGORIES: usize = 19;
const EXPENSE_CATEGORIES: usize = 38;

native_object! {
    /// A religion (`CReligion`, pointed to by [`Country::STATE_RELIGION`] and [`Province::RELIGION`]).
    pub struct Religion {
        /// One-based index among religions (`i32`).
        index: i32 @ 0x70,
        /// Save/script token ID (`u32`).
        token: u32 @ 0xd0,
        /// Papacy object pointer (`0` for religions without one).
        papacy: usize @ 0x578,
    }
}

native_object! {
    /// The global religions database (`globals::RELIGIONS`).
    pub struct ReligionDatabase {
        /// Current Empire religion (`CReligion*`).
        mut hre: Option<Religion> @ 0x60,
        /// Current Empire heretic religion (`CReligion*`).
        mut hre_heretic: Option<Religion> @ 0x68,
        /// Initial Empire religion from game definitions (`CReligion*`).
        mut original_hre: Option<Religion> @ 0x70,
        /// Initial Empire heretic religion from game definitions (`CReligion*`).
        mut original_hre_heretic: Option<Religion> @ 0x78,
    }
}

impl ReligionDatabase {
    /// Reads the live global religions database pointer from [`globals::RELIGIONS`].
    #[inline]
    pub fn current(m: &Memory) -> Result<Option<Self>> {
        Ok(Self::from_addr(m.ptr(m.at(globals::RELIGIONS))?))
    }
}

native_object! {
    /// A technology group (`CTechGroup`, pointed to by [`Country::TECH_GROUP`]).
    pub struct TechGroup {
        /// Zero-based technology group index (`i32`).
        index: i32 @ 0x34,
        /// Nonzero when countries in this tech group count as primitive; kept as
        /// raw `u8` (rather than `bool`) so exact-byte cache fingerprints
        /// (`nationalism_timeout`) preserve bit-for-bit equality.
        primitive: u8 @ 0x178,
    }
}

native_object! {
    /// A country's technology object (`CTechnology`, pointed to by [`Country::TECHNOLOGY`]).
    pub struct Technology {
        /// Technology levels vector (`std::vector<i32>`, indexed by category).
        sub levels: ValVec<i32> @ 0x128,
    }
}

impl Technology {
    /// Global RVA of the administrative technology category index (`i32`).
    pub const ADM: usize = 0x2340000;
    /// Global RVA of the diplomatic technology category index (`i32`).
    pub const DIP: usize = 0x233fffc;
    /// Global RVA of the military technology category index (`i32`).
    pub const MIL: usize = 0x233fff8;
}

native_object! {
    /// A monarch's dynasty (`Person::DYNASTY`).
    pub struct Dynasty {
        /// Dynasty name (`std::string`).
        sub name: NativeString @ 0x08,
    }
}

impl Dynasty {
    /// Vtable offset of the method answering whether this is a real dynasty.
    pub const VALID: usize = 8;
}

native_object! {
    /// A ruler, heir, or consort (`CMonarch`).
    pub struct Person {
        /// Given name including regnal number (`std::string`).
        sub given_name: NativeString @ 0x28,
        /// Administrative skill (`i32`).
        adm: i32 @ 0x48,
        /// Diplomatic skill (`i32`).
        dip: i32 @ 0x4c,
        /// Military skill (`i32`).
        mil: i32 @ 0x50,
        /// Culture definition pointer.
        culture: Option<Culture> @ 0x60,
        /// Dynasty pointer.
        dynasty: Option<Dynasty> @ 0x68,
        /// Birth date (`i32`).
        birth: i32 @ 0x70,
    }
}

impl Person {
    /// Vtable offset of the method answering whether this is a present person (not null monarch).
    pub const PRESENT: usize = 0x58;
}

native_object! {
    /// An idea group definition.
    pub struct IdeaGroup {
        /// Nonzero for national ideas, which take no idea group slot.
        free: bool @ 0x568,
        /// Token ID whose type name is the idea group key (`u32`).
        token: u32 @ 0x56c,
    }
}
impl IdeaGroup {
    /// Vector of idea definition pointers.
    pub const IDEAS: usize = 0x30;
}

native_object! {
    /// A military leader: general, admiral, conquistador, or explorer (`CLeader`).
    pub struct Leader {
        /// ID type (`u32`, always [`Self::TYPE`]).
        id: u32 @ 0x10,
        /// ID number (`u32`).
        number: u32 @ 0x14,
        /// Leader display name (`std::string`).
        sub name: NativeString @ 0x20,
        /// Leader kind (`i32`: `0` general, `1` admiral, `2` conquistador, `3` explorer).
        kind: i32 @ 0x40,
        /// Siege skill (`i32`).
        siege: i32 @ 0x44,
        /// Maneuver skill (`i32`).
        maneuver: i32 @ 0x48,
        /// Fire skill (`i32`).
        fire: i32 @ 0x4c,
        /// Shock skill (`i32`).
        shock: i32 @ 0x50,
        /// Unit currently led by this leader (`CUnit*`).
        unit: Option<Unit> @ 0x58,
    }
}

impl Leader {
    /// Vtable offset of the method answering whether this is a real leader (the
    /// game's null leader answers false).
    pub const REAL: usize = 0x50;
    /// ID type value stored at [`Self::ID`] for every leader.
    pub const TYPE: u32 = 49;

    /// Calls `CLeader::IsReal` directly through the vtable without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a live, readable `CLeader` on the game's simulation thread.
    #[inline(always)]
    pub unsafe fn is_real_raw(self) -> Option<bool> {
        let method = unsafe { self.vslot_raw(Self::REAL)? };
        let is_real: unsafe extern "C" fn(usize) -> u8 = unsafe { std::mem::transmute(method) };
        Some(unsafe { is_real(self.addr()) != 0 })
    }
}

native_object! {
    /// A mercenary company.
    pub struct MercenaryCompany {
        /// Owned leader pointer (`CLeader*`, null leader, or null).
        mut leader: Option<Leader> @ 0x48,
    }
}

native_object! {
    /// Top-level country AI controller (`CAIKing`).
    pub struct AiKing {
        /// Working child agents (`list` of agent pointers).
        #[cfg(feature = "dev")]
        addr children @ 0x40,
        /// Agents retired since the last update (`list` of agent pointers).
        addr retired @ 0xac8,
        /// Agents started by this king (`list` of agent pointers).
        addr agents @ 0xc50,
    }
}

native_object! {
    /// Static definition of an opinion modifier (`OpinionModifier::TYPE`).
    pub struct OpinionModifierType {
        /// Opinion modifier key (`std::string`, e.g. `aggressive_expansion`).
        sub key: NativeString @ 0x10,
    }
}

native_object! {
    /// An opinion modifier toward another country.
    pub struct OpinionModifier {
        /// Opinion modifier type definition pointer.
        r#type: Option<OpinionModifierType> @ 0x10,
        /// Current opinion contribution (`i32` thousandths).
        value: i32 @ 0x20,
    }
}

native_object! {
    /// A subject type definition (`common/subject_types`).
    pub struct SubjectType {
        /// Subject type key (`std::string`, e.g. `vassal`).
        sub key: NativeString @ 0x10,
    }
}

native_object! {
    /// A subject-overlord dependency relation.
    pub struct SubjectRelation {
        /// Subject type definition pointer.
        r#type: Option<SubjectType> @ 0x40,
    }
}

native_object! {
    /// An active war (`CWar`).
    pub struct War {
        /// War display name (`std::string`).
        sub name: NativeString @ 0x28,
        /// Attacker country tags (`std::vector<Tag>`, leader first).
        sub attackers: ValVec<Tag> @ 0x48,
        /// Defender country tags (`std::vector<Tag>`, leader first).
        sub defenders: ValVec<Tag> @ 0x78,
    }
}

native_object! {
    /// One participating country on a battle or siege side.
    pub struct BattleCountry (size = 0x20) {
        /// Participant tag, including rebel factions.
        tag: Tag @ 0x10,
    }
}

native_object! {
    /// One side in an active battle.
    pub struct BattleSide {
        /// Participating units (`list` of `CUnit*`).
        sub units: PtrList<Unit> @ 0xe8,
        /// Unit count (`i32`).
        count: i32 @ 0xf8,
        /// Participating countries in game order.
        sub countries: StructVec<BattleCountry> @ 0x100,
    }
}

native_object! {
    /// An active battle (`CBattle`).
    pub struct Battle {
        /// The two participating sides (`[Option<BattleSide>; 2]`, winner first once settled).
        sub sides: InlineArray<Option<BattleSide>, 2> @ 0x20,
        /// Province where the battle or siege takes place.
        province: Option<Province> @ 0x30,
        /// Nonzero once the battle result is settled.
        settled: bool @ 0x44,
    }
}

native_object! {
    /// An active siege (`CSiege`).
    pub struct Siege {
        /// Nonzero while a fort assault is in progress.
        assault: bool @ 0x74,
    }
}

impl Siege {
    /// Vtable offset of `CSiege` slot `+0x70` (`0x2192d0`): answers whether a
    /// besieging unit may move out (`assault == 0`).
    pub const ALLOWS_MOVEMENT: usize = 0x70;
}

native_object! {
    /// Stack-built options passed to `functions::ROUTE_QUERY` (`0x48` bytes).
    pub struct RouteOptions (size = 0x48) {
        /// Single-hop shortcut flag byte (`u8`); multi-flag callers may also
        /// initialize `+0x09` alongside it via `0x0101u16`.
        mut one_hop: u8 @ 0x08,
        /// When nonzero, `0xd45250` copies and reads the unit's existing route
        /// backwards for fort-ZoC checks (set when appending after a locked
        /// step or queued route).
        mut read_route: u8 @ 0x09,
        /// Maximum step limit (`i32`, `-1` for unlimited).
        mut limit: i32 @ 0x0c,
        /// Country tag whose access rules apply (`Tag`).
        mut tag: Tag @ 0x14,
    }
}

impl RouteOptions {
    /// Raw tag bits naming no country (`---`).
    pub const NO_TAG: u64 = 0x2d2d2d;
}

native_object! {
    /// A built-in modifier type record (`0x60` bytes, `ModifierType::TYPES`).
    pub struct ModifierType (size = 0x60) {
        /// Modifier key (`std::string`).
        sub key: NativeString @ 0x00,
        /// Modifier index (`i32`).
        index: i32 @ 0x54,
    }
}

impl ModifierType {
    /// Global vector (`begin`, `end`) of built-in modifier type records.
    pub const TYPES: usize = 0x2358080;
}

native_object! {
    /// A historical age (`World::AGE`, `AgeAbility::AGE`).
    pub struct Age {
        /// Age key (`std::string`, e.g. `age_of_discovery`).
        sub key: NativeString @ 0x10,
    }
}

native_object! {
    /// An active age ability (`AgeAbility::DATABASE_LIST`).
    pub struct AgeAbility {
        /// Index among all ages' abilities (`i32`).
        index: i32 @ 0x10,
        /// Owning age pointer.
        age: Option<Age> @ 0x18,
        /// Ability key (`std::string`, e.g. `ab_justified_wars`).
        sub key: NativeString @ 0x98,
    }
}

impl AgeAbility {
    /// Offset of the database's vector of every age's abilities.
    pub const DATABASE_LIST: usize = 0x60;
}

native_object! {
    /// A scripted named modifier (`Country::NAMED_MODIFIERS`, `Province::NAMED_MODIFIERS`).
    pub struct NamedModifier {
        /// Modifier set granted by this named modifier (`CModifierSet*`).
        set: Option<ModifierSet> @ 0x30,
        /// Expiration date (`i32`; `<= Self::NEVER` when permanent).
        expires: i32 @ 0x44,
        /// Nonzero when the modifier does not expire.
        permanent: bool @ 0x4a,
        /// Nonzero when hidden by script.
        hidden: bool @ 0x4b,
    }
}

impl NamedModifier {
    /// Date threshold (`1.1.1`) at or below which a named modifier never expires.
    pub const NEVER: i32 = 0x29c77f8;
}

native_object! {
    /// A regiment or ship unit type.
    pub struct UnitType {
        /// Unit kind index (`i32`, `0..Country::UNIT_KINDS`).
        kind: i32 @ 0x10,
        /// Full-strength value (`i32` fixed-point).
        max_strength: i32 @ 0x58,
        /// Unit type key (`std::string`, e.g. `western_medieval_infantry`).
        sub name: NativeString @ 0x60,
    }
}

native_object! {
    /// A regiment of an army or a ship of a fleet.
    pub struct Regiment {
        /// Regiment ID type (`u32`).
        id: u32 @ 0x10,
        /// Regiment ID number (`u32`).
        number: u32 @ 0x14,
        /// Regiment unit type (`CUnitType*`).
        r#type: Option<UnitType> @ 0x20,
        /// Current strength (`i32` fixed-point).
        strength: i32 @ 0x28,
        /// Current morale (`i32` fixed-point).
        morale: i32 @ 0x2c,
        /// Regiment name (`std::string`).
        sub name: NativeString @ 0x68,
    }
}

native_object! {
    /// An army or fleet (`CUnit`).
    pub struct Unit {
        /// Embedded ID holder registered in the game's ID lookup table.
        addr id_holder @ 0x10,
        /// Persistent unit ID (`u64`).
        id: u64 @ 0x20,
        /// Regiments or ships in this unit (`std::vector<CRegiment*>`).
        sub regiments: PtrVec<Regiment> @ 0x30,
        /// Army this unit is attached to (`CUnit*`).
        attached_to: Option<Unit> @ 0x50,
        /// Units attached to this army (`list` of `CUnit*`).
        sub followers: PtrList<Unit> @ 0x58,
        /// Active task-side context pointers (`[usize; 2]`).
        sub contexts: InlineArray<usize, 2> @ 0x98,
        /// Additional active task-side contexts (`std::vector`).
        addr context_vector @ 0xa8,
        /// Active battle pointer (`None` when not in battle).
        battle: Option<Battle> @ 0xc0,
        /// Active siege pointer (`None` when not besieging).
        siege: Option<Siege> @ 0xc8,
        /// Owning country tag (`Tag`).
        owner: Tag @ 0xd0,
        /// Assigned military leader (`CLeader*`, or null leader / null).
        leader: Option<Leader> @ 0xd8,
        /// Province the unit is currently in (`CProvince*`).
        location: Option<Province> @ 0xe8,
        /// Planned movement path (`list` of province IDs `i32`).
        sub path: ValList<i32> @ 0x100,
        /// Current task pointer (`globals::IDLE_TASK` or null when idle).
        task: usize @ 0x1f8,
        /// Nonzero once movement into the next province is locked.
        movement_locked: bool @ 0x202,
        /// Retreating flags (`[bool; 2]`).
        sub retreating: InlineArray<bool, 2> @ 0x203,
        /// Nonzero when exiled (black-flagged).
        exiled: bool @ 0x207,
        /// Nonzero when attached to transports for automatic embarkation.
        to_transport: bool @ 0x20d,
        /// On an army: carrying fleet (`Option<Unit>`); on a fleet: `aboard()` (`PtrList<Unit>`).
        fleet: Option<Unit> @ 0x218,
        /// Nonzero when a fleet is set to automatic transport.
        auto_transport: bool @ 0x280,
        /// Nonzero when a fleet is mothballed.
        mothballed: bool @ 0x281,
    }
}

impl Unit {
    /// On a fleet, the same offset as [`Self::FLEET`] holds the `list` of armies aboard.
    pub const ABOARD: usize = Self::FLEET;
    /// Vtable offset of the maintenance cost method `(unit, out)` on `ARMY` and `FLEET`.
    pub const MAINTENANCE: usize = 0xb8;
    /// Vtable offset of `CUnit::IsLockedInMovement` on `ARMY` (`0xd4f2a0`) and `FLEET` (`0x90f210`).
    pub const LOCKED_IN_MOVE_SLOT: usize = 0x118;
    /// Vtable offset of `CArmy::CanEnter` on `ARMY`.
    pub const CAN_ENTER: usize = 0x120;
    /// Vtable offset of `CArmy::GetMilitaryTag` on `ARMY`.
    pub const MILITARY_TAG: usize = 0x138;
    /// Vtable offset of `CUnitMission::GetType` (`0x50`).
    pub const MISSION_KIND_SLOT: usize = 0x50;
    /// Task vtable offsets that idle tasks share with `classes::IDLE_TASK`.
    pub const IDLE_TASK_METHODS: [usize; 3] = [Self::MISSION_KIND_SLOT, 0x78, 0x80];

    /// Typed view of the `list` of armies aboard a fleet (`+0x218`).
    #[inline(always)]
    pub const fn aboard(self) -> PtrList<Unit> {
        match self.addr().checked_add(Self::ABOARD) {
            Some(addr) => match core::num::NonZeroUsize::new(addr) {
                Some(nz) => PtrList::new(nz),
                None => panic!("unit aboard list address is null"),
            },
            None => panic!("unit aboard list address overflow"),
        }
    }

    /// Calls `CUnit::IsLockedInMovement` directly through the vtable without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a live, readable army `CUnit` on the simulation thread.
    #[inline(always)]
    pub unsafe fn is_locked_in_move_raw(self) -> Option<bool> {
        let method = unsafe { self.vslot_raw(Self::LOCKED_IN_MOVE_SLOT)? };
        let locked_fn: unsafe extern "C" fn(usize) -> u8 = unsafe { std::mem::transmute(method) };
        Some(unsafe { locked_fn(self.addr()) != 0 })
    }

    /// Calls `CArmy::GetMilitaryTag` directly through the vtable without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a live, readable army `CUnit` on the simulation thread.
    #[inline(always)]
    pub unsafe fn military_tag_raw(self) -> Option<Tag> {
        let method = unsafe { self.vslot_raw(Self::MILITARY_TAG)? };
        let get_tag: unsafe extern "C" fn(usize, *mut u64) -> *mut u64 = unsafe { std::mem::transmute(method) };
        let mut raw = 0u64;
        unsafe { get_tag(self.addr(), &mut raw as *mut u64) };
        Some(Tag(raw))
    }
}

native_object! {
    /// A country loan.
    pub struct Loan {
        /// Lender country tag (`---` for the bank).
        lender: Tag @ 0x20,
        /// Interest rate (`i32`, fixed-point percent).
        interest: i32 @ 0x28,
        /// Principal in whole ducats (`i32`).
        amount: i32 @ 0x2c,
        /// Due date (`i32`).
        due: i32 @ 0x30,
    }
}

native_object! {
    /// Static definition of a rebel type (`RebelFaction::TYPE`).
    pub struct RebelFactionType {
        /// Rebel type key (`std::string`).
        sub key: NativeString @ 0x18,
    }
}

native_object! {
    /// A rebel faction (`Country::REBEL_FACTIONS`).
    pub struct RebelFaction {
        /// Persistent faction ID (`u64`: type in low 32 bits, number in high 32 bits).
        id: u64 @ 0x10,
        /// Rebel type definition pointer.
        r#type: Option<RebelFactionType> @ 0x20,
        /// Localized faction name (`std::string`).
        sub name: NativeString @ 0x60,
        /// Uprising progress (`i32`, fixed-point percent).
        progress: i32 @ 0x148,
    }
}

native_object! {
    /// A church aspect or blessing (`common/church_aspects`, `Country::BLESSINGS`).
    pub struct ChurchAspect {
        /// Aspect key (`std::string`).
        sub key: NativeString @ 0x10,
        /// Cost in church power (`i32` thousandths).
        cost: i32 @ 0x358,
    }
}

native_object! {
    /// An inline entry in `Country::IDEA_GROUPS` (`0x10` bytes).
    pub struct IdeaGroupEntry (size = 0x10) {
        /// Idea group definition pointer.
        group: Option<IdeaGroup> @ 0x00,
        /// Number of ideas bought in this group (`i32`).
        count: i32 @ 0x08,
    }
}

native_object! {
    /// An inline entry in `Country::RELIGIOUS_REFORMS` (`0x20` bytes per reform group).
    pub struct ReligiousReformEntry (size = 0x20) {
        /// Reform group definition pointer (`common/religious_reforms`).
        group: usize @ 0x00,
        /// Per-reform passed flags (`std::vector<i32>`, nonzero once passed).
        sub passed: ValVec<i32> @ 0x08,
    }
}

native_object! {
    /// An inline entry in `Country::ESTATES` (`0xa8` bytes per estate).
    pub struct EstateEntry (size = 0xa8) {
        /// Estate definition pointer.
        estate: usize @ 0x10,
        /// Estate loyalty (`i32` thousandths).
        loyalty: i32 @ 0x18,
        /// Estate land share (`i32` thousandths).
        land: i32 @ 0x20,
        /// Embedded `std::map` header of granted privileges.
        sub granted: NativeMap @ 0x90,
    }
}

native_object! {
    /// A Sikh guru teaching (`Country::TEACHINGS`, inherits [`ModifierSet`]).
    pub struct GuruTeaching {
        /// Base modifier set (`CModifierSet`, whose `NAME` at `+0x158` is the teaching key).
        sub modifiers: ModifierSet @ 0x00,
        /// Monarch power category (`i32`: 0 ADM, 1 DIP, 2 MIL).
        power: i32 @ 0x178,
    }
}

impl GuruTeaching {
    /// Teaching key offset (`std::string`, inherited from [`ModifierSet::NAME`]).
    pub const KEY: usize = ModifierSet::NAME;

    /// Typed view of the teaching key (`std::string`).
    #[inline(always)]
    pub const fn key(self) -> NativeString {
        self.modifiers().name()
    }
}

native_object! {
    /// One inline entry in `CountryDiplomacy::SUBJECTS` (`0x10` bytes).
    pub struct SubjectEntry (size = 0x10) {
        /// Target country tag index (`i32`).
        target: i32 @ 0x00,
        /// Subject relation pointer.
        relation: Option<SubjectRelation> @ 0x08,
    }
}

impl SubjectEntry {
    /// Returns the entry at `index` inside a `CountryDiplomacy::SUBJECTS` buffer.
    #[inline(always)]
    pub const fn at_index(base: usize, index: usize) -> Option<Self> {
        if base == 0 {
            return None;
        }
        match index.checked_mul(Self::SIZE) {
            Some(off) => match base.checked_add(off) {
                Some(addr) => Self::from_addr(addr),
                None => None,
            },
            None => None,
        }
    }
}

native_object! {
    /// One inline diplomatic relation record in `Country::RELATIONS` (`0x48` bytes).
    pub struct CountryRelation (size = 0x48) {
        /// Owning country's diplomacy sub-object pointer (`CCountryDiplomacy*`).
        diplomacy: Option<CountryDiplomacy> @ 0x00,
        /// Other country's tag (`Tag`).
        other: Tag @ 0x10,
        /// Trust toward the other country (`u8`).
        trust: u8 @ 0x1e,
        /// Favors owed (`i32` thousandths).
        favors: i32 @ 0x20,
    }
}

impl CountryRelation {
    /// Returns the relation record at `index` inside a `Country::RELATIONS` buffer.
    #[inline(always)]
    pub const fn at_index(base: usize, index: usize) -> Option<Self> {
        if base == 0 {
            return None;
        }
        match index.checked_mul(Self::SIZE) {
            Some(off) => match base.checked_add(off) {
                Some(addr) => Self::from_addr(addr),
                None => None,
            },
            None => None,
        }
    }
}

native_object! {
    /// A country's diplomacy sub-object (`CCountryDiplomacy`, embedded at [`Country::DIPLOMACY`]).
    pub struct CountryDiplomacy {
        /// Subject relation records (`SubjectEntry` inline array) pointer.
        subjects: usize @ 0x128,
        /// Number of subject relation items (`i32`).
        subject_count: i32 @ 0x134,
        /// Opinion modifier buckets by other country index (`OPINIONS_SIZE`-byte items).
        opinions: usize @ 0x308,
        /// Number of opinion modifier buckets (`i32`).
        opinions_items: i32 @ 0x314,
    }
}

impl CountryDiplomacy {
    pub const OPINIONS_SIZE: usize = 0x18;
    pub const OPINIONS_LIST: usize = 8;
    pub const OPINIONS_COUNT: usize = 0x14;
}

native_object! {
    /// Embedded country modifier cache (`CCountryModifiers`, at `country + 0x28c8`,
    /// inside [`CountryCachedData::MODIFIERS`]).
    pub struct CountryModifiers {
        /// Calculation state (`i32`: `0` empty/reset, `1` calculating, `2` ready).
        state: i32 @ 0x00,
        /// Primary embedded modifier set (`CModifierSet`).
        sub own: ModifierSet @ 0x08,
        /// Legitimacy effects modifier set (`CModifierSet`).
        sub legitimacy_effects: ModifierSet @ 0x2f08,
        /// Secondary legitimacy effects modifier set for low republican tradition (`CModifierSet`).
        sub legitimacy_effects_second: ModifierSet @ 0x2fc8,
        /// Copied modifier sets added to [`Self::OWN`] (`std::vector<CModifierSet*>`).
        sub copies: PtrVec<ModifierSet> @ 0x6440,
    }
}

static WAITING_MODIFIERS_COUNT: AtomicUsize = AtomicUsize::new(0);
static WAITING_MODIFIERS_OWNERS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

impl CountryModifiers {
    /// Records that the modifier-leak repair holds deferred sets waiting for
    /// `mods`'s destructor (`0x93ae10`) to run.
    pub fn mark_waiting(mods: usize) {
        let mut owners = WAITING_MODIFIERS_OWNERS.lock().unwrap_or_else(|e| e.into_inner());
        if !owners.contains(&mods) {
            owners.push(mods);
            WAITING_MODIFIERS_COUNT.fetch_add(1, Ordering::Release);
        }
    }

    /// Clears `mods` once its destructor has drained any deferred sets.
    pub fn clear_waiting(mods: usize) {
        if WAITING_MODIFIERS_COUNT.load(Ordering::Acquire) == 0 {
            return;
        }
        let mut owners = WAITING_MODIFIERS_OWNERS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = owners.iter().position(|&m| m == mods) {
            owners.swap_remove(pos);
            WAITING_MODIFIERS_COUNT.fetch_sub(1, Ordering::Release);
        }
    }

    /// Returns whether the modifier-leak repair currently holds deferred sets
    /// waiting for `mods`'s destructor. Uses a single atomic check when no
    /// modifiers anywhere are waiting.
    #[inline]
    pub fn has_waiting(mods: usize) -> bool {
        if WAITING_MODIFIERS_COUNT.load(Ordering::Acquire) == 0 {
            return false;
        }
        let owners = WAITING_MODIFIERS_OWNERS.lock().unwrap_or_else(|e| e.into_inner());
        owners.contains(&mods)
    }
}

native_object! {
    /// Embedded country cached-modifier wrapper (`CCountryCachedData`, at [`Country::MODIFIERS`]).
    pub struct CountryCachedData {
        /// Owning country pointer (`CCountry*`).
        owner: Option<Country> @ 0x00,
        /// Embedded modifier cache (`CCountryModifiers`, at `country + 0x28c8`).
        sub modifiers: CountryModifiers @ 0x08,
    }
}

native_object! {
    /// A country (`CCountry`).
    pub struct Country {
        /// Country tag (`Tag`).
        tag: Tag @ 0x20,
        /// Active age abilities (`std::vector<CAgeAbility*>`).
        sub age_abilities: PtrVec<AgeAbility> @ 0x30,
        /// Splendor (`i32` thousandths).
        splendor: i32 @ 0x48,
        /// Absolutism (`i32` thousandths).
        absolutism: i32 @ 0x4c,
        /// Army professionalism (`i64` fixed-point with 15 fractional bits).
        army_professionalism: i64 @ 0x50,
        /// Scripted named modifiers (`list` of `CNamedModifier*`).
        sub named_modifiers: PtrList<NamedModifier> @ 0x1f0,
        /// Special-unit modifier entries (`data` pointer).
        special_mods: usize @ 0x210,
        /// Special-unit modifier count (`i32`).
        special_mods_count: i32 @ 0x21c,
        /// Administrative monarch points (`i32`).
        power: i32 @ 0x260,
        /// Diplomatic monarch points (`i32`).
        power_dip: i32 @ 0x264,
        /// Military monarch points (`i32`).
        power_mil: i32 @ 0x268,
        /// Inline ledger table of this month's income (`[i32; INCOME_CATEGORIES]`).
        sub income: InlineArray<i32, INCOME_CATEGORIES> @ 0xab4,
        /// Inline ledger table of this month's expenses (`[i32; EXPENSE_CATEGORIES]`).
        sub expenses: InlineArray<i32, EXPENSE_CATEGORIES> @ 0xb00,
        /// Treasury in thousandths of a ducat (`i32`).
        treasury: i32 @ 0xbb0,
        /// Inflation in fixed-point percent (`i32` thousandths).
        inflation: i32 @ 0xbd4,
        /// Stability (`i32` thousandths).
        stability: i32 @ 0xbd8,
        /// Embraced institutions (`std::vector<i32>`, `1` once embraced).
        sub embraced: ValVec<i32> @ 0xc68,
        /// Prestige (`i32` thousandths).
        prestige: i32 @ 0xcf8,
        /// Whether war taxes are currently raised.
        mut war_taxes: bool @ 0xd08,
        /// Armies and fleets (`list` of `CUnit*`).
        sub units: PtrList<Unit> @ 0xd18,
        /// Currently recruited unit types (`[Option<UnitType>; UNIT_KINDS]`).
        sub unit_types: InlineArray<Option<UnitType>, UNIT_KINDS> @ 0xd48,
        /// Current manpower in men (`i32` thousandths of 1,000 men).
        manpower: i32 @ 0xdb8,
        /// Maximum manpower in men (`i32` thousandths of 1,000 men).
        max_manpower: i32 @ 0xdbc,
        /// Active loans (`list` of `CLoan*`).
        sub loans: PtrList<Loan> @ 0xde8,
        /// Used governing capacity (`i32` thousandths).
        used_governing_capacity: i32 @ 0xe2c,
        /// Army tradition (`i32` thousandths).
        army_tradition: i32 @ 0xe40,
        /// Navy tradition (`i32` thousandths).
        navy_tradition: i32 @ 0xe44,
        /// Owned rebel factions (`std::vector<CRebelFaction*>`).
        sub rebel_factions: PtrVec<RebelFaction> @ 0xe68,
        /// Corruption (`i32` thousandths).
        corruption: i32 @ 0xed0,
        /// State religion (`CReligion*`).
        state_religion: Option<Religion> @ 0xf30,
        /// Secondary / syncretic religion (`CReligion*`).
        secondary_religion: Option<Religion> @ 0xf38,
        /// Papal influence (`i32` thousandths).
        papal_influence: i32 @ 0xf50,
        /// Fervor state object pointer.
        fervor: usize @ 0xf60,
        /// Church power / aspects object pointer.
        church: usize @ 0xf68,
        /// Active blessings (`std::vector<CChurchAspect*>`).
        sub blessings: PtrVec<ChurchAspect> @ 0xf70,
        /// Patriarch authority (`i32` thousandths).
        patriarch_authority: i32 @ 0xf88,
        /// Commissioned Orthodox icon pointer.
        icon: usize @ 0xf90,
        /// Personal deity pointer (`0` for none).
        personal_deity: usize @ 0xfa0,
        /// Fetishist cult pointer.
        cult: usize @ 0xfa8,
        /// Religion currently being harmonized (`CReligion*`).
        harmonizing: Option<Religion> @ 0x1040,
        /// Religion group currently being harmonized.
        harmonizing_group: usize @ 0x1048,
        /// Monarchy legitimacy / horde unity (`i32` thousandths).
        legitimacy: i32 @ 0x1090,
        /// Republican tradition (`i32` thousandths).
        republican_tradition: i32 @ 0x1094,
        /// Mercantilism (`i32` thousandths).
        mercantilism: i32 @ 0x1098,
        /// Idea-group byte array allocated during setup (`0x283d20`).
        entry_bytes: usize @ 0x10a0,
        /// Country history linked list head (`list::HEAD`).
        history_head: usize @ 0x11c8,
        /// Primary culture pointer.
        primary_culture: Option<Culture> @ 0x1228,
        /// Current ruler (`CMonarch*`).
        ruler: Option<Person> @ 0x1280,
        /// Current heir (`CMonarch*`).
        heir: Option<Person> @ 0x1298,
        /// Current consort (`CMonarch*`).
        consort: Option<Person> @ 0x12b0,
        /// Owned province IDs array (`i32*` data pointer).
        owned: usize @ 0x1338,
        /// Number of owned provinces (`i32`).
        owned_count: i32 @ 0x1344,
        /// Devotion (`i32` thousandths).
        devotion: i32 @ 0x1430,
        /// Meritocracy (`i32` thousandths).
        meritocracy: i32 @ 0x1434,
        /// Taken idea groups (`std::vector` of `IdeaGroupEntry`).
        sub idea_groups: StructVec<IdeaGroupEntry> @ 0x1438,
        /// Passed religious reforms (`std::vector` of `ReligiousReformEntry`).
        sub religious_reforms: StructVec<ReligiousReformEntry> @ 0x1450,
        /// Active military leaders (`list` of `CLeader*`).
        sub leaders: PtrList<Leader> @ 0x1468,
        /// Capital province (`CProvince*`).
        capital: Option<Province> @ 0x14b0,
        /// Embedded diplomacy sub-object (`CCountryDiplomacy`).
        sub diplomacy: CountryDiplomacy @ 0x14f8,
        /// Relation records by other country index (`std::vector<CountryRelation>`).
        sub relations: StructVec<CountryRelation> @ 0x1510,
        /// Hostile countries array (`HOSTILE_SIZE`-byte entries).
        hostile: usize @ 0x1548,
        /// Number of hostile countries (`i32`).
        hostile_count: i32 @ 0x1554,
        /// Overlord tag (invalid when independent).
        overlord: Tag @ 0x18f0,
        /// Coalition members (`list` of `Tag`).
        sub coalition: ValList<Tag> @ 0x1928,
        /// Support-independence relations (`list` of `Tag`).
        sub support_independence: ValList<Tag> @ 0x19a0,
        /// Allies (`list` of `Tag`).
        sub allies: ValList<Tag> @ 0x19b8,
        /// Subjects (`std::vector<Tag>`).
        sub subjects: ValVec<Tag> @ 0x1a18,
        /// Estates (`std::vector` of `EstateEntry`).
        sub estates: StructVec<EstateEntry> @ 0x21b0,
        /// Head of rival node chain.
        rivals: usize @ 0x2248,
        /// Technology state (`CTechnology*`).
        technology: Option<Technology> @ 0x2440,
        /// Technology group (`CTechGroup*`).
        tech_group: Option<TechGroup> @ 0x2448,
        /// Golden era start date (`i32`).
        golden_era_start: i32 @ 0x2788,
        /// Months the golden era has been extended (`i32`).
        golden_era_months: i32 @ 0x278c,
        /// Islamic school pointer (`0` for none).
        school: usize @ 0x28b8,
        /// Embedded country cached-modifier wrapper (`CCountryCachedData`; `+0x08` is `CountryModifiers`).
        sub modifiers: CountryCachedData @ 0x28c0,
        /// Native tribe object pointer (`0` for non-natives).
        native: usize @ 0x9a78,
        /// Sikh guru teachings (`CArray` of `GuruTeaching*`).
        sub teachings: PtrCArray<GuruTeaching> @ 0x9aa8,
    }
}

impl Country {
    pub const HOSTILE_SIZE: usize = 16;
    pub const UNIT_KINDS: usize = UNIT_KINDS;
    pub const ADVISOR_SEATS: usize = 0x14e0;
    pub const ADVISOR_REAL: usize = 0x50;
    /// Three lists of active policies (administrative, diplomatic and military).
    pub const ACTIVE_POLICIES: usize = 0x140;
    pub const POLICY_LISTS: usize = 0x10;
    pub const POLICY_STRIDE: usize = 6 * size_of::<usize>();
    pub const POLICY_DEFINITION: usize = 0x10;
    pub const ACTIVE_AGENDA: usize = 0x21c8;
    pub const AGENDA_EXPIRES: usize = 8;
    pub const RIVAL_TAG: usize = 0x10;
    pub const RIVAL_NEXT: usize = 0x28;
    pub const IDEA_GROUP_SIZE: usize = IdeaGroupEntry::SIZE;
    pub const IDEA_GROUP_COUNT: usize = IdeaGroupEntry::COUNT;
    pub const ARMY_PROFESSIONALISM_ONE: i64 = 1 << 15;
    pub const INCOME_CATEGORIES: usize = INCOME_CATEGORIES;
    pub const EXPENSE_CATEGORIES: usize = EXPENSE_CATEGORIES;

    /// Address of the embedded country history list header (`+0x11c8`).
    #[inline(always)]
    pub const fn history_head_addr(self) -> usize {
        self.addr() + Self::HISTORY_HEAD
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(0x22a449usize, "48 8b 47 30 ba 70 28 00 00 48 8b ce 8b 58 20", "combat province").uses(&[Battle::PROVINCE]),
        Point::keep(0x23a0abusize, "4c 8b 92 08 01 00 00 48 8b 92 00 01 00 00", "battle side countries").uses(&[BattleSide::COUNTRIES]),
        Point::keep(
            0x403224usize,
            "48 8b 42 20 4c 8b 88 08 01 00 00 4c 8b 80 00 01 00 00 49 8b c1 49 2b c0 48 83 f8 20 0f 82 f7 fe ff ff 4d 8b 50 10 49 c1 ea 20",
            "leading besieger for artillery barrage",
        )
        .uses(&[Battle::SIDES, BattleSide::COUNTRIES, BattleCountry::SIZE, BattleCountry::TAG]),
        Point::keep(0x13c2b80usize, "49 8b 80 e8 1c 00 00 48 8b 14 d8 4c 8d 82 c8 11 00 00 48 8b 52 20", "country history list and final tag").uses(&[
            World::ALL_COUNTRIES_BEGIN,
            Country::HISTORY_HEAD,
            Country::TAG,
        ]),
        Point::keep(0xa08e25usize, "49 8b 85 48 24 00 00 0f b6 90 78 01 00 00 49 8b 80 48 24 00 00", "country tech group and primitive flag")
            .uses(&[Country::TECH_GROUP, TechGroup::PRIMITIVE]),
    ]
}
