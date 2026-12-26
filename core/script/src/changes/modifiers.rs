//! Capture only the changed object's named modifiers at the native operation.
//! A same-frame remove and reapply can replace the duration. Keep unmatched
//! insertions and removals even if a modifier lives for less than a frame.
use super::{province_id, setter, Call, Watch};
use crate::{
    catalogue::{Action::*, Source},
    monitor::{self, Event},
};
use eu4_harmony_core_native::{
    containers,
    memory::{hooked_memory, Memory},
    objects::NamedModifier,
    points::Point,
};
use eu4_harmony_core_world::{Country, Province, Tag};
use std::{cell::Cell, collections::BTreeMap};
const EXPIRY_FLAG: usize = 0x48;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    Country(Tag),
    Province(u32),
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct Item {
    set: usize,
    end: Option<i32>,
}
impl Item {
    fn read(m: &Memory, modifier: NamedModifier) -> Option<Self> {
        let set = modifier.set(m).ok()??.addr();
        let end = modifier.expires(m).ok()?;
        Some(Self { set, end: (end > NamedModifier::NEVER && !modifier.permanent(m).ok()?).then_some(end) })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Added,
    Removed,
    Expired,
    Refreshed,
}
pub(crate) struct Change {
    owner: Owner,
    item: Item,
    kind: Kind,
}
impl Change {
    fn event(&self) -> Event {
        use Kind::*;
        match self.owner {
            Owner::Country(tag) => Event::country(
                match self.kind {
                    Added => CountryModifierAdded,
                    Removed => CountryModifierRemoved,
                    Expired => CountryModifierExpired,
                    Refreshed => CountryModifierRefreshed,
                },
                tag,
            ),
            Owner::Province(id) => Event::province(
                match self.kind {
                    Added => ProvinceModifierAdded,
                    Removed => ProvinceModifierRemoved,
                    Expired => ProvinceModifierExpired,
                    Refreshed => ProvinceModifierRefreshed,
                },
                id,
            ),
        }
    }
}

#[derive(Default)]
pub(crate) struct Changes(Vec<Change>);
impl Changes {
    pub(crate) fn push(&mut self, change: Change) {
        self.0.push(change);
    }
    pub(crate) fn drain(&mut self, out: &mut Vec<Event>) {
        #[derive(PartialEq, Eq, PartialOrd, Ord)]
        enum Key {
            Country(u64, usize),
            Province(u32, usize),
        }
        let mut removed = BTreeMap::<Key, Vec<usize>>::new();
        let mut batch: Vec<Option<Change>> = Vec::new();
        for mut change in self.0.drain(..) {
            let key = match change.owner {
                Owner::Country(t) => Key::Country(t.0, change.item.set),
                Owner::Province(id) => Key::Province(id, change.item.set),
            };
            if change.kind == Kind::Removed {
                removed.entry(key).or_default().push(batch.len());
            } else if change.kind == Kind::Added {
                if let Some(indices) = removed.get_mut(&key) {
                    // A set can have several copies. Match unchanged end dates first.
                    let same = indices.iter().position(|&i| batch[i].as_ref().is_some_and(|c| c.item.end == change.item.end));
                    if let Some(i) = same.map(|i| indices.swap_remove(i)).or_else(|| indices.pop()) {
                        batch[i] = None;
                        // Province script skips insertion when the key already
                        // exists. A real removal and reinsertion is observable
                        // even when both instances expire on the same day.
                        if same.is_some() && matches!(change.owner, Owner::Country(_)) {
                            continue;
                        }
                        change.kind = Kind::Refreshed;
                    }
                }
            }
            batch.push(Some(change));
        }
        out.extend(batch.iter().flatten().map(Change::event));
    }
}

struct Named<const PROVINCE: bool> {
    owner: Owner,
    items: BTreeMap<usize, Item>,
    expiring: bool,
}
impl<const PROVINCE: bool> Watch for Named<PROVINCE> {
    const SOURCE: Source = if PROVINCE { Source::ProvinceModifiers } else { Source::CountryModifiers };
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let (owner, modifiers) = if PROVINCE {
            let p = Province::from_addr(address)?;
            (Owner::Province(province_id(p.id(m).ok()?)?), p.named_modifiers().read(m, containers::MOST).ok()?)
        } else {
            let c = Country::from_addr(address)?;
            (Owner::Country(c.tag(m).ok()?), c.named_modifiers().read(m, containers::MOST).ok()?)
        };
        let items = modifiers.into_iter().filter_map(|v| Some((v.addr(), Item::read(m, v)?))).collect();
        Some(Self { owner, items, expiring: !PROVINCE && EXPIRING.get() == address })
    }
    fn report(self, now: Self, _emit: impl FnMut(Event)) {
        for (id, &item) in &self.items {
            if now.items.get(id) != Some(&item) {
                let kind = if self.expiring { Kind::Expired } else { Kind::Removed };
                monitor::modifier(Change { owner: self.owner, item, kind });
            }
        }
        for (id, &item) in &now.items {
            if self.items.get(id) != Some(&item) {
                monitor::modifier(Change { owner: now.owner, item, kind: Kind::Added });
            }
        }
    }
}

