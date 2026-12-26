//! Native country mutations. Record only the affected tag, without running
//! script on the caller's stack or retaining pointers to faction objects.
use crate::{
    catalogue::Action::{self, DisasterProgressStarted, RebelFactionCreated, RebelFactionRemoved},
    monitor::{self, Event},
};
use eu4_harmony_core_native::{memory::hooked_memory, points::Point};
use eu4_harmony_core_world::Country;

fn record(action: Action, address: usize) {
    if !monitor::watches(action.source()) {
        return;
    }
    let Some(country) = Country::from_addr(address) else { return };
    if let Ok(tag) = country.tag(&hooked_memory()) {
        if tag.normal() {
            monitor::observe(Event::country(action, tag));
        }
    }
}

// On the monthly paths a positive delta from zero starts progress. The
// script path supplies the sum instead. At zero these tests are identical.
fn progress(country: usize, slot: usize, amount: i32) {
    if amount > 0 && monitor::watches(DisasterProgressStarted.source()) && matches!(hooked_memory().i32(slot), Ok(0)) {
        record(DisasterProgressStarted, country);
    }
}

eu4_harmony_core_native::mid_hook! {
    MONTHLY_PROGRESS(ctx) -> Done = 0x3e10da => {
        // SAFETY: replay the checked load from the monthly update's frame.
        ctx.rax = unsafe { *(ctx.frame_addr(0x160) as *const u32) } as usize;
        progress(ctx.r13, ctx.rcx, ctx.rax as i32);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    RECOVERY_PROGRESS(ctx) -> Done = 0x3e1284 => {
        // SAFETY: replay the original disaster index load. This branch
        // normally subtracts progress, but modifiers can change the sign.
        ctx.rcx = unsafe { *(ctx.frame_addr(0x158) as *const u32) } as usize;
        progress(ctx.r13, ctx.rax + ctx.rcx * 4, ctx.rbx as i32);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    SCRIPT_PROGRESS(ctx) -> Done = 0x6a219b => {
        // The active-disaster and eligibility guards have passed. EAX is the
        // nonnegative sum and the destination still holds the old value.
        ctx.rcx = 100_000;
        progress(ctx.r9, ctx.rdx, ctx.rax as i32);
        Exit::Done
    }
}

// Both vector mutations re-evaluate the same cached flag on success.
// The duplicate and missing-pointer branches jump past these loads.
eu4_harmony_core_native::mid_hook! {
    FACTION_INSERTED(ctx) -> Done = 0x3dd1b9 => {
        // SAFETY: replay the checked pointer load on the live country.
        ctx.rdx = unsafe { *((ctx.rbx + Country::MODIFIERS) as *const usize) };
        record(RebelFactionCreated, ctx.rbx);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    FACTION_ERASED(ctx) -> Done = 0x3dd229 => {
        // SAFETY: same checked load as on insertion.
        ctx.rdx = unsafe { *((ctx.rbx + Country::MODIFIERS) as *const usize) };
        record(RebelFactionRemoved, ctx.rbx);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    FACTION_CLEANUP(ctx) -> Done = 0x2f0957 => {
        // The daily loop erases the current index directly. Destruction
        // afterwards cannot erase that pointer a second time.
        ctx.rcx = ctx.r14 + Country::REBEL_FACTIONS;
        record(RebelFactionRemoved, ctx.r14);
        Exit::Done
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(0x3e10c9usize, "49 8b 85 b0 0c 00 00 4a 8d 0c b8", "monthly disaster progress slot"),
        Point::mid_hook(0x3e10d4usize, "8b 85 60 01 00 00", "monthly disaster delta", &MONTHLY_PROGRESS),
        Point::keep(0x3e10dausize, "01 01 49 8b 8d b0 0c 00 00", "apply monthly progress"),
        Point::keep(0x3e1277usize, "49 8b 85 b0 0c 00 00", "disaster recovery array"),
        Point::mid_hook(0x3e127eusize, "8b 8d 58 01 00 00", "disaster recovery index", &RECOVERY_PROGRESS),
        Point::keep(0x3e1284usize, "01 1c 88", "apply disaster recovery"),
        Point::keep(0x6a217eusize, "49 8b 81 b0 0c 00 00 48 8d 14 88 41 8b 42 40 03 02 79 05 33 c0 89 02 c3", "scripted disaster progress sum"),
        Point::mid_hook(0x6a2196usize, "b9 a0 86 01 00", "scripted disaster progress before clamping", &SCRIPT_PROGRESS),
        Point::keep(0x6a219busize, "3b c1 0f 4f c1 89 02 c3", "commit disaster progress"),
        Point::keep(
            0x3dd198usize,
            "48 3b 51 10 74 0a 4c 89 02 48 83 41 08 08 eb 0a 4c 8d 44 24 38 e8 6e f0 ce ff",
            "append rebel faction with or without reallocation",
        ),
        Point::mid_hook(0x3dd1b2usize, "48 8b 93 c0 28 00 00", "rebel faction inserted", &FACTION_INSERTED).uses(&[Country::MODIFIERS]),
        Point::keep(0x3dd212usize, "48 81 c1 68 0e 00 00 e8 72 ce dc ff 84 c0 74 43", "erase a matching faction").uses(&[Country::REBEL_FACTIONS]),
        Point::mid_hook(0x3dd222usize, "48 8b 93 c0 28 00 00", "rebel faction erased", &FACTION_ERASED).uses(&[Country::MODIFIERS]),
        Point::mid_hook(0x2f0950usize, "49 8d 8e 68 0e 00 00", "daily rebel faction cleanup", &FACTION_CLEANUP).uses(&[Country::REBEL_FACTIONS]),
        Point::keep(0x2f0957usize, "e8 a4 64 12 00", "erase a faction by index"),
    ]
}
