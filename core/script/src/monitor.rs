//! Keep campaign data between frames, never across loads. Collect first and
//! run script only after releasing all locks and native collection iterators.
use crate::{
    catalogue::{
        Action::{self, *},
        Source,
    },
    changes::modifiers::{Change, Changes},
    on_actions,
};
use eu4_harmony_core_base::log;
use eu4_harmony_core_native::{memory::Memory, objects::RouteOptions};
use eu4_harmony_core_world::{self as world, conditions::Scope, GResult, Tag, World};
use eu4_harmony_remote::Date;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
};

#[derive(Default)]
pub(crate) struct Enabled {
    actions: BTreeSet<Action>,
    sources: BTreeSet<Source>,
}
impl Enabled {
    pub fn has(&self, a: Action) -> bool {
        self.actions.contains(&a)
    }
    pub fn reads(&self, s: Source) -> bool {
        self.sources.contains(&s)
    }
    fn needs_day(&self) -> bool {
        self.reads(Source::Session) || self.reads(Source::Pulse)
    }
    fn read(m: &Memory) -> GResult<Self> {
        let mut enabled = Self::default();
        for &a in Action::ALL {
            if on_actions::find(m, a.name())?.is_some() {
                enabled.actions.insert(a);
                enabled.sources.insert(a.source());
            }
        }
        Ok(enabled)
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Root {
    Country(Tag),
    Province(u32),
}

// A rebel faction has a distinct tag kind, but REB, NAT and PIR occupy
// ordinary country slots. Use the indices of this world for both scopes.
pub(super) fn ordinary(tag: Tag, special: &[i32; 3]) -> bool {
    tag.normal() && !special.contains(&i32::from(tag.index()))
}

#[derive(Debug, PartialEq)]
pub(crate) struct Event {
    pub action: Action,
    root: Root,
    from: Option<Tag>,
    expected_owner: Option<Tag>,
    surviving_army: Option<u64>,
}
impl Event {
    fn permitted(&self, special: &[i32; 3]) -> bool {
        if let Root::Country(tag) = self.root {
            if !ordinary(tag, special) {
                return false;
            }
        }
        self.from.is_none_or(|tag| ordinary(tag, special) || (self.action.source() == Source::Control && tag.letters() == *b"REB"))
    }

    pub fn country(action: Action, c: Tag) -> Self {
        Self { action, root: Root::Country(c), from: None, expected_owner: None, surviving_army: None }
    }
    pub fn province(action: Action, p: u32) -> Self {
        Self { action, root: Root::Province(p), from: None, expected_owner: None, surviving_army: None }
    }
    pub fn from(mut self, t: Tag) -> Self {
        self.from = t.valid().then_some(t);
        self
    }
    pub fn if_surviving(mut self, id: u64) -> Self {
        self.surviving_army = Some(id);
        self
    }
    pub fn while_owned_by(mut self, tag: Tag) -> Self {
        self.expected_owner = Some(tag);
        self
    }
    // A transfer of ownership may set control before or after assigning
    // the new owner. Check only the affected province, before any script runs.
    fn applies(&self, m: &Memory, w: &World) -> bool {
        // A wipe also clears the battle pointer, before destroying the army.
        // Resolve only detachments queued by a hook, once before dispatch.
        if let Some(id) = self.surviving_army {
            let Some(tag) = self.from else { return false };
            return world::country(m, w, tag)
                .and_then(|c| Ok(c.units().read(m, world::MAX_UNITS)?))
                .is_ok_and(|units| units.iter().any(|u| u.id(m).ok() == Some(id)));
        }
        let (Root::Province(id), Some(owner)) = (&self.root, self.expected_owner) else { return true };
        world::province_array(m, w.world).ok().and_then(|a| a.get(*id as usize)).and_then(|p| p.owner(m).ok()) == Some(owner)
    }
    fn run(&self, m: &Memory) -> GResult<()> {
        let (_from, mut scope) = match (&self.root, self.from) {
            (Root::Country(c), Some(from)) if c.normal() => {
                let (f, scope) = Scope::with_country_from(m, *c, from)?;
                (Some(f), scope)
            }
            (Root::Province(id), Some(from)) if *id > 0 => {
                let (f, scope) = Scope::province_with_country_from(m, *id, from)?;
                (Some(f), scope)
            }
            (Root::Country(c), None) if c.normal() => (None, Scope::new(m, *c, 0)?),
            (Root::Province(id), None) if *id > 0 => (None, Scope::new(m, Tag(RouteOptions::NO_TAG), *id)?),
            _ => return Ok(()),
        };
        on_actions::perform(m, self.action.name(), &mut scope)
    }
}

#[derive(Default)]
struct Campaign {
    awaiting_load: bool,
    special: [i32; 3],
    skip_first_day: bool,
    enabled: Option<Enabled>,
    day: Option<i32>,
    player: Option<Tag>,
    observed: Vec<Event>,
    wars: Vec<crate::changes::wars::Change>,
    // One constructor precedes ID assignment. Match by identity only,
    // never dereference a stored address, and expire it at the next frame.
    new_armies: BTreeSet<usize>,
    // Child ID to source ID, only between creation and placement.
    splits: BTreeMap<u64, u64>,
    modifiers: Changes,
}
static STATE: Mutex<Option<Campaign>> = Mutex::new(None);
// Native setters also run on paths that have no script subscribers. Avoid
// taking the campaign lock or allocating a before-image on those paths.
static WATCHED: AtomicU64 = AtomicU64::new(0);

pub fn reset() {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    WATCHED.store(0, Ordering::Release);
    *state = None;
}

/// Discard the old world's observations immediately. Keep only calendar
/// progress in case the loader returns to the same playable game.
pub fn transition(loading: bool) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    WATCHED.store(0, Ordering::Release);
    state.get_or_insert_default().transition(loading);
}

pub fn session_began(read_save: bool) {
    if let Some(c) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        c.begin(read_save);
    }
}

