//! Strongly typed handle for provinces (`CProvince`).
use crate::{
    layout::{NativeString, PtrList, PtrVec, StructVec, ValList, ValVec},
    memory::Memory,
    objects::{
        campaign::{globals, Tag},
        country::{NamedModifier, Religion, Unit},
    },
};
use eu4_harmony_core_base::Result;
use eu4_harmony_core_macros::native_object;

native_object! {
    /// A set of modifiers (`CModifierSet`).
    pub struct ModifierSet {
        /// Nonzero when values are indexed directly by modifier ID rather than stored as `(id, value)` pairs.
        by_modifier: bool @ 0x10,
        /// Added modifier sets (`std::vector<CModifierSet*>`).
        sub added: PtrVec<ModifierSet> @ 0x38,
        /// Backing array of `(id: i32, value: i32)` pairs.
        mut pairs: usize @ 0x58,
        /// Number of active entries in [`Self::PAIRS`] (`i32`).
        mut count: i32 @ 0x64,
        /// Named modifier set key (`std::string`).
        sub name: NativeString @ 0x158,
    }
}

impl ModifierSet {
    /// Byte size of one `(modifier_id: i32, value: i32)` pair in [`Self::PAIRS`].
    pub const PAIR: usize = 8;
    /// Sentinel modifier index marking an unused slot when [`Self::BY_MODIFIER`] is set.
    pub const NONE: i32 = 0x286;
}

native_object! {
    /// A province owner/core history entry (`Province::OWNER_HISTORY`, `Province::CORE_HISTORY`).
    pub struct HistoryEntry {
        /// Game date (`i32`) of the history record.
        date: i32 @ 0x10,
        /// Country tag (`Tag`) recorded by the history entry.
        tag: Tag @ 0x58,
    }
}

native_object! {
    /// A kind of building (`common/buildings`).
    pub struct Building {
        /// Index in the building database (`i32`; `0` for the none placeholder).
        index: i32 @ 0x14,
        /// Building key (`std::string`, e.g. `marketplace`).
        sub name: NativeString @ 0x28,
        /// Number of eligible trade goods.
        manufactory_goods_count: i32 @ 0x75c,
        /// Exclusion from generic manufactory resolution.
        not_generic_manufactory: u8 @ 0x77b,
    }
}

impl Building {
    pub fn is_goods_manufactory(self, m: &Memory) -> Result<bool> {
        Ok(self.manufactory_goods_count(m)? > 0 && self.not_generic_manufactory(m)? == 0)
    }
}

native_object! {
    /// An inline building slot (`0x10` bytes) in `Province::BUILDINGS`.
    pub struct BuildingSlot (size = 0x10) {
        /// Building definition pointer (`None` when empty).
        building: Option<Building> @ 0x00,
    }
}

native_object! {
    /// A connection to a neighboring province (`0x24` bytes).
    pub struct Adjacency (size = 0x24) {
        /// Destination province ID (`i32`).
        to: i32 @ 0x00,
        /// Source province ID (`i32`).
        from: i32 @ 0x04,
        /// Sea zone crossed by a strait (`i32`).
        through: i32 @ 0x08,
        /// Connection kind (`i32`: `LAND`, `STRAIT`, `RIVER`, `CANAL`).
        kind: i32 @ 0x1c,
    }
}

impl Adjacency {
    pub const LAND: i32 = 0;
    pub const STRAIT: i32 = 1;
    pub const RIVER: i32 = 2;
    pub const CANAL: i32 = 4;

    /// Returns the adjacency record at `index` inside a `ProvinceGeometry::ADJACENT` buffer.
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
    /// A terrain type (`map/terrain.txt`).
    pub struct Terrain {
        /// Terrain key (`std::string`, e.g. `farmlands`).
        sub name: NativeString @ 0x118,
    }
}

