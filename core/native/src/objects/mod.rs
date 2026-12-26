//! Where the game keeps what the framework reads and writes inside its
//! objects. Each field, global and class that more than one module reads is
//! named once here, and no module names it again; a field one module alone
//! reads may be named in that module. A test
//! (`points::tests::every_field_is_named_in_one_file`) refuses a field named
//! in two files. The modules' points keep an instruction of the game's own
//! that uses it, so a build that moved one fails the startup check instead
//! of the framework reading the wrong place. The points say which numbers
//! they use, and a test checks that their bytes carry them.
//!
//! A game function is named once too: by the module that calls it for the
//! others (`game::power`'s spending, `game::modifiers`, `game_heap`), or
//! here, in a `functions` module, when a point here keeps its code. A test
//! (`points::tests::every_game_address_is_named_in_one_file`) refuses an
//! address of the game's named in two files.
pub mod application;
pub mod camera;
pub mod campaign;
pub mod console;
pub mod country;
pub mod diplomacy;
pub mod gui;
pub mod province;
pub mod session;
pub mod setup;
pub mod text;
pub mod world;

pub use crate::layout::{InlineArray, NativeMap, NativeString, PtrCArray, PtrList, PtrTree, PtrVec, SizedNativeObject, StructVec, ValList, ValVec};
pub use application::Application;
pub use camera::{Camera, CameraViews};
pub use console::ConsoleResult;
pub use country::{
    Age, AgeAbility, AiKing, Battle, BattleCountry, BattleSide, ChurchAspect, Country, CountryCachedData, CountryDiplomacy, CountryModifiers, CountryRelation,
    Dynasty, EstateEntry, GuruTeaching, IdeaGroup, IdeaGroupEntry, Leader, Loan, MercenaryCompany, ModifierType, NamedModifier, OpinionModifier,
    OpinionModifierType, Person, RebelFaction, RebelFactionType, Regiment, Religion, ReligionDatabase, ReligiousReformEntry, RouteOptions, Siege, SubjectEntry,
    SubjectRelation, SubjectType, TechGroup, Technology, Unit, UnitType, War,
};
pub use diplomacy::{
    AcceptanceFactor, ActionList, CasusBelli, ColonialRegion, ColonialRegionRef, DeclareWarAction, DiplomaticAction, DiplomaticCommand, PeaceAction, PeaceTerm,
    PeaceTreaty, ScriptedTreaty, SendDiplomacyWindow, WarEntry, WarGoal, WarGoalList, WarGoalType, WarSide, WarSides,
};
pub use gui::{
    ArmyPanel, DiplomacyDialog, EditBoxShiftHolder, GuiButton, GuiCallback, GuiDialog, GuiEditBox, GuiEditor, GuiElement, GuiElementAnimation, GuiListBox,
    GuiListEntry, GuiManager, GuiScale, GuiScene, GuiSignal, GuiTextBox, GuiTextRenderer, GuiWindow, MainMenu, MainMenuFirstPage, MessageIcon,
    MessageIconHolder, MouseInput, SpriteType, SubwindowEntry, TransparencyMask,
};
pub use province::{
    Adjacency, Building, BuildingSlot, CenterOfTrade, CenterOfTradeData, Construction, Culture, EdictDefinition, GreatProject, GreatProjectDef, HistoryEntry,
    Institution, Map, ModifierSet, Province, ProvinceEdict, ProvinceGeometry, ProvinceState, Terrain, TradeGood, TradeNode, TradeNodeDefinition,
    TradeNodeEntry,
};
pub use session::GameSession;
pub use setup::GameSetup;
pub use text::{BitmapFont, GraphicalMap, GraphicsContext, Renderer, TextTexture, TextureEntry, TextureManager};
pub use world::{
    Achievements, CountryManager, CountryTable, Event, EventOption, EventWindow, GreatProjects, InGameIdler, LoadRequest, MapModesPanel, MessageWindow,
    Outliner, OutlinerCategory, PauseState, PendingEvent, ReligionState, ReligionStates, UnitView, World,
};

