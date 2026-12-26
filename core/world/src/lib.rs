//! Game-world read and command primitives shared by `capabilities` and `dev`:
//! world/country context, caller/view/result types, command posting, player
//! state, script conditions, content registries, modifiers, envoys, and power
//! spendings. Depends only on `base` and `native`.

#[macro_use]
extern crate eu4_harmony_core_base;

pub mod action;
pub mod commands;
pub mod conditions;
pub mod content;
pub mod envoys;
pub mod modifiers;
pub mod player;
pub mod power;
pub mod status;

use eu4_harmony_core_native::{
    containers,
    memory::Memory,
    objects::{
        campaign::{self, globals},
        CountryManager, GameSession, InGameIdler, Map, PauseState,
    },
    points::{GameFunction, Point},
};
use std::collections::HashMap;
use std::sync::Mutex;

pub use eu4_harmony_core_native::objects::{campaign::Tag, Country, CountryTable, Province, World as NativeWorld};
pub use status::{fail, view, Acting, As, Caller, Fail, GResult, Status, View};

/// A fixed-point number of the game's, kept in thousandths (a treasury, a
/// development), as the number it stands for: 9500 is 9.5. Extensions and
/// remote clients get it so (ADR snapshots-cross-the-abi-as-json).
pub fn thousandths(value: i32) -> f64 {
    value as f64 / 1000.0
}

/// The game, for a capability: on the game's main thread only, once startup
/// has found it.
pub fn game() -> GResult<&'static Memory> {
    if eu4_harmony_core_base::thread_id() != eu4_harmony_core_base::main_thread() {
        return fail(Status::WrongContext, "called off the game's main thread");
    }
    eu4_harmony_core_native::memory().ok_or_else(|| Fail { status: Status::Unavailable, message: "game capabilities unavailable".into() })
}

/// A tooltip's reasons, as the game wrote them into a string: plain lines,
/// without color codes, the bullet a line may start with, or empty lines
/// (docs/adding-a-capability.md, "Choices, reasons, costs").
pub fn reasons(text: &[u8]) -> Vec<String> {
    eu4_harmony_core_native::game_text::plain(text).lines().map(|l| unbulleted(l).trim_end()).filter(|l| !l.is_empty()).map(str::to_string).collect()
}

/// A reason's line without the bullets it starts with: a check's own `- `
/// and the full-width dash a localisation text may start with after it.
pub fn unbulleted(line: &str) -> &str {
    line.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '－' | '•' | '·'))
}

/// Every country's tag, by tag index; empty slots and invalid tags are skipped.
pub fn countries(m: &Memory, ctx: &impl InWorld) -> GResult<Vec<Tag>> {
    let tags = country_tags(m, ctx)?;
    let mut out = Vec::with_capacity(tags.size_hint().1.unwrap_or(0));
    for tag in tags {
        out.push(tag?);
    }
    Ok(out)
}

/// Read slots on demand so a caller looking for the first eligible country
/// can stop there. Do not run script or change the country table while iterating.
pub fn country_tags<'a>(m: &'a Memory, ctx: &impl InWorld) -> GResult<impl Iterator<Item = GResult<Tag>> + 'a> {
    let Some(manager) = CountryManager::current(m)? else {
        return Err("no country manager".to_string().into());
    };
    if manager.list(m)? != Some(ctx.countries()) {
        return Err("country array moved".to_string().into());
    }
    let count = manager.count(m)?;
    if !(0..=32767).contains(&count) {
        return Err("country array bound".to_string().into());
    }
    let table = ctx.countries();
    let tag_at = move |index| -> GResult<Option<Tag>> {
        let Some(country) = table.get(m, index)? else { return Ok(None) };
        let tag = country.tag(m)?;
        if !tag.valid() {
            return Ok(None);
        }
        if tag.index() as usize != index {
            return Err(format!("country {index} has the tag of country {}", tag.index()).into());
        }
        Ok(Some(tag))
    };
    Ok((0..count as usize).filter_map(move |index| tag_at(index).transpose()))
}

struct CountryTagCache {
    table: CountryTable,
    by_tag: HashMap<[u8; 3], Tag>,
}

