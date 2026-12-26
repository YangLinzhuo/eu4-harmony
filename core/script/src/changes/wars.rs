//! Compare one war around a participant operation. The game recursively
//! removes dependents. The outer operation sees the whole side change.
use super::*;
use eu4_harmony_core_native::objects::War;
use std::cell::RefCell;

#[derive(Default)]
struct Active {
    initial: Vec<usize>,
    changing: Vec<usize>,
}

impl Active {
    fn enter(&mut self, war: usize) -> bool {
        if self.changing.contains(&war) {
            return false;
        }
        self.changing.push(war);
        true
    }
}

thread_local! {
    static ACTIVE: RefCell<Active> = const { RefCell::new(Active { initial: Vec::new(), changing: Vec::new() }) };
}

fn declaration(call: &mut Call) {
    call.set_state(ACTIVE.with_borrow(|a| a.initial.len()));
}

fn declared(call: &mut Call) {
    // Also runs when either initial participant failed to join.
    ACTIVE.with_borrow_mut(|a| a.initial.truncate(call.state()));
}

pub(crate) fn participants_ready(war: usize) {
    ACTIVE.with_borrow_mut(|a| {
        if a.initial.last() == Some(&war) {
            a.initial.pop();
        }
    });
}

struct Operation {
    war: usize,
    peace: Option<Settlement>,
    before: Conflict,
}

// A declaration may still replace a subject with its overlord after
// the two principals join. Take the leaders only after initial calls to
// arms, before any on_war_declared script can change the war.
pub(crate) fn created(m: &Memory, address: usize) {
    if !monitor::watches(Source::WarCreation) {
        return;
    }
    let Some(Some(war)) = active(m, address) else { return };
    if let Some(event) = war.created() {
        monitor::observe(event);
    }
}

// The rebel path has its own allocation and no declaration. Other
// callers can be initializing an existing war (e.g. succession).
fn rebel_war(call: &mut Call) {
    let m = call.memory();
    if call.caller() == m.at(0xaa69d7usize) {
        created(&m, call.arg(0));
    }
}

fn join(call: &mut Call) {
    if !monitor::watches(Source::Wars) {
        return;
    }
    let war = call.arg(0);
    if call.caller() == call.memory().at(0x501867usize) {
        ACTIVE.with_borrow_mut(|a| a.initial.push(war));
    } else if !ACTIVE.with_borrow(|a| a.initial.contains(&war)) {
        begin(call);
    }
}

fn begin(call: &mut Call) {
    capture(call, call.arg(0), None);
}

// The game removes signatories and their dependents together. Read the
// principals from this agreement, before it can empty either side.
const FIRST: usize = 0x10;
const SECOND: usize = 0x18;
struct Settlement {
    first: Tag,
    second: Tag,
}
impl Settlement {
    fn signed_by(&self, a: Tag, b: Tag) -> bool {
        (self.first == a && self.second == b) || (self.first == b && self.second == a)
    }
}
fn settlement(call: &mut Call) {
    if !monitor::watches(Source::Wars) || call.arg(1) == 0 {
        return;
    }
    let m = call.memory();
    let agreement = call.arg(0);
    let (Ok(first), Ok(second)) = (m.u64(agreement + FIRST), m.u64(agreement + SECOND)) else { return };
    capture(call, call.arg(1), Some(Settlement { first: Tag(first), second: Tag(second) }));
}

fn capture(call: &mut Call, war: usize, peace: Option<Settlement>) {
    if !monitor::watches(Source::Wars) || war == 0 {
        return;
    }
    let Some(before) = Conflict::read(&call.memory(), war) else { return };
    if !before.ongoing() || !ACTIVE.with_borrow_mut(|a| a.enter(war)) {
        return;
    }
    call.set_state(Box::into_raw(Box::new(Operation { war, before, peace })) as usize);
}

fn end(call: &mut Call) {
    let ptr = call.state() as *mut Operation;
    if ptr.is_null() {
        return;
    }
    call.set_state(0);
    // SAFETY: each successful begin owns one snapshot, including on unwind.
    let op = unsafe { *Box::from_raw(ptr) };
    ACTIVE.with_borrow_mut(|a| a.changing.pop());
    if call.result().is_none() {
        return;
    }
    let m = call.memory();
    // Removal can also end the war. Never follow an address no longer in
    // the world's war list. Keep no native pointer after this call.
    let Some(after) = active(&m, op.war) else { return };
    monitor::war_change(Change { before: op.before, after, peace: op.peace });
}