/// The game's doubly linked lists: a header with the first and the last
/// node, their count (i32) and a byte set while the list is being walked,
/// then nodes of [`NODE_SIZE`] bytes with the item, the previous and the
/// next node, and a byte set on a node removed meanwhile.
pub mod list {
    pub const HEAD: usize = 0;
    pub const TAIL: usize = 8;
    pub const COUNT: usize = 0x10;
    pub const CHANGING: usize = 0x14;
    pub const SIZE: usize = 0x18;
    pub const NODE_SIZE: usize = 0x20;
    pub const ITEM: usize = 0;
    pub const PREVIOUS: usize = 8;
    pub const NEXT: usize = 0x10;
    pub const REMOVED: usize = 0x18;
}

eu4_harmony_core_macros::native_object! {
    /// The game's memory stream (`0x58` bytes, vtables [`Self::VTABLE`] and [`Self::ALT_VTABLE`]).
    ///
    /// With no growing part it writes into the fixed buffer at [`Self::BUFFER`] of
    /// [`Self::CAPACITY`] bytes up to [`Self::AT`] (keeping [`Self::KEPT`]) and sets
    /// [`Self::FULL`] instead of writing past its end; past the fixed buffer bytes
    /// go into [`Self::GROWING`] (a byte `std::vector`).
    pub struct MemoryStream (size = 0x58) {
        /// Current text line number (`i32`).
        mut line: i32 @ 0x08,
        /// Last character read (`u8`).
        mut last_char: u8 @ 0x0c,
        /// Putback character (`u8`).
        mut putback: u8 @ 0x0d,
        /// Stream open mode (`u32`).
        mode: u32 @ 0x10,
        /// Nonzero when open for writing (`u32`).
        writing: u32 @ 0x14,
        /// Stream name (`std::string`).
        sub name: NativeString @ 0x18,
        /// Optional growing byte vector pointer (`std::vector<u8>*`).
        growing: usize @ 0x38,
        /// Fixed backing buffer pointer (`*mut u8`).
        buffer: usize @ 0x40,
        /// Bytes currently held in [`Self::BUFFER`] (`i32`).
        mut kept: i32 @ 0x48,
        /// Current read/write cursor offset inside [`Self::BUFFER`] (`i32`).
        mut at: i32 @ 0x4c,
        /// Fixed buffer capacity in bytes (`i32`).
        capacity: i32 @ 0x50,
        /// Nonzero once writing hit [`Self::CAPACITY`] with no growing vector.
        mut full: bool @ 0x54,
        /// Nonzero when destructor frees [`Self::BUFFER`].
        owns_buffer: bool @ 0x55,
        /// Nonzero when destructor frees [`Self::GROWING`].
        owns_growing: bool @ 0x56,
    }
}

impl MemoryStream {
    pub const FILE_VTABLE: usize = 0x1dbfa98;
    pub const VTABLE: usize = 0x1dc0358;
    pub const ALT_VTABLE: usize = 0x1d92200;
    pub const GET_CHAR_SLOT: usize = 0x08;
    pub const READ_BYTES_SLOT: usize = 0x20;
    pub const MAKE: GameFunction<8> = GameFunction::at(0x171ebc0);
    pub const WRITE_SLOT: usize = 0x50;
    pub const IS_NOT_EOF_SLOT: usize = 0x58;
    pub const SEEK_SLOT: usize = 0x60;
    pub const POSITION_SLOT: usize = 0x80;
    pub const SIZE_SLOT: usize = 0x88;
    pub const WRITE_FN: usize = 0x171f290;