static COUNTRY_TAG_CACHE: Mutex<Option<CountryTagCache>> = Mutex::new(None);

/// Drops cached country-tag lookups and releases their heap allocation.
/// Called on session teardown so transient per-session tables are never retained.
pub fn clear_country_cache() {
    *COUNTRY_TAG_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Finds a country in `ctx` by its 3-letter tag (`CAS`), returning
/// `Status::NotFound` when no country holds that tag.
///
/// Uses a session-scoped tag-to-slot cache validated on every hit against live
/// game memory (`Country::tag`) so stale or relocated slots are never returned.
pub fn country_named(m: &Memory, ctx: &impl InWorld, tag: eu4_harmony_remote::CountryTag) -> GResult<Tag> {
    let Some(manager) = CountryManager::current(m)? else {
        return Err("no country manager".to_string().into());
    };
    if manager.list(m)? != Some(ctx.countries()) {
        return Err("country array moved".to_string().into());
    }
    let count = manager.count(m)?;
    if !(0..=32767).contains(&count) {
        return Err("country array bound".to_string().into());
    }
    let table = ctx.countries();
    let cached = {
        let guard = COUNTRY_TAG_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().filter(|c| c.table == table).and_then(|c| c.by_tag.get(&tag.0).copied())
    };
    if let Some(found) = cached {
        let index = found.index();
        if index >= 0 && i32::from(index) < count {
            if let Some(country) = table.get(m, index as usize)? {
                if country.tag(m)? == found {
                    return Ok(found);
                }
            }
        }
    }
    let all = countries(m, ctx)?;
    let mut by_tag = HashMap::with_capacity(all.len());
    let mut found = None;
    for entry in all {
        let letters = entry.letters();
        by_tag.entry(letters).or_insert(entry);
        if found.is_none() && letters == tag.0 {
            found = Some(entry);
        }
    }
    *COUNTRY_TAG_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(CountryTagCache { table, by_tag });
    found.ok_or_else(|| eu4_harmony_remote::checks::countries::not_found(&tag.to_string()).into())
}

/// The session as seen at one instant: its world, its date, and the country
/// acted as, by its tag and its object, among the countries: the one the
/// player plays, or in observe mode the country in view
/// ([`player::Player::acting`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ctx {
    pub world: NativeWorld,
    pub date: i32,
    pub player: Tag,
    pub country: Country,
    pub countries: CountryTable,
}

/// The game going on as seen at one instant, whether there is a country to
/// act as or not: its world, its date, its countries and its player.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct World {
    pub world: NativeWorld,
    pub date: i32,
    pub countries: CountryTable,
    pub player: player::Player,
}

/// What holds the game's world and its countries: [`Ctx`], with a country to
/// act as, or [`World`], with or without one.
pub trait InWorld {
    fn world(&self) -> NativeWorld;
    fn countries(&self) -> CountryTable;
}

impl InWorld for Ctx {
    fn world(&self) -> NativeWorld {
        self.world
    }
    fn countries(&self) -> CountryTable {
        self.countries
    }
}

impl InWorld for World {
    fn world(&self) -> NativeWorld {
        self.world
    }
    fn countries(&self) -> CountryTable {
        self.countries
    }
}

/// The session going on, refusing while the daily update is running.
pub fn context(m: &Memory) -> GResult<Ctx> {
    context_impl(m, true)
}

/// The session going on, acting as the country `tag`, refusing while the
/// daily update is running (ADR acting-country-and-subject-scope).
pub fn context_for(m: &Memory, tag: eu4_harmony_remote::CountryTag) -> GResult<Ctx> {
    let w = world_impl(m, true)?;
    let acting = country_named(m, &w, tag)?;
    if !acting.normal() || special_countries(m)?.contains(&i32::from(acting.index())) {
        return fail(Status::NotFound, format!("{tag} is not a playable country"));
    }
    let Some(country) = w.countries.get(m, acting.index() as usize)? else {
        return fail(Status::NotFound, "country is missing");
    };
    if country.tag(m)? != acting {
        return fail(Status::NotFound, "country does not match its tag");
    }
    Ok(Ctx { world: w.world, date: w.date, player: acting, country, countries: w.countries })
}