pub(super) fn watches(source: Source) -> bool {
    WATCHED.load(Ordering::Acquire) & (1 << source as u32) != 0
}

pub fn frame(m: &Memory, w: &World) {
    let batch = {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        state.get_or_insert_with(Campaign::default).collect(m, w)
    };
    match batch {
        Ok(events) => {
            for event in events {
                if let Err(e) = event.run(m) {
                    log!("{} failed: {}", event.action.name(), e.message);
                }
            }
        }
        Err(e) => log!("on action collection failed: {}", e.message),
    }
}

pub(super) fn modifier(change: Change) {
    if let Some(c) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        c.modifiers.push(change);
    }
}

pub(super) fn constructed(identity: usize) {
    if let Some(c) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        c.new_armies.insert(identity);
    }
}

pub(super) fn registered(identity: usize, owner: Option<Tag>) {
    if let Some(c) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        c.register_army(identity, owner);
    }
}

pub(super) fn split_started(child: u64, source: u64) {
    if let Some(c) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        c.splits.insert(child, source);
    }
}

pub(super) fn split_source(child: u64) -> Option<u64> {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut()?.splits.remove(&child)
}

pub(super) fn war_change(change: crate::changes::wars::Change) {
    if let Some(c) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        c.wars.push(change);
    }
}

pub(super) fn observe(event: Event) {
    if let Some(c) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        c.observe(event);
    }
}

impl Campaign {
    fn transition(&mut self, loading: bool) {
        *self = Self { awaiting_load: loading, day: self.day, skip_first_day: self.day.is_some() && self.skip_first_day, ..Self::default() };
    }

    fn begin(&mut self, read_save: bool) {
        if std::mem::take(&mut self.awaiting_load) && read_save {
            self.day = None;
            self.skip_first_day = true;
        }
    }

    fn register_army(&mut self, identity: usize, owner: Option<Tag>) {
        if self.new_armies.remove(&identity) {
            if let Some(tag) = owner {
                self.observe(Event::country(ArmyCreated, tag));
            }
        }
    }

    // A single script can change the same object more than once before a frame.
    fn observe(&mut self, event: Event) {
        if self.enabled.as_ref().is_some_and(|enabled| enabled.has(event.action)) {
            self.observed.push(event);
        }
    }

