//! Record changes on their native paths. Script runs only after the game
//! returns to a playable frame, with no list node or siege pointer retained.
use crate::{
    catalogue::Action::{self, ClaimGained, ClaimLost, SiegePhase},
    monitor::{self, Event},
};
use eu4_harmony_core_native::{
    memory::{hooked_memory, Memory},
    objects::{list, Battle},
    points::Point,
};
use eu4_harmony_core_world::{GResult, Province, Tag};

fn province_event(m: &Memory, action: Action, p: Province, from: Tag) -> GResult<()> {
    let id = p.id(m)?;
    if id > 0 && from.valid() {
        monitor::observe(Event::province(action, id as u32).from(from));
    }
    Ok(())
}

fn claim(m: &Memory, action: Action, province: usize, value: usize) -> GResult<()> {
    if !monitor::watches(action.source()) || value == 0 || (action == ClaimLost && m.u8(value + list::REMOVED)? != 0) {
        return Ok(());
    }
    let Some(province) = Province::from_addr(province) else { return Ok(()) };
    let tag = Tag(m.u64(value)?);
    if tag.normal() {
        province_event(m, action, province, tag)?;
    }
    Ok(())
}

// Only new claims take this unconditional append. An upgrade to permanent
// can also return success, but skips the append.
eu4_harmony_core_native::mid_hook! {
    CLAIM_GAINED(ctx) -> Done = 0xa06dad => {
        ctx.rcx = ctx.r14 + Province::CLAIMS;
        if let Err(e) = claim(&hooked_memory(), ClaimGained, ctx.r14, ctx.rdx) {
            eu4_harmony_core_base::log!("on_claim_gained failed: {}", e.message);
        }
        Exit::Done
    }
}

// The tag is the first field of the matched node. The unlink can free
// that node immediately, or mark it for removal during iteration.
eu4_harmony_core_native::mid_hook! {
    CLAIM_LOST(ctx) -> Done = 0xa071dd => {
        ctx.rcx = ctx.rsi + Province::CLAIMS;
        if let Err(e) = claim(&hooked_memory(), ClaimLost, ctx.rsi, ctx.rdx) {
            eu4_harmony_core_base::log!("on_claim_lost failed: {}", e.message);
        }
        Exit::Done
    }
}

fn siege_roll(m: &Memory, siege: usize) -> GResult<()> {
    if !monitor::watches(SiegePhase.source()) {
        return Ok(());
    }
    // Use the first attacking country, as the barrage check does. A roll
    // belongs to the siege, independent of how many armies participate.
    let Some(siege) = Battle::from_addr(siege) else { return Ok(()) };
    let Some(side) = siege.sides().get(m, 0)? else { return Ok(()) };
    let Some(leader) = side.countries().get(m, 0, 4096)? else { return Ok(()) };
    let Some(province) = siege.province(m)? else { return Ok(()) };
    province_event(m, SiegePhase, province, leader.tag(m)?)
}

// Observe the daily caller only. Combat cleanup also calls the resolver.
// The surrender branch still has the attacking side here.
eu4_harmony_core_native::mid_hook! {
    SIEGE_ROLL(ctx) -> Done = 0x23e5a6 => {
        // SAFETY: replay the checked load from the live caller's stack,
        // followed by zero-extension of its low byte. Neither changes flags.
        ctx.rsi = unsafe { *(ctx.stack_addr(0x74) as *const u8) } as usize;
        if let Err(e) = siege_roll(&hooked_memory(), ctx.r13) {
            eu4_harmony_core_base::log!("on_siege_phase failed: {}", e.message);
        }
        Exit::Done
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(0xa06d9ausize, "48 85 db 75 7f 48 8d 95 b8 01 00 00", "skip the claim append for existing claims"),
        Point::mid_hook(0xa06da6usize, "49 8d 8e c0 04 00 00", "new province claim", &CLAIM_GAINED).uses(&[Province::CLAIMS]),
        Point::keep(0xa06dadusize, "e8 6e 83 6d ff", "append a claimant"),
        Point::mid_hook(0xa071d6usize, "48 8d 8e c0 04 00 00", "matched province claim", &CLAIM_LOST).uses(&[Province::CLAIMS]),
        Point::keep(0xa071ddusize, "e8 be 7f 6d ff", "unlink a claimant"),
        Point::keep(0xdf1b7usize, "80 79 14 00 74 0c c6 42 18 01 b0 01", "defer removal during iteration").uses(&[list::REMOVED]),
        Point::keep(0x23ce94usize, "4d 8b 4d 30", "daily siege province").uses(&[Battle::PROVINCE]),
        Point::keep(0x23e58eusize, "45 89 65 38 41 0f b6 d7 49 8b cd e8 42 17 00 00", "reset siege days and resolve the scheduled roll"),
        Point::mid_hook(0x23e59eusize, "8b 74 24 74 40 0f b6 f6", "scheduled siege roll resolved", &SIEGE_ROLL),
    ]
}
