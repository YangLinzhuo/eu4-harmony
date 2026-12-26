//! The source province is in RAX on both creation paths and on detach.
//! Restoring references from a save is a separate operation.
use crate::{
    catalogue::Action::*,
    monitor::{self, Event},
};
use eu4_harmony_core_native::{memory::hooked_memory, points::Point};
use eu4_harmony_core_world::Province;

const CENTER: usize = 0x840;

fn set_center(address: usize, value: usize) {
    // SAFETY: replay the original aligned pointer store on the live province.
    let slot = (address + CENTER) as *mut usize;
    if !monitor::watches(CenterOfReformationCreated.source()) {
        // SAFETY: only the original pointer write is needed without subscribers.
        unsafe { slot.write(value) };
        return;
    }
    // SAFETY: read the old value from the same live slot before replacing it.
    let old = unsafe { slot.replace(value) };
    if old == value {
        return;
    }
    let Some(p) = Province::from_addr(address) else { return };
    let Ok(id) = p.id(&hooked_memory()) else { return };
    if id <= 0 {
        return;
    }
    if old != 0 {
        monitor::observe(Event::province(CenterOfReformationRemoved, id as u32));
    }
    if value != 0 {
        monitor::observe(Event::province(CenterOfReformationCreated, id as u32));
    }
}

eu4_harmony_core_native::mid_hook! {
    CREATE(ctx) -> Done = 0xdae3db => {
        set_center(ctx.rax,ctx.rdi);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    PROPAGATE(ctx) -> Done = 0xd37b63 => {
        set_center(ctx.rax,ctx.rsi);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    DETACH(ctx) -> Done = 0x449f3f => {
        set_center(ctx.rax,ctx.r12);
        Exit::Done
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::mid_hook(0xdae3d4usize, "48 89 b8 40 08 00 00", "set the local reformation center", &CREATE).uses(&[CENTER]),
        Point::mid_hook(0xd37b5cusize, "48 89 b0 40 08 00 00", "set the local center from religious propagation", &PROPAGATE).uses(&[CENTER]),
        Point::mid_hook(0x449f38usize, "4c 89 a0 40 08 00 00", "clear the local reformation center", &DETACH).uses(&[CENTER]),
    ]
}