native_object! {
    /// A province's map geometry data (at [`Province::GEOMETRY`]).
    pub struct ProvinceGeometry {
        /// Province display name (`std::string`).
        sub name: NativeString @ 0x10,
        /// Terrain type (`CTerrain*`).
        terrain_type: Option<Terrain> @ 0x30,
        /// Province ID (`i32`).
        id: i32 @ 0x150,
        /// Neighbor adjacency records (`std::vector<Adjacency>`).
        sub adjacent: StructVec<Adjacency> @ 0x168,
        /// Land and lake bitflags (`u8`).
        terrain: u8 @ 0x228,
        /// Climate bitflags (`u8`, including [`Self::IMPASSABLE`]).
        climate: u8 @ 0x229,
    }
}

impl ProvinceGeometry {
    pub const LAND: u8 = 8;
    pub const LAKE: u8 = 0x10;
    pub const IMPASSABLE: u8 = 8;
}

native_object! {
    /// An institution definition (`common/institutions`).
    pub struct Institution {
        /// Index in the institution arrays (`i32`).
        index: i32 @ 0x10,
        /// Institution key (`std::string`, e.g. `feudalism`).
        sub key: NativeString @ 0x18,
    }
}

impl Institution {
    /// Offset of the database's vector (`begin`, `end`) of pointers to institutions.
    pub const DATABASE_LIST: usize = 0x10;
}

native_object! {
    /// A great project definition (`common/great_projects`).
    pub struct GreatProjectDef {
        /// Project key (`std::string`, e.g. `great_wall_of_china`).
        sub key: NativeString @ 0x10,
        /// Starting province ID (`i32`, `0` for none).
        site: i32 @ 0x1d30,
        /// Nonzero when the project can be built/moved anywhere.
        movable: bool @ 0x1d34,
        /// Kind (`u8`: `1` canal, `2` monument).
        kind: u8 @ 0x1d36,
    }
}

impl GreatProjectDef {
    pub const CANAL: u8 = 1;
}

native_object! {
    /// A great project instance (`0x5e8` bytes, in [`crate::objects::GreatProjects`]).
    pub struct GreatProject (size = 0x5e8) {
        /// Great project definition pointer.
        definition: Option<GreatProjectDef> @ 0x10,
        /// Province ID it stands in (`i32`, `0` when absent).
        province: i32 @ 0x5e0,
        /// Current tier (`u8`, `0..=3`).
        tier: u8 @ 0x5e4,
    }
}

native_object! {
    /// The map singleton (`CMap`, at [`globals::MAP`]).
    pub struct Map {
        /// Province ID grid (`*const i16`, row-major from bottom row up, width [`Self::GRID_WIDTH`]).
        grid_ids: usize @ 0x10,
        /// Map pixel width (`i32`).
        grid_width: i32 @ 0x28,
        /// Map pixel height (`i32`).
        grid_height: i32 @ 0x2c,
        /// Contiguous province storage (`std::vector<Province>`).
        sub provinces: StructVec<Province> @ 0x6f0,
        /// Terrain definitions (`std::vector<Terrain*>`).
        sub terrains: PtrVec<Terrain> @ 0x758,
    }
}

impl Map {
    /// Reads the global map singleton, returning `None` if null.
    #[inline]
    pub fn current(m: &Memory) -> Result<Option<Self>> {
        Ok(Self::from_addr(m.ptr(m.at(globals::MAP))?))
    }
}

native_object! {
    /// An active province construction (`CConstruction`).
    pub struct Construction {
        /// Construction kind token (`u32`, e.g. `building_construction`).
        kind: u32 @ 0x08,
        /// Start date (`i32`).
        start: i32 @ 0x20,
        /// Expected completion date (`i32`).
        end: i32 @ 0x24,
        /// Completion progress (`i32`, fixed-point thousandths from 0 to 1000).
        progress: i32 @ 0x30,
        /// Province hosting this construction.
        province: Option<Province> @ 0x38,
        /// Owning country tag (`Tag`).
        country: Tag @ 0x40,
        /// Pointer to what is being constructed (`CBuilding`, `CUnitType`, or great project definition).
        makes: usize @ 0x80,
        /// Builder country tag (`Tag`, checked by great project cancel/boost commands).
        builder: Tag @ 0x88,
    }
}

native_object! {
    /// A culture definition (`CCulture`, pointed to by `Province::CULTURE`, `Country::PRIMARY_CULTURE`, `Person::CULTURE`).
    pub struct Culture {
        /// Save/script token ID (`u32`).
        token: u32 @ 0x10,
    }
}