/// Also during the daily update; only for boundary observers.
pub fn context_any(m: &Memory) -> GResult<Ctx> {
    context_impl(m, false)
}

/// The game going on, also with no country to act as, refusing while the
/// daily update is running.
pub fn world_context(m: &Memory) -> GResult<World> {
    world_impl(m, true)
}

/// [`world_context`], also during the daily update; only for boundary
/// observers.
pub fn world_context_any(m: &Memory) -> GResult<World> {
    world_impl(m, false)
}

fn world_impl(m: &Memory, require_stable: bool) -> GResult<World> {
    let Some(world) = NativeWorld::current(m)? else {
        return fail(Status::NotInGame, "no world");
    };
    if require_stable && world.daily_update(m)? {
        return fail(Status::NotReady, "daily update in progress");
    }
    let player = player::read(m, world)?;
    let Some(manager) = CountryManager::current(m)? else {
        return fail(Status::NotInGame, "no country manager");
    };
    let Some(countries) = manager.list(m)? else {
        return fail(Status::NotInGame, "no country table");
    };
    Ok(World { world, date: world.date(m)?, countries, player })
}

fn context_impl(m: &Memory, require_stable: bool) -> GResult<Ctx> {
    let World { world, date, countries, player } = world_impl(m, require_stable)?;
    let Some(acting) = player.acting() else {
        return fail(Status::NoCountry, "the player observes with no country in view");
    };
    let Some(country) = countries.get(m, acting.index() as usize)? else {
        return fail(Status::NotInGame, "the player's country is missing");
    };
    if country.tag(m)? != acting {
        return fail(Status::NotInGame, "the player's country does not match its tag");
    }
    Ok(Ctx { world, date, player: acting, country, countries })
}

/// Country object for a tag, verified against the tag it stores.
pub fn country(m: &Memory, ctx: &impl InWorld, tag: Tag) -> GResult<Country> {
    if !tag.valid() || tag.index() < 0 {
        return fail(Status::NotFound, "invalid country");
    }
    let Some(found) = ctx.countries().get(m, tag.index() as usize)? else {
        return fail(Status::NotFound, "country does not match its tag");
    };
    if found.tag(m)? != tag {
        return fail(Status::NotFound, "country does not match its tag");
    }
    Ok(found)
}

pub fn special_countries(m: &Memory) -> GResult<[i32; 3]> {
    let mut out = [0; 3];
    for (slot, rva) in out.iter_mut().zip(globals::SPECIAL_COUNTRIES) {
        *slot = m.i32(m.at(rva))?;
        if !(0..=32767).contains(slot) {
            return Err(format!("invalid special country index {slot}").into());
        }
    }
    Ok(out)
}

/// The map manager's pause state, checked by its owner.
fn pause_state_handle(m: &Memory, ctx: &impl InWorld) -> GResult<PauseState> {
    let manager = map_manager_handle(m, ctx)?;
    let Some(state) = manager.pause(m)? else {
        return Err("unexpected pause owner".to_string().into());
    };
    if state.manager(m)? != Some(manager) {
        return Err("unexpected pause owner".to_string().into());
    }
    Ok(state)
}

/// The map manager's pause state, checked by its owner.
pub fn pause_state_of(m: &Memory, ctx: &impl InWorld) -> GResult<usize> {
    Ok(pause_state_handle(m, ctx)?.addr())
}

/// Whether the game is paused (the map manager's pause owner says so).
pub fn paused(m: &Memory, ctx: &impl InWorld) -> GResult<bool> {
    Ok(IS_PAUSED.call(m, [pause_state_handle(m, ctx)?.addr()])? as u8 != 0)
}

/// `(pause state)`: the toggle the game console's `gamespeed` uses. When
/// nothing holds the game paused, it sets the player's pause; paused for any
/// reason, it resumes and lets go of every window holding the game paused, as
/// the player's resuming does.
pub const TOGGLE_PAUSE: GameFunction<1> = GameFunction::at(0x7e0250);

/// Toggles the game's pause state once via the native pause toggle.
pub fn toggle_pause(m: &Memory, state: usize) -> GResult<()> {
    TOGGLE_PAUSE.call(m, [state])?;
    Ok(())
}

