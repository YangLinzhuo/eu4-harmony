//! Observe changes on the objects touched by one game operation.
use super::*;
use eu4_harmony_core_native::memory::hooked_memory;
use eu4_harmony_core_world::province_array;

struct Cores {
    id: u32,
    tags: Vec<Tag>,
}

impl Watch for Cores {
    const SOURCE: Source = Source::Cores;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let p = Province::from_addr(address)?;
        Some(Self { id: province_id(p.id(m).ok()?)?, tags: p.cores().read(m, containers::MOST).ok()? })
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        for tag in self.tags {
            if tag.normal() && !now.tags.contains(&tag) {
                emit(Event::province(CoreLost, self.id).from(tag));
            }
        }
    }
}

const BLOCKADE_SHIFT: usize = 6;
struct Ports(BTreeMap<u32, bool>);
impl Watch for Ports {
    const SOURCE: Source = Source::Blockade;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        let p = Province::from_addr(address)?;
        let id = p.id(m).ok()?;
        let map = province_array(m, World::current(m).ok()??).ok()?;
        let mut ports = BTreeMap::new();
        for edge in p.geometry(m).ok()??.adjacent().read(m, containers::MOST).ok()? {
            let to = edge.to(m).ok()?;
            let other = if to == id { edge.from(m).ok()? } else { to };
            if other <= 0 {
                continue;
            }
            if let Some(port) = map.get(other as usize) {
                ports.insert(other as u32, port.hidden(m).ok()? & (1 << BLOCKADE_SHIFT) != 0);
            }
        }
        Some(Self(ports))
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        // A refresh clears and reapplies each flag. Only net changes count.
        for (id, old) in self.0 {
            if let Some(&new) = now.0.get(&id).filter(|&&v| old != v) {
                emit(Event::province(if new { BlockadeStarted } else { BlockadeEnded }, id));
            }
        }
    }
}

fn loan(address: usize, a: crate::catalogue::Action) {
    if !monitor::watches(Source::Loans) {
        return;
    }
    if let Some(tag) = Country::from_addr(address).and_then(|c| c.tag(&hooked_memory()).ok()) {
        monitor::observe(Event::country(a, tag));
    }
}

fn constructed(call: &mut Call) {
    if monitor::watches(Source::Registration) && call.result().is_some() {
        monitor::constructed(call.arg(0));
    }
}

fn registered(call: &mut Call) {
    if call.result().is_none() || !monitor::watches(Source::Registration) {
        return;
    }
    let m = call.memory();
    let Some(u) = Unit::from_addr(call.arg(1)) else { return };
    if u.vtable(&m).ok() != Some(m.at(classes::ARMY)) {
        return;
    }
    let Ok(tag) = u.owner(&m) else { return };
    monitor::registered(u.addr(), (tag.normal() && !is_rebel(tag)).then_some(tag));
}

eu4_harmony_core_native::mid_hook! {
    BORROW(ctx) -> Done = 0x5d58c5 => {
        ctx.rcx = ctx.r14 + Country::LOANS;
        loan(ctx.r14, LoanTaken);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    EXTEND(ctx) -> Done = 0x33d829 => {
        ctx.rax = (ctx.rcx as u32).wrapping_add(0xab18) as usize;
        loan(ctx.r14, LoanExtended);
        Exit::Done
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(0x33d829usize, "89 47 30", "store the extended maturity date"),
        Point::keep(0x5d58c5usize, "48 8d 95 e0 01 00 00 e8 4f 98 b0 ff", "insert a loan"),
        Point::keep(0xc42012usize, "0f b6 84 0a 58 09 00 00 c0 e8 06 24 01", "blockaded port flag").uses(&[Province::HIDDEN, BLOCKADE_SHIFT]),
        setter::<Cores>(0xa062d0, "48 89 5c 24 18 48 89 74 24 20 48 89 54 24 10 55", "remove a core", 3),
        setter::<Ports>(0xa1c550, "48 89 4c 24 08 55 53 56 57 41 54 41 55 41 56 41", "refresh blockades from a sea zone", 1),
        Point::observe(0x1a20a0usize, "40 53 48 83 ec 20 48 8b d9 e8 22 8c b9 00 48 8d", "construct army before ID assignment", 1, None, Some(constructed)),
        Point::observe(0x1a21a0usize, "48 89 5c 24 10 48 89 4c 24 08 57 48 83 ec 20 49", "construct army with an assigned ID", 4, None, Some(constructed)),
        Point::observe(0x33f250usize, "48 89 54 24 10 53 56 57 48 83 ec 30 48 8b fa 48", "register a country's unit", 2, None, Some(registered)),
        Point::mid_hook(0x5d58beusize, "49 8d 8e e8 0d 00 00", "append a new loan", &BORROW).uses(&[Country::LOANS]),
        Point::mid_hook(0x33d823usize, "8d 81 18 ab 00 00", "calculate the new maturity date", &EXTEND),
    ]
}
