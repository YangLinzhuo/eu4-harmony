//! Trade node assignments, completed military construction and the
//! different ways an institution can reach full progress.
use super::*;
use eu4_harmony_core_native::{
    memory::hooked_memory,
    objects::{Institution, TradeNodeEntry},
};
use eu4_harmony_core_world::{self as world, envoys::HAS_MERCHANT};

struct Merchant {
    owner: Tag,
    active: bool,
}

impl Watch for Merchant {
    const SOURCE: Source = Source::Trade;
    fn read(m: &Memory, address: usize) -> Option<Self> {
        Some(Self { owner: TradeNodeEntry::from_addr(address)?.country(m).ok()?, active: m.u8(address + HAS_MERCHANT).ok()? != 0 })
    }
    fn report(self, now: Self, mut emit: impl FnMut(Event)) {
        if !self.active && now.active && now.owner.normal() {
            emit(Event::country(MerchantArrived, now.owner));
        }
    }
}

fn completed(address: usize) -> Option<()> {
    if !monitor::watches(Source::Ships) {
        return None;
    }
    let m = hooked_memory();
    let unit = Unit::from_addr(address)?;
    if unit.vtable(&m).ok()? == m.at(classes::FLEET) {
        monitor::observe(Event::country(ShipCompleted, unit.owner(&m).ok()?));
    }
    Some(())
}

const FULL: i32 = 100_000;
fn present(address: usize) {
    let Some(p) = Province::from_addr(address) else { return };
    if let Ok(id) = p.id(&hooked_memory()) {
        if id > 0 {
            monitor::observe(Event::province(InstitutionPresent, id as u32));
        }
    }
}

fn appeared(base: usize, index: usize) -> Option<()> {
    // SAFETY: the native code has selected a valid institution in the
    // world's array. Both paths store the same appeared flag.
    let old = unsafe { ((base + 4 * index) as *mut i32).replace(1) };
    if !monitor::watches(Source::Institutions) {
        return None;
    }
    let m = hooked_memory();
    if old == 0 {
        let w = world::world_context_any(&m).ok()?;
        let special = world::special_countries(&m).ok()?;
        for t in world::country_tags(&m, &w).ok()? {
            let t = t.ok()?;
            if monitor::ordinary(t, &special) && world::country(&m, &w, t).ok()?.owned_count(&m).ok()? > 0 {
                monitor::observe(Event::country(InstitutionSpawned, t));
                break;
            }
        }
    }
    Some(())
}

fn origin(base: usize, index: usize, address: usize) {
    appeared(base, index);
    if !monitor::watches(Source::Institutions) {
        return;
    }
    let Some(p) = Province::from_addr(address) else { return };
    if p.institutions().read(&hooked_memory(), 1024).is_ok_and(|v| v.get(index).is_some_and(|&value| value < FULL)) {
        present(address);
    }
}

fn progress(base: usize, index: usize, address: usize, amount: i32) {
    if !monitor::watches(Source::Institutions) {
        return;
    }
    if let Ok(old) = hooked_memory().i32(base + 4 * index) {
        if old < FULL && old.wrapping_add(amount) >= FULL {
            present(address);
        }
    }
}

// Monthly spread and the institution command both tail-call the first-
// province helper. Only a transition across full progress counts.
fn spread(call: &mut Call) {
    if !monitor::watches(Source::Institutions) {
        return;
    }
    let m = call.memory();
    let Some(p) = Province::from_addr(call.arg(0)) else { return };
    let Some(i) = Institution::from_addr(call.arg(1)) else { return };
    let Ok(index) = i.index(&m) else { return };
    if let Ok(Some(old)) = p.institutions().get(&m, index as usize, 1024) {
        if old < FULL {
            call.set_state(index as usize + 1);
        }
    }
}

fn spread_done(call: &mut Call) {
    if call.state() == 0 || call.faulted() {
        return;
    }
    let Some(p) = Province::from_addr(call.arg(0)) else { return };
    if let Ok(Some(FULL)) = p.institutions().get(&call.memory(), call.state() - 1, 1024) {
        present(p.addr());
    }
}

fn script(call: &mut Call) {
    if !monitor::watches(Source::Institutions) {
        return;
    }
    let m = call.memory();
    // These two scripted additions both skip provinces already at 100%.
    // Ownership changes call the same helper for already complete entries.
    if ![0x6a2a0dusize, 0x6a3109].into_iter().any(|rva| call.caller() == m.at(rva)) {
        return;
    }
    let Some(p) = Province::from_addr(call.arg(0)) else { return };
    let Some(i) = Institution::from_addr(call.arg(1)) else { return };
    let Ok(index) = i.index(&m) else { return };
    if p.institutions().read(&m, 1024).is_ok_and(|v| v.get(index as usize) == Some(&FULL)) {
        present(p.addr());
    }
}