/// Sets the player's pause, whatever else holds the game paused, so that the
/// game stays paused once a window holding it closes. The toggle sets it only
/// when nothing holds the game, and resumes a game that windows hold; so then
/// it toggles twice: the windows are let go (they stay open, as when the
/// player resumes), and the player's pause holds the game.
pub fn pause_game(m: &Memory, ctx: &impl InWorld) -> GResult<()> {
    let state = pause_state_handle(m, ctx)?;
    if state.player_paused(m)? {
        return Ok(());
    }
    if paused(m, ctx)? {
        toggle_pause(m, state.addr())?;
    }
    toggle_pause(m, state.addr())?;
    if !state.player_paused(m)? || !paused(m, ctx)? {
        return fail(Status::Rejected, "the game does not pause");
    }
    Ok(())
}

/// Pauses an active session before a transition, returning whether it was running.
pub fn pause_for_transition(m: &Memory) -> GResult<bool> {
    let world = world_context_any(m)?;
    let ran = !paused(m, &world)?;
    if ran {
        pause_game(m, &world)?;
    }
    Ok(ran)
}

/// Whether the active session is paused with no daily update running.
pub fn is_still(m: &Memory) -> bool {
    let Ok(world) = world_context_any(m) else { return false };
    let busy = !world.world.daily_update(m).is_ok_and(|running| !running);
    paused(m, &world).unwrap_or(false) && !busy
}

/// The world's map manager handle, checked by its class.
fn map_manager_handle(m: &Memory, ctx: &impl InWorld) -> GResult<InGameIdler> {
    let Some(manager) = ctx.world().map_manager(m)? else {
        return Err("unexpected map manager".to_string().into());
    };
    if !manager.is_class(m, campaign::classes::MAP_MANAGER)? {
        return Err("unexpected map manager".to_string().into());
    }
    Ok(manager)
}

/// The world's map manager, checked by its class.
pub fn map_manager(m: &Memory, ctx: &impl InWorld) -> GResult<usize> {
    Ok(map_manager_handle(m, ctx)?.addr())
}

/// The game's session, which takes the player's commands, as the player's
/// buttons find it: the map manager's method answers it
/// ([`GameSession`]).
pub fn command_session(m: &Memory, ctx: &impl InWorld) -> GResult<GameSession> {
    let raw = GameSession::OF_MAP_MANAGER.call(m, [map_manager_handle(m, ctx)?.addr()])?;
    let Some(session) = GameSession::from_addr(raw) else {
        return Err("the map manager has no session".to_string().into());
    };
    if !session.is_class(m, GameSession::CLASS)? {
        return Err("the map manager has no session".to_string().into());
    }
    Ok(session)
}

pub use eu4_harmony_core_native::objects::campaign::functions::IS_PAUSED;

pub fn named(tag: Tag) -> eu4_harmony_remote::CountryTag {
    eu4_harmony_remote::CountryTag(tag.letters())
}

/// Base address and element count of the game's contiguous province array.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProvinceArray {
    pub first: usize,
    pub count: usize,
}

impl ProvinceArray {
    /// Returns the province handle at `index`, or `None` when out of bounds.
    #[inline]
    pub fn get(self, index: usize) -> Option<Province> {
        (index < self.count).then(|| Province::at_index(self.first, index)).flatten()
    }
}

/// First province and count, cross-checked between the map and `world`.
pub fn province_array(m: &Memory, world: NativeWorld) -> GResult<ProvinceArray> {
    let Some(the_map) = Map::current(m)? else {
        return Err("no map".to_string().into());
    };
    let (first, end) = the_map.provinces().bounds(m)?;
    let count = containers::span(first, end, Province::SIZE, MAX_PROVINCES)?;
    if count == 0 || world.provinces(m)? != first {
        return Err("world and map province arrays differ".to_string().into());
    }
    Ok(ProvinceArray { first, count })
}

/// How many provinces `owner` owns in `world`, which need not have a player.
pub fn owned_provinces(m: &Memory, world: NativeWorld, owner: Tag) -> GResult<usize> {
    let provinces = province_array(m, world)?;
    let mut owned = 0;
    for index in 0..provinces.count {
        if let Some(prov) = provinces.get(index) {
            if prov.owner(m)? == owner {
                owned += 1;
            }
        }
    }
    Ok(owned)
}