native_object! {
    /// A trade good definition (`Province::TRADE_GOOD`).
    pub struct TradeGood {
        /// Save/script token ID (`u32`).
        token: u32 @ 0x10,
    }
}

native_object! {
    /// Static data of a center of trade (`CenterOfTrade::DATA`).
    pub struct CenterOfTradeData {
        /// Center of trade level (`i32`, `1..=3`).
        level: i32 @ 0x14,
    }
}

native_object! {
    /// A province's center of trade (`Province::CENTER_OF_TRADE`).
    pub struct CenterOfTrade {
        /// Static center-of-trade data pointer.
        data: Option<CenterOfTradeData> @ 0x08,
    }
}

native_object! {
    /// Static definition of a trade node (`TradeNode::DEFINITION`).
    pub struct TradeNodeDefinition {
        /// Trade node key (`std::string`).
        sub key: NativeString @ 0x10,
    }
}

native_object! {
    /// A country's entry in the trade node's country array.
    pub struct TradeNodeEntry {
        country: Tag @ 0x10,
        /// Current trading policy pointer, or null before assignment.
        policy: usize @ 0xb0,
    }
}

native_object! {
    /// A trade node (`Province::TRADE_NODE`).
    pub struct TradeNode {
        /// Static definition pointer.
        definition: Option<TradeNodeDefinition> @ 0xa8,
    }
}

native_object! {
    /// Static definition of a state edict (`ProvinceEdict::DEFINITION`).
    pub struct EdictDefinition {
        /// State edict key (`std::string`).
        sub key: NativeString @ 0x10,
    }
}

native_object! {
    /// Active state edict instance (`ProvinceState::EDICT`).
    pub struct ProvinceEdict {
        /// Static definition pointer.
        definition: Option<EdictDefinition> @ 0x10,
    }
}

native_object! {
    /// Owner's country state for an area (`Province::STATE`).
    pub struct ProvinceState {
        /// State prosperity (`i32` thousandths).
        prosperity: i32 @ 0x18,
        /// Active state edict pointer (`None` when no edict is active).
        edict: Option<ProvinceEdict> @ 0x28,
    }
}