// The country cleanup and an explicit removal can unlink the same
// modifier on its last day. Carry the predicate of the enclosing filter
// through the unlink without scanning the country's list on every tick.
thread_local! {
    static EXPIRING: Cell<usize> = const { Cell::new(0) };
}

fn filter(call: &mut Call) {
    if monitor::watches(Source::CountryModifiers) {
        let expiry = [0x2ed2bausize, 0x2ee579].into_iter().any(|rva| call.caller() == call.memory().at(rva));
        let previous = EXPIRING.replace(if expiry { call.arg(0) } else { 0 });
        call.set_state(previous.wrapping_add(1));
    }
}

fn filtered(call: &mut Call) {
    if call.state() != 0 {
        EXPIRING.set(call.state() - 1);
    }
}

fn detached(address: usize, modifier: usize, kind: Kind) -> Option<()> {
    if !monitor::watches(Source::ProvinceModifiers) {
        return None;
    }
    let m = &hooked_memory();
    let p = Province::from_addr(address)?;
    let item = Item::read(m, NamedModifier::from_addr(modifier)?)?;
    monitor::modifier(Change { owner: Owner::Province(province_id(p.id(m).ok()?)?), item, kind });
    Some(())
}

eu4_harmony_core_native::mid_hook! {
    EXPIRE(ctx) -> Done = 0x9f76b7 => {
        // SAFETY: R15 is the unlinked object. Replay the vtable load and
        // deleting destructor argument before the game frees it.
        ctx.rax=unsafe{*(ctx.r15 as *const usize)};
        ctx.rdx=1;
        let _ = detached(ctx.r14, ctx.r15, Kind::Expired);
        Exit::Done
    }
}
eu4_harmony_core_native::mid_hook! {
    TRANSFER(ctx) -> Done = 0xa009ee => {
        // SAFETY: same destructor sequence on ownership change.
        ctx.rax=unsafe{*(ctx.r15 as *const usize)};
        ctx.rdx=1;
        let _ = detached(ctx.r14, ctx.r15, Kind::Removed);
        Exit::Done
    }
}

fn extended(address: usize, modifier: usize) -> Option<()> {
    if !monitor::watches(Source::CountryModifiers) {
        return None;
    }
    let m = hooked_memory();
    let owner = Owner::Country(Country::from_addr(address)?.tag(&m).ok()?);
    let item = Item::read(&m, NamedModifier::from_addr(modifier)?)?;
    monitor::modifier(Change { owner, item, kind: Kind::Refreshed });
    Some(())
}

