//! One diplomatic opinion bucket per affected pair. The monthly expiry
//! loop tail-calls the same unlink function as explicit removals.
use super::*;
use eu4_harmony_core_native::{
    layout::PtrCArray,
    objects::{CountryDiplomacy, OpinionModifier},
};
const HOLDER: usize = 0x10;

struct Bucket {
    owner: Tag,
    other: Tag,
    keys: Vec<usize>,
}

impl Bucket {
    fn read(call: &Call) -> Option<Self> {
        let m = call.memory();
        let address = call.arg(0);
        let diplomacy = CountryDiplomacy::from_addr(address)?;
        let owner = Country::from_addr(m.ptr(address + HOLDER).ok()?)?.tag(&m).ok()?;
        let other = Tag(call.arg(1) as u64);
        if !owner.normal() || !other.normal() || owner == other || other.index() < 0 {
            return None;
        }
        let mut keys = Vec::new();
        let base = diplomacy.opinions(&m).ok()?;
        if base != 0 && i32::from(other.index()) < diplomacy.opinions_items(&m).ok()? {
            let items = PtrCArray::<OpinionModifier>::from_addr(base + other.index() as usize * CountryDiplomacy::OPINIONS_SIZE)?;
            if items.count(&m).ok()? > 0 {
                for item in items.slots(&m, 4096).ok()?.into_iter().flatten() {
                    if let Some(kind) = item.r#type(&m).ok()? {
                        keys.push(kind.addr());
                    }
                }
            }
        }
        Some(Self { owner, other, keys })
    }
    fn changes(&self, now: &Self, mut emit: impl FnMut(Event)) {
        for (old, new, a) in [(&self.keys, &now.keys, OpinionModifierAdded), (&now.keys, &self.keys, OpinionModifierRemoved)] {
            let mut before = old.clone();
            for key in new {
                if let Some(i) = before.iter().position(|k| k == key) {
                    before.swap_remove(i);
                } else {
                    emit(Event::country(a, self.owner).from(self.other));
                }
            }
        }
    }
}

fn capture(call: &mut Call) {
    if !monitor::watches(Source::Opinions) {
        return;
    }
    if let Some(old) = Bucket::read(call) {
        call.set_state(Box::into_raw(Box::new(old)) as usize);
    }
}

fn report(call: &mut Call) {
    let ptr = call.state() as *mut Bucket;
    if ptr.is_null() {
        return;
    }
    call.set_state(0);
    // SAFETY: capture owns a single bucket until this return or unwind.
    let old = unsafe { *Box::from_raw(ptr) };
    if call.result().is_some() {
        if let Some(new) = Bucket::read(call) {
            old.changes(&new, monitor::observe);
        }
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(0x28c457usize, "49 8b 47 10 48 8b 88 10 15 00 00", "opinion holder and its relation array").uses(&[HOLDER, Country::RELATIONS]),
        Point::observe(0x28c2c0usize, "48 89 5c 24 10 48 89 6c 24 18 56 41 56 41 57 48", "append opinion modifier", 4, Some(capture), Some(report)),
        Point::observe(0x28c4f0usize, "48 89 5c 24 10 48 89 6c 24 18 57 41 56 41 57 48", "apply opinion modifier", 5, Some(capture), Some(report)),
        Point::observe(0x28c7a0usize, "48 89 5c 24 10 48 89 6c 24 18 48 89 74 24 20 57", "unlink opinion modifier", 4, Some(capture), Some(report)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refresh_is_silent_and_stacks_count_individually() {
        let bucket = |keys| Bucket { owner: Tag(1 << 56), other: Tag(2 << 56), keys };
        let mut actions = Vec::new();
        bucket(vec![1, 2, 2]).changes(&bucket(vec![2, 1, 3]), |e| actions.push(e.action));
        assert_eq!(actions, [OpinionModifierAdded, OpinionModifierRemoved]);
    }
}