    fn collect(&mut self, m: &Memory, w: &World) -> GResult<Vec<Event>> {
        if self.enabled.is_none() {
            let enabled = Enabled::read(m)?;
            self.special = world::special_countries(m)?;
            let mask = enabled.sources.iter().fold(0u64, |bits, &s| bits | (1 << s as u32));
            self.enabled = Some(enabled);
            WATCHED.store(mask, Ordering::Release);
        }
        let enabled = self.enabled.as_ref().unwrap();
        let mut events = std::mem::take(&mut self.observed);
        for change in self.wars.drain(..) {
            change.emit(&mut events);
        }
        self.new_armies.clear();
        self.splits.clear();
        self.modifiers.drain(&mut events);
        events.retain(|e| enabled.has(e.action) && e.permitted(&self.special) && e.applies(m, w));
        if enabled.actions.is_empty() {
            return Ok(events);
        }
        let player = w.player.own();
        if let Some(old) = self.player.replace(player) {
            if old != player && enabled.has(PlayerCountryChanged) && ordinary(old, &self.special) && ordinary(player, &self.special) {
                events.push(Event::country(PlayerCountryChanged, player).from(old));
            }
        }
        let day = w.date.div_euclid(24);
        if self.day != Some(day) && enabled.needs_day() {
            let due = Calendar::due(enabled, self.day, day, self.skip_first_day);
            if !due.is_empty() {
                // Only per-country pulses need the entire list. Global actions
                // share the first living country, even in observe mode.
                let mut first = true;
                for tag in world::country_tags(m, w)? {
                    let tag = tag?;
                    if ordinary(tag, &self.special) && world::country(m, w, tag)?.owned_count(m)? > 0 {
                        if first {
                            events.extend(due.global.iter().map(|&a| Event::country(a, tag)));
                            first = false;
                        }
                        if due.per_country.is_empty() {
                            break;
                        }
                        events.extend(due.per_country.iter().map(|&a| Event::country(a, tag)));
                    }
                }
            }
            if self.day.replace(day).is_some() {
                self.skip_first_day = true;
            }
        }
        Ok(events)
    }
}

/// Decide which actions can fire before enumerating countries. A new game
/// or a save load alone should cost no country lookups on subsequent days.
#[derive(Default)]
struct Calendar {
    global: Vec<Action>,
    per_country: Vec<Action>,
}
impl Calendar {
    fn is_empty(&self) -> bool {
        self.global.is_empty() && self.per_country.is_empty()
    }

    fn due(enabled: &Enabled, old: Option<i32>, day: i32, skip_first: bool) -> Self {
        let mut due = Self::default();
        let mut add = |a| {
            if enabled.has(a) {
                match a.source() {
                    Source::Pulse => due.per_country.push(a),
                    _ => due.global.push(a),
                }
            }
        };
        if old.is_none() {
            add(if skip_first { SaveLoaded } else { NewGame });
            return due;
        }
        if !skip_first {
            add(FirstDay);
        }
        add(GlobalDailyPulse);
        add(DailyPulse);
        if enabled.has(WeeklyPulse) || enabled.has(QuarterlyPulse) || enabled.has(GlobalMonthlyPulse) || enabled.has(GlobalYearlyPulse) {
            let periods = Periods::between(old, day);
            if periods.month {
                add(GlobalMonthlyPulse);
            }
            if periods.year {
                add(GlobalYearlyPulse);
            }
            if periods.week {
                add(WeeklyPulse);
            }
            if periods.quarter {
                add(QuarterlyPulse);
            }
        }
        due
    }
}

#[derive(Default, Debug, PartialEq)]
struct Periods {
    week: bool,
    month: bool,
    quarter: bool,
    year: bool,
}
impl Periods {
    fn between(old: Option<i32>, day: i32) -> Self {
        let Some(old) = old else { return Self::default() };
        let (y, m, _) = Date(day * 24).ymd();
        let (oy, om, _) = Date(old * 24).ymd();
        let year = y != oy;
        Self { week: old.div_euclid(7) != day.div_euclid(7), month: year || m != om, quarter: year || (m - 1) / 3 != (om - 1) / 3, year }
    }
}