native_object! {
    /// A province (`CProvince`, `Province::SIZE` bytes per element in `World::PROVINCES`).
    pub struct Province (size = 0x2e10) {
        /// Province ID (`i32`).
        id: i32 @ 0x20,
        /// Map geometry data pointer (`ProvinceGeometry*`).
        geometry: Option<ProvinceGeometry> @ 0x28,
        /// Owner-change history vector (`std::vector<HistoryEntry*>`).
        sub owner_history: PtrVec<HistoryEntry> @ 0x88,
        /// Core-change history vector (`std::vector<HistoryEntry*>`).
        sub core_history: PtrVec<HistoryEntry> @ 0xa0,
        /// Institution progress vector (`std::vector<i32>`, fixed-point thousandths).
        sub institutions: ValVec<i32> @ 0xd0,
        /// Trade node pointer.
        trade_node: Option<TradeNode> @ 0xe8,
        /// Owner's country state in this area (`None` when not in a state).
        state: Option<ProvinceState> @ 0x2e0,
        /// Scripted named modifiers (`std::vector<CNamedModifier*>`).
        sub named_modifiers: PtrVec<NamedModifier> @ 0x2f0,
        /// Units currently located in this province (`list` of `CUnit*`).
        sub units: PtrList<Unit> @ 0x350,
        /// Building slots (`std::vector` of `BuildingSlot`).
        sub buildings: StructVec<BuildingSlot> @ 0x3b0,
        /// Base manpower (`i32` thousandths).
        base_manpower: i32 @ 0x3e0,
        /// Base tax (`i32` thousandths).
        base_tax: i32 @ 0x3e4,
        /// Base production (`i32` thousandths).
        base_production: i32 @ 0x3e8,
        /// Colony size in settlers (`i32` thousandths).
        colony_size: i32 @ 0x3f8,
        /// Devastation in percent (`i32` thousandths).
        devastation: i32 @ 0x42c,
        /// Culture definition pointer.
        culture: Option<Culture> @ 0x440,
        /// Religion (`CReligion*`).
        religion: Option<Religion> @ 0x448,
        /// Trade good pointer.
        trade_good: Option<TradeGood> @ 0x458,
        /// Owner country tag.
        owner: Tag @ 0x468,
        /// Controller country tag.
        controller: Tag @ 0x470,
        /// Countries holding a core (`std::vector<Tag>`).
        sub cores: ValVec<Tag> @ 0x490,
        /// Countries holding a claim (`list` of `Tag`).
        sub claims: ValList<Tag> @ 0x4c0,
        /// Active constructions (`list` of `Construction*`).
        sub constructions: PtrList<Construction> @ 0x4d8,
        /// Years of separatism left (`i32`, saved as `nationalism`).
        separatism: i32 @ 0x5a0,
        /// Discovery bitset (`u32*`, indexed by country tag index).
        discovered_by: usize @ 0x5e0,
        /// Missionary progress (`i32` thousandths, `100_000` when done).
        missionary_progress: i32 @ 0x894,
        /// Colonial region (`CColonialRegion*`, `0` outside colonial regions).
        colonial_region: usize @ 0x8a0,
        /// Fort mothball state (`MOTHBALLED` when mothballed).
        mothball: u8 @ 0x8f4,
        /// Flags byte (`HIDDEN_BIT`, `TRADE_COMPANY_BIT`, `CITY_BIT`).
        hidden: u8 @ 0x958,
        /// Fog/discovery byte (`FOGGED_BIT`, `UNDISCOVERED_BIT`).
        fogged: u8 @ 0x959,
        /// Center of trade pointer (`None` for none).
        center_of_trade: Option<CenterOfTrade> @ 0x960,
        /// Embedded modifier set (`CModifierSet`).
        sub modifiers: ModifierSet @ 0x998,
        /// Residual fort level while mothballed (`i32`).
        fort_level_mothballed: i32 @ 0x2ddc,
        /// Active fort level (`i32`).
        fort_level: i32 @ 0x2de0,
    }
}

impl Province {
    pub const HIDDEN_BIT: u8 = 2;
    pub const FOGGED_BIT: u8 = 0x20;
    pub const UNDISCOVERED_BIT: u8 = 0x10;
    pub const BUILDING_SLOT: usize = BuildingSlot::SIZE;
    pub const MOTHBALLED: u8 = 2;
    pub const VALID: usize = 0x40;
    pub const TRADE_COMPANY_BIT: u8 = 4;
    pub const CITY_BIT: u8 = 0x10;
    pub const HISTORY_ENTRY_DATE: usize = HistoryEntry::DATE;
    pub const HISTORY_ENTRY_TAG: usize = HistoryEntry::TAG;

    /// Returns the province at `index` inside a contiguous `World::PROVINCES` array,
    /// returning `None` on null base or address overflow.
    #[inline(always)]
    pub const fn at_index(array_base: usize, index: usize) -> Option<Self> {
        if array_base == 0 {
            return None;
        }
        match index.checked_mul(Self::SIZE) {
            Some(off) => match array_base.checked_add(off) {
                Some(addr) => Self::from_addr(addr),
                None => None,
            },
            None => None,
        }
    }

    /// Whether this province is a finished city (not a colony) via SEH-guarded [`Memory`].
    #[inline]
    pub fn is_city(self, m: &Memory) -> Result<bool> {
        Ok((self.hidden(m)? & Self::CITY_BIT) != 0)
    }

    /// Whether this province is a finished city without SEH overhead.
    ///
    /// # Safety
    /// `self` must point to a live, readable `CProvince`.
    #[inline(always)]
    pub unsafe fn is_city_raw(self) -> bool {
        (unsafe { self.hidden_raw() } & Self::CITY_BIT) != 0
    }

    /// Whether this province's fort is currently mothballed via SEH-guarded [`Memory`].
    #[inline]
    pub fn is_mothballed(self, m: &Memory) -> Result<bool> {
        Ok(self.mothball(m)? == Self::MOTHBALLED)
    }
}