eu4_harmony_core_native::mid_hook! {
    SHIP(ctx) -> Done = 0x2522fe => {
        ctx.r11 = ctx.r15 as u32 as usize;
        ctx.r15 = ctx.rdi + 0x90;
        completed(ctx.r14);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    WORLD(ctx) -> Done = 0x75ecf9 => {
        origin(ctx.rax, ctx.rcx, ctx.rdi);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    OTHER(ctx) -> Done = 0x77473a => {
        origin(ctx.rax, ctx.rcx, ctx.r13);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    SPREAD(ctx) -> Done = 0x3e8e2a => {
        // SAFETY: replay the province vector load.
        ctx.rdx = unsafe { *((ctx.r15 + Province::INSTITUTIONS) as *const usize) };
        progress(ctx.rdx, ctx.rcx, ctx.r15, ctx.rdi as i32);
        Exit::Done
    }
}

// The console can mark an institution directly, bypassing the normal
// origin paths. The province is resolved only after the world flag store.
eu4_harmony_core_native::mid_hook! {
    MARK(ctx) -> Done = 0x75e1cd => {
        appeared(ctx.rax, ctx.rcx);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    LOCAL(ctx) -> Done = 0x75e1e5 => {
        // SAFETY: replay the live province's vector load.
        ctx.rax = unsafe { *((ctx.r8 + Province::INSTITUTIONS) as *const usize) };
        progress(ctx.rax, ctx.rcx, ctx.r8, FULL);
        Exit::Done
    }
}

const SHIP_OWNER: usize = 0x50;
fn casualties(call: &mut Call) {
    if !monitor::watches(Source::Ships) {
        return;
    }
    // The game already removed prizes from this side's casualty vector.
    let m = call.memory();
    let Ok(ships) = containers::pointers(&m, call.arg(1), containers::MOST) else { return };
    for ship in ships {
        if let Ok(owner) = m.u64(ship + SHIP_OWNER).map(Tag) {
            if owner.normal() {
                monitor::observe(Event::country(ShipSunk, owner));
            }
        }
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::mid_hook(0x75e1c6usize, "c7 04 88 01 00 00 00", "mark institution appearance by console", &MARK),
        Point::mid_hook(0x75e1deusize, "49 8b 80 d0 00 00 00", "complete province progress by console", &LOCAL).uses(&[Province::INSTITUTIONS]),
        Point::keep(0x222e92usize, "49 8b 5e 50", "owner of a ship in combat").uses(&[SHIP_OWNER]),
        Point::observe(0x222fc0usize, "48 89 5c 24 08 44 88 44 24 18 55 56 57 41 54 41", "record naval casualties", 3, Some(casualties), None),
        Point::keep(0xb5e2c3usize, "48 8b 47 10", "merchant country tag").uses(&[TradeNodeEntry::COUNTRY]),
        Point::keep(0xb5e2ffusize, "40 88 af ae 00 00 00", "trade node merchant flag").uses(&[HAS_MERCHANT]),
        setter::<Merchant>(0xb5e290, "48 89 5c 24 18 55 56 57 48 83 ec 30 41 0f b6 f0", "assign or remove a merchant", 3),
        Point::keep(0x2522efusize, "e8 7c d2 ae 00", "add a newly constructed regiment or ship"),
        Point::keep(0x75ecebusize, "49 8b 85 a0 22 00 00", "world institution flags").uses(&[World::INSTITUTIONS]),
        Point::keep(0x77472cusize, "48 8b 80 a0 22 00 00", "alternate world institution flags").uses(&[World::INSTITUTIONS]),
        Point::keep(0x3e8e2ausize, "01 3c 8a", "add progress by institution index"),
        Point::observe(
            0xa28670usize,
            "48 8b 81 d0 00 00 00 44 8b 52 10 4e 8d 1c 90",
            "add monthly or console institution progress",
            4,
            Some(spread),
            Some(spread_done),
        )
        .uses(&[Province::INSTITUTIONS, Institution::INDEX]),
        Point::keep(0x6a2a08usize, "e8 b3 5c 38 00", "script adds institution progress"),
        Point::keep(0x6a3104usize, "e8 b7 55 38 00", "script adds calculated institution progress"),
        Point::observe(
            0xa286c0usize,
            "48 89 5c 24 10 48 89 74 24 18 48 89 7c 24 20 55",
            "update the country's first full institution province",
            3,
            Some(script),
            None,
        ),
        Point::mid_hook(0x2522f4usize, "45 8b df 4c 8d bf 90 00 00 00", "military construction added its regiment or ship", &SHIP),
        Point::mid_hook(0x75ecf2usize, "c7 04 88 01 00 00 00", "mark a newly spawned institution", &WORLD),
        Point::mid_hook(0x774733usize, "c7 04 88 01 00 00 00", "mark the alternate institution origin", &OTHER),
        Point::mid_hook(0x3e8e23usize, "49 8b 97 d0 00 00 00", "load the progress array before adding spread", &SPREAD).uses(&[Province::INSTITUTIONS]),
    ]
}