fn active(m: &Memory, address: usize) -> Option<Option<Conflict>> {
    let w = World::current(m).ok()??;
    let count = w.war_count(m).ok()?;
    if !(0..=10000).contains(&count) {
        return None;
    }
    let data = w.wars(m).ok()?;
    for i in 0..count as usize {
        if m.ptr(data + 8 * i).ok()? == address {
            // On full peace the game empties one side before unlinking
            // the war. A read failure must still suppress this observation.
            return Some(Conflict::read(m, address)?.continuing());
        }
    }
    Some(None)
}

pub(crate) struct Change {
    before: Conflict,
    after: Option<Conflict>,
    peace: Option<Settlement>,
}

impl Change {
    pub(crate) fn emit(&self, out: &mut Vec<Event>) {
        self.before.compare(self.after.as_ref(), self.peace.as_ref(), out);
    }
}

struct Conflict {
    attackers: Vec<Tag>,
    defenders: Vec<Tag>,
}

impl Conflict {
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let war = War::from_addr(address)?;
        if war.vtable(m).ok()? != m.at(classes::WAR) {
            return None;
        }
        let normal = |v: Vec<Tag>| v.into_iter().filter(|t| t.normal()).collect::<Vec<_>>();
        let attackers = normal(war.attackers().read(m, containers::MOST).ok()?);
        let defenders = normal(war.defenders().read(m, containers::MOST).ok()?);
        Some(Self { attackers, defenders })
    }

    fn created(&self) -> Option<Event> {
        let attacker = *self.attackers.first()?;
        let defender = *self.defenders.first()?;
        (attacker != defender).then(|| Event::country(WarCreated, attacker).from(defender))
    }

    fn ongoing(&self) -> bool {
        !self.attackers.is_empty() && !self.defenders.is_empty()
    }

    fn continuing(self) -> Option<Self> {
        self.ongoing().then_some(self)
    }
    fn compare(&self, new: Option<&Self>, peace: Option<&Settlement>, out: &mut Vec<Event>) {
        for (before, enemy, after, opposing) in [
            (&self.attackers, &self.defenders, new.map(|w| &w.attackers), new.map(|w| &w.defenders)),
            (&self.defenders, &self.attackers, new.map(|w| &w.defenders), new.map(|w| &w.attackers)),
        ] {
            if let Some(&opponent) = enemy.first() {
                for &tag in before {
                    if !after.is_some_and(|s| s.contains(&tag)) {
                        out.push(Event::country(WarLeft, tag).from(opponent));
                        if after.is_some() && before.first() != Some(&tag) && peace.is_some_and(|s| s.signed_by(tag, opponent)) {
                            out.push(Event::country(SeparatePeace, tag).from(opponent));
                        }
                    }
                }
            }
            let Some(after) = after else { continue };
            if let (Some(&old), Some(&leader)) = (before.first(), after.first()) {
                if old != leader {
                    out.push(Event::country(WarLeaderChanged, leader).from(old));
                }
            }
            if let Some(&opponent) = opposing.and_then(|s| s.first()) {
                for &tag in after {
                    if !before.contains(&tag) {
                        out.push(Event::country(WarJoined, tag).from(opponent));
                    }
                }
            }
        }
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(0x501862usize, "e8 69 84 88 00", "add the initial attacker to the new war"),
        Point::observe(
            0x501290usize,
            "48 89 4c 24 08 55 53 56 57 41 54 41 55 41 56 41",
            "exclude initial war participants",
            1,
            Some(declaration),
            Some(declared),
        ),
        Point::keep(0xaa69d2usize, "e8 79 f4 2d 00", "initialize a new rebel conflict"),
        Point::observe(0xd85e50usize, "48 89 5c 24 10 44 88 44 24 18 48 89 4c 24 08 55", "initial leaders of a rebel war", 5, Some(rebel_war), None),
        Point::keep(0x990031usize, "48 8b 49 10", "first peace signatory").uses(&[FIRST]),
        Point::keep(0x990309usize, "49 8b 4e 18", "second peace signatory").uses(&[SECOND]),
        Point::observe(0x98ffb0usize, "48 85 d2 0f 84 b9 06 00 00 44 88 44 24 18 48 89", "apply peace to war participants", 9, Some(settlement), Some(end)),
        Point::observe(0xd89cd0usize, "48 89 5c 24 20 44 88 44 24 18 48 89 54 24 10 55", "add a war attacker", 10, Some(join), Some(end)),
        Point::observe(0xd8caf0usize, "48 89 5c 24 20 44 88 44 24 18 48 89 54 24 10 55", "add a war defender", 10, Some(join), Some(end)),
        Point::observe(0xd8ba80usize, "44 89 4c 24 20 44 88 44 24 18 48 89 54 24 10 55", "remove a war attacker", 5, Some(begin), Some(end)),
        Point::observe(0xd8e6b0usize, "44 89 4c 24 20 44 88 44 24 18 48 89 54 24 10 48", "remove a war defender", 5, Some(begin), Some(end)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cascading_changes_share_the_outer_snapshot_of_each_war() {
        let mut active = Active::default();
        assert!(active.enter(1));
        assert!(active.enter(2));
        assert!(!active.enter(1));
        assert_eq!(active.changing.pop(), Some(2));
        assert!(!active.enter(1));
        assert_eq!(active.changing.pop(), Some(1));
        assert!(active.enter(1));
    }

    #[test]
    fn creation_requires_two_distinct_leaders_and_ignores_dependents() {
        let attacker = Tag(1 << 56);
        let defender = Tag(2 << 56);
        let mut war = Conflict { attackers: vec![attacker, Tag(3 << 56)], defenders: vec![] };
        assert_eq!(war.created(), None);
        war.defenders.push(attacker);
        assert_eq!(war.created(), None);
        war.defenders.insert(0, defender);
        assert_eq!(war.created(), Some(Event::country(WarCreated, attacker).from(defender)));
    }

    #[test]
    fn only_the_signatory_gets_separate_peace_when_a_subject_also_leaves() {
        let leader = Tag(1 << 56);
        let ally = Tag(2 << 56);
        let subject = Tag(3 << 56);
        let enemy = Tag(4 << 56);
        let war = |defenders| Conflict { attackers: vec![enemy], defenders };
        let before = war(vec![leader, ally, subject]);
        let after = war(vec![leader]);
        let mut events = Vec::new();
        before.compare(Some(&after), Some(&Settlement { first: ally, second: enemy }), &mut events);
        assert_eq!(
            events,
            [Event::country(WarLeft, ally).from(enemy), Event::country(SeparatePeace, ally).from(enemy), Event::country(WarLeft, subject).from(enemy)]
        );
    }
    #[test]
    fn an_empty_side_ends_the_war_even_before_unlinking() {
        let attacker = Tag(1 << 56);
        let defender = Tag(2 << 56);
        let ally = Tag(3 << 56);
        let war = Conflict { attackers: vec![attacker], defenders: vec![defender, ally] };
        let empty = Conflict { attackers: vec![], defenders: vec![defender, ally] };
        let mut events = Vec::new();
        war.compare(empty.continuing().as_ref(), Some(&Settlement { first: attacker, second: defender }), &mut events);
        assert_eq!(
            events,
            [Event::country(WarLeft, attacker).from(defender), Event::country(WarLeft, defender).from(attacker), Event::country(WarLeft, ally).from(attacker),]
        );
    }

    #[test]
    fn separate_peace_requires_a_signatory_and_a_continuing_war() {
        let leader = Tag(1 << 56);
        let ally = Tag(2 << 56);
        let enemy = Tag(3 << 56);
        let war = |attackers| Conflict { attackers, defenders: vec![enemy] };
        let old = war(vec![leader, ally]);
        let now = war(vec![leader]);
        let mut events = Vec::new();
        old.compare(Some(&now), None, &mut events);
        assert_eq!(events, [Event::country(WarLeft, ally).from(enemy)]);
        events.clear();
        let peace = Settlement { first: enemy, second: ally };
        old.compare(Some(&now), Some(&peace), &mut events);
        assert_eq!(events, [Event::country(WarLeft, ally).from(enemy), Event::country(SeparatePeace, ally).from(enemy)]);
        events.clear();
        old.compare(None, Some(&peace), &mut events);
        assert!(events.iter().all(|e| e.action == WarLeft));
    }
}