    fn points() -> Vec<Point> {
        vec![
            Point::keep(Self::MAKE, "4c 8b dc 49 89 5b 08 49 89 6b 10 49 89 73 18 49 89 7b 20", "memory stream constructor"),
            Point::keep(
                0x171ec8fusize,
                "48 8d 05 c2 16 6a 00 48 89 03 48 89 73 38 48 89 6b 40 4c 89 73 48 89 7b 50 c6 43 54 00 0f b6 84 24 80 00 00 00 88 43 55 0f b6 84 24 88 00 00 00 88 43 56",
                "memory stream made",
            )
            .uses(&[Self::VTABLE, Self::GROWING, Self::BUFFER, Self::KEPT, Self::CAPACITY, Self::FULL, Self::OWNS_BUFFER, Self::OWNS_GROWING]),
            Point::method(Self::VTABLE, Self::GET_CHAR_SLOT, 0x171ee10, "memory stream GetChar"),
            Point::method(Self::VTABLE, Self::IS_NOT_EOF_SLOT, 0x153d4b0, "memory stream IsNotEof"),
            Point::method(Self::VTABLE, Self::SIZE_SLOT, 0x1f0d70, "memory stream GetSize"),
            Point::method(Self::FILE_VTABLE, 0, 0x1710510, "file stream destructor"),
            Point::method(Self::FILE_VTABLE, Self::POSITION_SLOT, 0x1710c10, "file stream position"),
            Point::method(Self::FILE_VTABLE, Self::SIZE_SLOT, 0x1710bd0, "file stream GetSize"),
            Point::method(Self::ALT_VTABLE, Self::WRITE_SLOT, Self::WRITE_FN, "alternate memory stream write"),
        ]
    }
}

/// A `std::map`'s node: its children and parent, whether it is the head (no
/// value), and the value from `+0x20`. The map keeps a pointer to its head,
/// whose parent is the root.
pub mod map {
    pub const LEFT: usize = 0x0;
    pub const PARENT: usize = 0x8;
    pub const RIGHT: usize = 0x10;
    pub const NIL: usize = 0x19;
    pub const VALUE: usize = 0x20;
    #[cfg(any(test, feature = "testing"))]
    pub const NODE_SIZE: usize = 0x28;
}

use super::{
    memory::Memory,
    points::{GameFunction, Point},
};

/// How many window pixels a GUI unit takes, (across, down); None before the
/// GUI exists (docs/game/interface/text-input.md §3).
pub fn gui_scale(m: &Memory) -> Option<(f32, f32)> {
    let gui = GuiScale::current(m).ok()??;
    let across = gui.across(m).ok().filter(|s| s.is_finite() && *s > 0.0)?;
    let down = gui.down(m).ok().filter(|s| s.is_finite() && *s > 0.0)?;
    Some((across, down))
}

/// Reads the current game date (hours since 5000 BC) directly from the global
/// world pointer when available, for crash records without depending on `world`.
pub fn current_date(m: &Memory) -> Option<i32> {
    let world = World::current(m).ok()??;
    let date = world.date(m).ok()?;
    (date > 0).then_some(date)
}

/// Shared native army function RVAs used by repairs, speed-ups, and capabilities.
pub mod army_rva {
    use super::GameFunction;
    pub const CAN_ENTER: GameFunction<9> = GameFunction::at(0x1a2280);
    pub const FIND_ID: GameFunction<1> = GameFunction::at(0x14cf730);
    pub const MORALE: GameFunction<3> = GameFunction::at(0xd4c060);
}

/// Shared native command-writer/token-table RVAs used by parallel saving and commands.
pub mod commands_rva {
    pub const TOKENS_READY: usize = 0x2357b30;
    pub const TOKENS_LAST: usize = 0x2357b28;
    pub const TOKEN_NAMES: usize = 0x242b888;
    pub const WRITER_VTABLE: usize = 0x1dbf7d8;
}