eu4_harmony_core_native::mid_hook! {
    EXTEND(ctx) -> Done = 0x328c28 => {
        // The new end date is strictly later. The absent-key branch calls
        // insertion instead. RBP is the country and RDX the existing entry.
        // SAFETY: replay the two checked stores before leaving this branch.
        unsafe {
            *((ctx.rdx + NamedModifier::EXPIRES) as *mut i32)=ctx.rax as i32;
            *((ctx.rdx + EXPIRY_FLAG) as *mut u8)=0;
        }
        let _ = extended(ctx.frame_addr(0), ctx.rdx);
        Exit::Done
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(0x328b57usize, "48 8b e9", "country in RBP while extending a modifier"),
        Point::mid_hook(0x328c21usize, "89 42 44 c6 42 48 00", "extend a country modifier", &EXTEND).uses(&[NamedModifier::EXPIRES, EXPIRY_FLAG]),
        setter::<Named<false>>(0x3283c0, "40 56 41 56 48 83 ec 28", "insert a named country modifier", 3),
        Point::keep(0x2ed290usize, "48 8d 05 11 99 96 01", "select the country modifier expiry predicate"),
        Point::keep(0x2ee551usize, "48 8d 05 50 86 96 01", "select the expiry predicate during the country update"),
        Point::keep(0x2ed2b5usize, "e8 f6 b5 03 00", "filter expired country modifiers"),
        Point::keep(0x2ee574usize, "e8 37 a3 03 00", "filter expired country modifiers during the country update"),
        Point::observe(0x3288b0usize, "48 89 5c 24 18 48 89 54 24 10 55 56 57 41 54 41", "filter named country modifiers", 2, Some(filter), Some(filtered)),
        setter::<Named<false>>(0x3286e0, "48 89 5c 24 08 57 48 83 ec 20", "unlink a named country modifier", 2),
        setter::<Named<true>>(0x9f9de0, "48 89 5c 24 08 48 89 6c 24 18 56 57 41 54 41 56", "insert a named province modifier", 5),
        setter::<Named<true>>(0x9f9cc0, "48 89 5c 24 10 48 89 6c 24 18 56 57 41 54 41 56", "remove named province modifiers", 2),
        Point::mid_hook(0x9f76afusize, "49 8b 07 ba 01 00 00 00", "expired province modifier", &EXPIRE),
        Point::mid_hook(0xa009e6usize, "49 8b 07 ba 01 00 00 00", "province modifier removed on transfer", &TRANSFER),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transition(owner: Owner, kind: Kind, end: Option<i32>) -> Change {
        Change { owner, item: Item { set: 1, end }, kind }
    }

    #[test]
    fn extension_keeps_the_order_of_the_original_addition() {
        let owner = Owner::Country(Tag(1));
        let mut changes = Changes::default();
        changes.push(transition(owner, Kind::Added, Some(7)));
        changes.push(transition(owner, Kind::Refreshed, Some(11)));
        let mut events = Vec::new();
        changes.drain(&mut events);
        assert_eq!(events.iter().map(|e| e.action).collect::<Vec<_>>(), [CountryModifierAdded, CountryModifierRefreshed]);
    }

    #[test]
    fn province_replacement_can_preserve_the_expiry() {
        let country = Owner::Country(Tag(1));
        let province = Owner::Province(1);
        let mut events = Vec::new();
        let mut pending = Changes::default();
        for (owner, kind, end) in [
            (country, Kind::Removed, Some(10)),
            (province, Kind::Added, Some(20)),
            (country, Kind::Added, Some(20)),
            (province, Kind::Removed, Some(20)),
            (province, Kind::Added, Some(20)),
        ] {
            pending.push(transition(owner, kind, end));
        }
        pending.drain(&mut events);
        assert_eq!(
            events,
            [Event::province(ProvinceModifierAdded, 1), Event::country(CountryModifierRefreshed, Tag(1)), Event::province(ProvinceModifierRefreshed, 1)]
        );
    }

    #[test]
    fn a_short_lived_modifier_reports_both_changes_and_expiry_is_final() {
        let owner = Owner::Province(149);
        let mut events = Vec::new();
        let mut pending = Changes::default();
        for kind in [Kind::Added, Kind::Removed] {
            pending.push(transition(owner, kind, None));
        }
        pending.drain(&mut events);
        for kind in [Kind::Added, Kind::Expired, Kind::Added] {
            pending.push(transition(owner, kind, Some(20)));
        }
        pending.drain(&mut events);
        assert_eq!(
            events.iter().map(|e| e.action).collect::<Vec<_>>(),
            [ProvinceModifierAdded, ProvinceModifierRemoved, ProvinceModifierAdded, ProvinceModifierExpired, ProvinceModifierAdded]
        );
    }
}