/// Tags of `c`'s direct subjects (`Country::SUBJECTS`).
pub fn direct_subjects(m: &Memory, c: Country) -> GResult<Vec<Tag>> {
    const MOST_SUBJECTS: usize = 512;
    Ok(c.subjects().read(m, MOST_SUBJECTS)?.into_iter().filter(|t| t.valid()).collect())
}

/// `tag`, and its direct subjects when `include_subjects` is true (deduplicated).
pub fn country_and_subjects(m: &Memory, tag: Tag, c: Country, include_subjects: bool) -> GResult<Vec<Tag>> {
    let mut tags = vec![tag];
    if include_subjects {
        for sub in direct_subjects(m, c)? {
            if !tags.iter().any(|t| t.index() == sub.index()) {
                tags.push(sub);
            }
        }
    }
    Ok(tags)
}

/// The provinces `owner` owns in `world`, in array order.
pub fn provinces_owned_by(m: &Memory, world: NativeWorld, owner: Tag) -> GResult<Vec<Province>> {
    provinces_owned_by_any(m, world, &[owner])
}

/// Every province in `world` owned by one of `owners`, in array order.
pub fn provinces_owned_by_any(m: &Memory, world: NativeWorld, owners: &[Tag]) -> GResult<Vec<Province>> {
    let provinces = province_array(m, world)?;
    let mut matched = Vec::new();
    for index in 0..provinces.count {
        if let Some(prov) = provinces.get(index) {
            let owner = prov.owner(m)?;
            if owner.valid() && owners.iter().any(|t| t.index() == owner.index()) {
                matched.push(prov);
            }
        }
    }
    Ok(matched)
}

pub const MAX_PROVINCES: usize = 50_000;
pub const MAX_UNITS: usize = 100_000;

/// Dependency points owned by the shared game-world primitives.
pub fn points() -> Vec<Point> {
    let mut points = vec![
        Point::keep(IS_PAUSED, "40 53 48 83 ec 20 80 79 48 00 48 8b d9 74 0e", "pause query"),
        Point::keep(TOGGLE_PAUSE, "40 53 48 83 ec 20 80 79 48 00 48 8b d9 75 5c", "pause toggle").uses(&[PauseState::PLAYER_PAUSED]),
    ];
    points.extend(commands::points());
    points.extend(player::points());
    points.extend(conditions::points());
    points.extend(power::points());
    points.extend(modifiers::points());
    points.extend(envoys::points());
    points
}

#[cfg(test)]
mod tests {
    use super::{unbulleted, view, As, Caller, View};

    #[cfg(not(miri))]
    fn declared_for_tests() -> Vec<super::Point> {
        let mut all = super::points();
        all.extend(eu4_harmony_core_native::objects::points());
        all
    }

    #[cfg(not(miri))]
    extern "C" fn register_test_points_provider() {
        eu4_harmony_core_native::points::set_fallback_declared(declared_for_tests);
    }

    #[cfg(not(miri))]
    #[used]
    #[unsafe(link_section = ".CRT$XCU")]
    static REGISTER_TEST_POINTS: extern "C" fn() = register_test_points_provider;

    #[test]
    fn a_reason_loses_the_check_s_bullet_and_the_text_s_own_dash() {
        assert_eq!(unbulleted("- －提升政府等级你至少需要 50 威望。"), "提升政府等级你至少需要 50 威望。");
        assert_eq!(unbulleted("• 你已经借贷了56笔贷款"), "你已经借贷了56笔贷款");
        assert_eq!(unbulleted("你没有外交官可供派遣。"), "你没有外交官可供派遣。");
    }

    #[test]
    fn extensions_and_requests_as_the_game_read_the_full_view_and_as_the_player_the_players() {
        assert_eq!(view(Caller::Extension(0)), View::Full);
        assert_eq!(view(Caller::Remote(As::Player)), View::Player);
        assert_eq!(view(Caller::Remote(As::Game)), View::Full);
    }
}