/// Shared native save-writer constants and token representation.
pub mod saves_rva {
    use super::GameFunction;
    use crate::points::Function;
    use std::sync::atomic::AtomicUsize;
    pub const WRITE_TOKEN: GameFunction<2> = GameFunction::at(0x1708870);
    pub const WRITE_CLOSE: GameFunction<1> = GameFunction::at(0x17087e0);
    pub static WRITE_CLOSE_ADDR: AtomicUsize = AtomicUsize::new(0);
    pub const SKIP_BLOCK: usize = 0x170a4e0;
    pub static SKIP_BLOCK_FN: Function<unsafe extern "C" fn(usize)> = Function::new();
    pub const WRITER_DEPTH: usize = 0x8;
    pub const READER_TOKENIZER: usize = 0x28;
    pub const READER_VALUE_TYPE: usize = 0x440;
    pub const TOKENIZER_NEXT: usize = 0x8;
    pub const TOKEN_TYPE: usize = 0x14;
    pub const EQUALS: u32 = 1;
    pub const NUMBER: u32 = 0xc;
    pub const TOKEN_TEXT_LEN: usize = 512;

    #[repr(C)]
    pub struct GameToken {
        kind: u32,
        text: [u8; TOKEN_TEXT_LEN],
        rest: u32,
    }

    impl GameToken {
        pub fn new(kind: u32, text: &str) -> Self {
            let mut token = Self { kind, text: [0; TOKEN_TEXT_LEN], rest: 0 };
            token.text[..text.len()].copy_from_slice(text.as_bytes());
            token
        }

        /// A token of text the game keeps, its NUL included.
        pub fn from_bytes(kind: u32, text: &[u8]) -> Self {
            let mut token = Self { kind, text: [0; TOKEN_TEXT_LEN], rest: 0 };
            let n = text.len().min(TOKEN_TEXT_LEN - 1);
            token.text[..n].copy_from_slice(&text[..n]);
            token
        }
    }
}

/// Shared native map renderer RVAs used by drawing and map coloring.
pub mod map_rva {
    use super::GameFunction;
    pub const RENDERER: usize = 0x10a8c30;
    /// The in-game idler's map mode set (`drawing::deferred` defers it from a moved capital).
    pub const REFRESH: GameFunction<4> = GameFunction::at(0x821ff0);
    /// Minimap texture redraw (`drawing::deferred` defers it; `war_declare_batch` coalesces paused calls).
    pub const MINIMAP_REDRAW: usize = 0x10b6c50;
}

pub fn points() -> Vec<Point> {
    let mut all = campaign::points();
    all.extend(world::points());
    all.extend(country::points());
    all.extend(MemoryStream::points());
    all.extend(gui::points());
    all.extend(text::points());
    all.extend(camera::points());
    all.extend(session::points());
    all.extend(setup::points());
    all.extend(application::points());
    all.extend(diplomacy::points());
    all.extend(console::points());
    all.extend([
        Point::keep(army_rva::FIND_ID, "44 8b 09 41 81 f9 68 12 00 00 76 5c 4c 8b 05 15", "object lookup by ID"),
        Point::keep(army_rva::MORALE, "48 89 5c 24 18 55 56 57 48 83 ec 20 48 8b 41 38 33 db 48 2b 41 30", "unit morale").uses(&[Unit::REGIMENTS]),
        Point::keep(saves_rva::WRITE_TOKEN, "40 55 53 56 57 41 54 41 56 41 57 48 8d 6c 24 d9", "save writer writes a token"),
        Point::keep(saves_rva::WRITE_CLOSE, "40 53 48 81 ec 30 02 00 00 ff 49 08 48 8b d9", "save writer closes a block")
            .uses(&[saves_rva::WRITER_DEPTH])
            .recorded(&saves_rva::WRITE_CLOSE_ADDR),
        Point::keep(
            saves_rva::SKIP_BLOCK,
            "40 57 48 83 ec 20 83 b9 40 04 00 00 03 48 8b f9 75 50 48 8b 49 28 48 89 5c 24 30 33 db 48 8b 01 ff 50 08 85 c0 74 2e 66 0f 1f 84 00 00 00 00 00 48 8b 4f 28 8b 41 14 83 f8 03",
            "save reader skips a block",
        )
        .recorded(saves_rva::SKIP_BLOCK_FN.slot())
        .uses(&[saves_rva::READER_VALUE_TYPE, saves_rva::READER_TOKENIZER, saves_rva::TOKENIZER_NEXT, saves_rva::TOKEN_TYPE]),
    ]);
    all
}
