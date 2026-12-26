//! Distinguish the native truce deadline from paths that invalidate a
//! relation. The discovery bitset has separate save deserialization.
use super::*;
use eu4_harmony_core_native::{memory::hooked_memory, objects::CountryRelation};
pub(super) const OWNER: usize = 8;
const FLAGS: usize = 0x45;

// Both the computed expiry and the maximum age shortcut converge
// here. Entering a war clears the flag at a different store.
fn truce_change(old: u8, new: u8) -> Option<crate::catalogue::Action> {
    match (old & 1, new & 1) {
        (0, 1) => Some(TruceStarted),
        (1, 0) => Some(TruceExpired),
        _ => None,
    }
}

fn pair(address: usize, action: crate::catalogue::Action) {
    let m = hooked_memory();
    let Some(record) = CountryRelation::from_addr(address) else { return };
    let Ok(owner) = m.u64(address + OWNER).map(Tag) else { return };
    let Ok(other) = record.other(&m) else { return };
    if owner.normal() && other.normal() && owner != other {
        monitor::observe(Event::country(action, owner).from(other));
    }
}

fn discover(address: usize, saved: usize, bits: usize, index: usize, mask: u32) {
    if !monitor::watches(Source::Discovery) {
        return;
    }
    let m = hooked_memory();
    let Some(p) = Province::from_addr(address) else { return };
    let Ok(tag) = m.u64(saved).map(Tag) else { return };
    let Ok(id) = p.id(&m) else { return };
    if id > 0 && tag.normal() && m.u32(bits + 4 * index).is_ok_and(|v| v & mask == 0) {
        monitor::observe(Event::province(ProvinceDiscovered, id as u32).from(tag));
    }
}

eu4_harmony_core_native::mid_hook! {
    TRUCE(ctx) -> Done = 0xa67689 => {
        // SAFETY: replay the store on the live directed relation.
        let old = unsafe { ((ctx.rsi + FLAGS) as *mut u8).replace(ctx.r8 as u8) };
        if monitor::watches(Source::Truces) {
            if let Some(action) = truce_change(old,ctx.r8 as u8) {
                pair(ctx.rsi,action);
            }
        }
        ctx.r8 &= !0xfe; // The following cmp sets flags before the branch.
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    DISCOVER(ctx) -> Done = 0xa0a284 => {
        // SAFETY: replay the load from the live province.
        ctx.rax = unsafe { *((ctx.r14 + Province::DISCOVERED_BY) as *const usize) };
        discover(ctx.r14, ctx.frame_addr(0x3b8), ctx.rax, ctx.rdx, ctx.r8 as u32);
        Exit::Done
    }
}

const SPY_DATE: usize = 0x40;
const DISCOVERED: usize = 0x29;

eu4_harmony_core_native::mid_hook! {
    SPY(ctx) -> Done = 0xaef343 => {
        // SAFETY: commit the date on the directed relation and mark the
        // diplomat's mission discovered. Failed checks branch past both.
        let date = ctx.rdx as i32;
        let old = unsafe {
            let before = ((ctx.rbp + SPY_DATE) as *mut i32).replace(date);
            *((ctx.rsi + DISCOVERED) as *mut u8) = 1;
            before
        };
        if old != date && monitor::watches(Source::Spies) {
            pair(ctx.rbp, SpyDiscovered);
        }
        Exit::Done
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(0xaef336usize, "8b 91 d0 1d 00 00", "read today's date for spy discovery"),
        Point::mid_hook(0xaef33cusize, "89 55 40 c6 46 29 01", "record discovery on a spy mission", &SPY).uses(&[SPY_DATE, DISCOVERED]),
        Point::keep(0xa67695usize, "48 8b 46 08 48 c1 e8 20", "truce owner tag").uses(&[OWNER]),
        Point::keep(0xa0a284usize, "44 09 04 90 4c 8b 2d e9 5b 93 01 48 8b 95 b8 03 00 00", "mark discovery and restore the country tag"),
        Point::mid_hook(0xa67681usize, "44 88 46 45 41 80 e0 01", "refresh the truce flag", &TRUCE).uses(&[FLAGS]),
        Point::keep(0xa67689usize, "48 8b 15 40 62 8d 01 45 3a f0", "load the world and compare truce flags before branching"),
        Point::keep(0xa67600usize, "39 01 0f 84 4c 0f 00 00", "war entry bypasses truce expiry"),
        Point::keep(0xa67635usize, "3b 83 d4 1d 00 00 7e 40", "skip expiry calculation beyond maximum truce age"),
        Point::keep(0xa6766cusize, "c6 46 44 02 41 80 e0 fe", "truce end date reached"),
        Point::keep(0xa6767dusize, "41 80 e0 fe", "clear a truce past maximum age"),
        Point::mid_hook(0xa0a27dusize, "49 8b 86 e0 05 00 00", "load the discovery bitset before setting the bit", &DISCOVER).uses(&[Province::DISCOVERED_BY]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truce_updates_ignore_changes_to_unrelated_flags() {
        assert_eq!(truce_change(2, 3), Some(TruceStarted));
        assert_eq!(truce_change(3, 0), Some(TruceExpired));
        assert_eq!(truce_change(3, 1), None);
        assert_eq!(truce_change(0, 2), None);
    }
}