pub fn diplomacy(m: &Memory, a: eu4_harmony_core_native::objects::DiplomaticAction) {
    if !watches(Source::Diplomacy) {
        return;
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(c) = state.as_mut() else { return };
    let Some(enabled) = &c.enabled else { return };
    if !enabled.reads(Source::Diplomacy) {
        return;
    }
    let (Ok(token), Ok(offer), Ok(state), Ok(from), Ok(to)) = (a.kind_token(m), a.offer(m), a.state(m), a.from(m), a.to(m)) else { return };
    let Some(kind) = world::commands::type_name(m, token) else { return };
    if let Some(event) = diplomatic_event(&kind, offer, state, from, to) {
        c.observe(event);
    }
}

fn diplomatic_event(kind: &str, offer: bool, state: i32, from: Tag, to: Tag) -> Option<Event> {
    use eu4_harmony_core_native::objects::DiplomaticAction as D;
    match (kind, offer, state) {
        ("callaction", _, D::ACCEPTED) => Some(Event::country(CallToArmsAccepted, to).from(from)),
        ("callaction", _, D::DECLINED) => Some(Event::country(CallToArmsDeclined, to).from(from)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_successful_pending_load_starts_a_loaded_game() {
        let mut c = Campaign::default();
        c.transition(true);
        c.transition(false); // Back from a preview to a historical bookmark.
        c.begin(true);
        assert!(!c.skip_first_day);
        c.day = Some(10);
        c.transition(false); // Reset before an in-game load.
        c.transition(true);
        c.begin(false);
        assert_eq!(c.day, Some(10));
        assert!(!c.skip_first_day);
        c.transition(true);
        c.begin(true);
        assert_eq!(c.day, None);
        assert!(c.skip_first_day);
        c.day = Some(20);
        c.begin(true); // A country switch cannot replay the last read.
        assert_eq!(c.day, Some(20));
    }

    #[test]
    fn special_slots_are_excluded_except_the_previous_rebel_controller() {
        let special = [5, 6, 7];
        for (index, letters) in [(5u64, b"REB"), (6, b"NAT"), (7, b"PIR")] {
            let tag = Tag((1 << 56) | (index << 32) | u32::from_le_bytes([letters[0], letters[1], letters[2], 0]) as u64);
            assert!(tag.normal());
            assert!(!Event::country(ArmyCreated, tag).permitted(&special));
            assert!(!Event::province(ArmyArrived, 1).from(tag).permitted(&special));
            assert_eq!(Event::province(ProvinceLiberated, 1).from(tag).permitted(&special), index == 5);
        }
        assert!(Event::province(RebelsSpawned, 1).permitted(&special));
    }

    #[test]
    fn native_subscriptions_do_not_require_world_scans() {
        let mut enabled = Enabled::default();
        for a in [
            DisasterProgressStarted,
            RebelFactionCreated,
            RebelFactionRemoved,
            ProvinceOccupied,
            CountryModifierExpired,
            ArmyEnterProvince,
            IdeaTaken,
            StabilityIncreased,
            InstitutionSpawned,
            MerchantArrived,
            AdvisorDied,
            LeaderDied,
            RulerTraitGained,
            HeirTraitGained,
            LoanTaken,
            LoanExtended,
            OpinionModifierAdded,
            OpinionModifierRemoved,
            TruceStarted,
            TruceExpired,
            SpyDiscovered,
            SeparatePeace,
            WarJoined,
            WarLeft,
            WarLeaderChanged,
            ArmyDestroyed,
            ShipSunk,
            ShipCompleted,
            ArmyCreated,
            ArmyEmbarked,
            ArmyDisembarked,
            ArmyRetreatStarted,
            ArmyRetreatEnded,
            BattleStarted,
            ArmyJoinedBattle,
            ArmyLeftBattle,
            BattlePhaseChanged,
            FortBreached,
            AssaultFailed,
            SiegeStarted,
            SiegeAbandoned,
            RebelsSpawned,
            RebelsDefeated,
            BlockadeStarted,
            BlockadeEnded,
            InstitutionPresent,
            ProvinceDiscovered,
            CoreLost,
        ] {
            enabled.sources.insert(a.source());
            enabled.actions.insert(a);
        }
        assert!(!enabled.needs_day());
        for action in Action::ALL {
            if !matches!(action.source(), Source::Session | Source::Pulse) {
                enabled.sources.insert(action.source());
                enabled.actions.insert(*action);
            }
        }
        assert!(!enabled.needs_day());
        enabled.sources.insert(Source::Pulse);
        assert!(enabled.needs_day());
        assert!(Action::ALL.iter().all(|a| (a.source() as u32) < u64::BITS));
    }

    #[test]
    fn calendar_only_needs_countries_on_subscribed_dates() {
        let mut enabled = Enabled { actions: [NewGame, SaveLoaded, FirstDay, PlayerCountryChanged].into(), ..Default::default() };
        assert_eq!(Calendar::due(&enabled, None, 10, false).global, [NewGame]);
        assert_eq!(Calendar::due(&enabled, None, 10, true).global, [SaveLoaded]);
        assert_eq!(Calendar::due(&enabled, Some(10), 11, false).global, [FirstDay]);
        assert!(Calendar::due(&enabled, Some(10), 11, true).is_empty());
        enabled.actions = [WeeklyPulse].into();
        assert!(Calendar::due(&enabled, Some(5), 6, true).is_empty());
        let week = Calendar::due(&enabled, Some(6), 7, true);
        assert!(week.global.is_empty());
        assert_eq!(week.per_country, [WeeklyPulse]);
        enabled.actions = [GlobalYearlyPulse, GlobalMonthlyPulse, GlobalDailyPulse, QuarterlyPulse, DailyPulse].into();
        let jan = Date::from_ymd(1445, 1, 1).unwrap().0 / 24;
        let due = Calendar::due(&enabled, Some(jan - 1), jan, true);
        assert_eq!(due.global, [GlobalDailyPulse, GlobalMonthlyPulse, GlobalYearlyPulse]);
        assert_eq!(due.per_country, [DailyPulse, QuarterlyPulse]);
    }

    #[test]
    fn calendar_boundaries_are_independent_of_the_start_date() {
        let day = |year, month, day| Date::from_ymd(year, month, day).unwrap().0 / 24;
        let jan = day(1445, 1, 1);
        assert_eq!(Periods::between(None, jan), Periods::default());
        let p = Periods::between(Some(jan - 1), jan);
        assert!(p.month && p.quarter && p.year);
        let feb = day(1445, 2, 1);
        let p = Periods::between(Some(feb - 1), feb);
        assert!(p.month && !p.quarter && !p.year);
        assert!(!Periods::between(Some(5), 6).week);
        assert!(Periods::between(Some(6), 7).week);
    }

    #[test]
    fn registration_consumes_a_construction_once_even_if_the_first_owner_is_a_rebel() {
        let mut c =
            Campaign { enabled: Some(Enabled { actions: [ArmyCreated].into(), ..Default::default() }), new_armies: [1, 2].into(), ..Default::default() };
        c.register_army(1, None);
        c.register_army(1, Some(Tag(10)));
        c.register_army(2, Some(Tag(20)));
        c.register_army(2, Some(Tag(30)));
        assert_eq!(c.observed, [Event::country(ArmyCreated, Tag(20))]);
    }

    #[test]
    fn observations_keep_same_frame_changes_in_order_only_for_active_subscriptions() {
        let mut c = Campaign::default();
        let tag = Tag(1 << 56);
        let event = |action| Event::province(action, 149).from(tag);
        c.observe(event(ClaimLost));
        c.enabled = Some(Enabled { actions: [ClaimGained, ClaimLost].into(), ..Default::default() });
        for action in [ClaimGained, SiegePhase, ClaimLost, ClaimGained] {
            c.observe(event(action));
        }
        assert_eq!(c.observed, [event(ClaimGained), event(ClaimLost), event(ClaimGained)]);
    }

    #[test]
    fn country_mutations_keep_same_day_restarts_and_short_lived_factions() {
        let mut c = Campaign::default();
        let actions = [DisasterProgressStarted, RebelFactionCreated, RebelFactionRemoved, DisasterProgressStarted];
        c.enabled = Some(Enabled { actions: actions.into(), ..Default::default() });
        for action in actions {
            c.observe(Event::country(action, Tag(1 << 56)));
        }
        assert_eq!(c.observed.into_iter().map(|e| e.action).collect::<Vec<_>>(), actions);
    }

    #[test]
    fn a_call_only_fires_when_answered_and_reverses_the_countries() {
        use eu4_harmony_core_native::objects::DiplomaticAction as D;
        let caller = Tag(1 << 56);
        let ally = Tag(2 << 56);
        assert_eq!(diplomatic_event("callaction", true, D::UNANSWERED, caller, ally), None);
        for (state, a) in [(D::ACCEPTED, CallToArmsAccepted), (D::DECLINED, CallToArmsDeclined)] {
            assert_eq!(diplomatic_event("callaction", true, state, caller, ally), Some(Event::country(a, ally).from(caller)));
        }
        assert_eq!(diplomatic_event("embargoaction", false, D::UNANSWERED, caller, ally), None);
    }

    #[test]
    fn every_subscription_has_a_unique_reference() {
        let names: BTreeSet<_> = Action::ALL.iter().map(|a| a.name()).collect();
        assert_eq!(names.len(), Action::ALL.len());
        assert_eq!(names.len() + 1, crate::CATALOGUE[0].entries.len());
        let catalogue: BTreeSet<_> = crate::CATALOGUE[0].entries.iter().map(|e| e.name).collect();
        assert_eq!(catalogue, names.into_iter().chain([crate::ON_WAR_DECLARED.name]).collect());
    }
}
