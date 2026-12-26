//! A split creates an empty unit before transferring regiments. Wait
//! for placement, when both the source and destination can be checked.
use super::*;
use eu4_harmony_core_native::memory::hooked_memory;
use std::cell::Cell;

fn army(m: &Memory, addr: usize) -> Option<Unit> {
    let u = Unit::from_addr(addr)?;
    (u.vtable(m).ok()? == m.at(classes::ARMY)).then_some(u)
}

fn child(call: &mut Call) {
    if !monitor::watches(Source::ArmyResults) {
        return;
    }
    let m = call.memory();
    let Some(source) = army(&m, call.arg(0)) else { return };
    let Some(dest) = call.result().and_then(|addr| army(&m, addr)) else { return };
    if let (Ok(from), Ok(to)) = (source.id(&m), dest.id(&m)) {
        if from != to {
            monitor::split_started(to, from);
        }
    }
}

fn populated(m: &Memory, u: Unit) -> bool {
    u.regiments().read(m, world::MAX_UNITS).is_ok_and(|v| !v.is_empty())
}

fn split_result(owner: Tag, source_populated: bool, destination_populated: bool) -> Option<Event> {
    (owner.normal() && source_populated && destination_populated).then(|| Event::country(ArmySplit, owner))
}

fn placed(addr: usize) -> Option<()> {
    if !monitor::watches(Source::ArmyResults) {
        return None;
    }
    let m = hooked_memory();
    let dest = army(&m, addr)?;
    let from = monitor::split_source(dest.id(&m).ok()?)?;
    let owner = dest.owner(&m).ok()?;
    let units = country(&m, owner)?.units().read(&m, world::MAX_UNITS).ok()?;
    let source = units.into_iter().find(|u| u.id(&m).ok() == Some(from))?;
    monitor::observe(split_result(owner, populated(&m, source), populated(&m, dest))?);
    Some(())
}

eu4_harmony_core_native::mid_hook! {
    PLACED(ctx) -> Done = 0x247c8e => {
        // SAFETY: replay the callee's save into its home space.
        unsafe { *(ctx.stack_addr(8) as *mut usize)=ctx.rbx; }
        placed(ctx.rdx);
        Exit::Done
    }
}

// The merge loop skips stale IDs, duplicate inputs and companies. A
// successful removal can precede any number of skipped entries. Keep
// only the first successful land result until this invocation returns.
// Restore the enclosing merge even on exception or reentrant execution.
thread_local! {
    static MERGE: Cell<u64> = const { Cell::new(0) };
}

fn begin_merge(call: &mut Call) {
    call.set_state(MERGE.replace(0) as usize);
}

fn finish_merge(call: &mut Call) {
    let owner = Tag(MERGE.replace(call.state() as u64));
    if call.result().is_some() && owner.normal() {
        monitor::observe(Event::country(ArmyMerged, owner));
    }
}

eu4_harmony_core_native::mid_hook! {
    MERGED(ctx) -> Done = 0xd608a2 => {
        ctx.r11 = 1;
        if monitor::watches(Source::ArmyResults) && MERGE.get() == 0 {
            let m = hooked_memory();
            if let Some(owner) = army(&m, ctx.r12).filter(|u| populated(&m, *u)).and_then(|u| u.owner(&m).ok()) {
                MERGE.set(owner.0);
            }
        }
        Exit::Done
    }
}

pub(in crate::changes) fn disband(call: &mut Call) {
    if !monitor::watches(Source::ArmyResults) {
        return;
    }
    let m = call.memory();
    // Disband Unit, disband_all_units and disband_all_regiments use
    // separate removal sites. A combat loss, kill_units or elimination
    // of the country can also remove a populated army.
    if ![0xd5f8dbusize, 0x64860d, 0x648f96].into_iter().any(|rva| call.caller() == m.at(rva)) {
        return;
    }
    let Some(u) = army(&m, call.arg(1)) else { return };
    let (Ok(owner), Ok(id)) = (u.owner(&m), u.id(&m)) else { return };
    // Only the ID survives deletion. Combat, transfers and empty units
    // left by a merge use the same world removal function.
    verify(call, move |m, _| {
        let units = country(m, owner)?.units().read(m, world::MAX_UNITS).ok()?;
        for unit in units {
            if unit.id(m).ok()? == id {
                return None;
            }
        }
        Some(Event::country(ArmyDisbanded, owner))
    });
}

fn regiment(call: &mut Call) {
    if !monitor::watches(Source::ArmyResults) {
        return;
    }
    let m = call.memory();
    if call.caller() != m.at(0xd5fc52usize) {
        return;
    }
    let Some(u) = Unit::from_addr(call.arg(0)) else { return };
    if u.vtable(&m).ok() != Some(m.at(classes::ARMY)) {
        return;
    }
    let target = call.arg(1);
    let Ok(owner) = u.owner(&m) else { return };
    let contains = move |m: &Memory| Some(u.regiments().read(m, world::MAX_UNITS).ok()?.iter().any(|r| r.addr() == target));
    if contains(&m) == Some(true) {
        verify(call, move |m, _| (!contains(m)?).then(|| Event::country(RegimentDisbanded, owner)));
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::observe(0xd5c920usize, "48 89 5c 24 10 55 56 57 41 56 41 57 48 83 ec 40", "create an offshoot of a unit", 3, None, Some(child)),
        Point::mid_hook(0x247c89usize, "48 89 5c 24 08", "check both forces after regiment transfers", &PLACED),
        Point::observe(
            0xd60020usize,
            "40 53 55 56 57 41 54 41 55 41 56 41 57 48 81 ec",
            "group removals during one merge",
            1,
            Some(begin_merge),
            Some(finish_merge),
        ),
        Point::keep(0xd60897usize, "e8 84 85 a0 ff", "remove a merged unit"),
        Point::mid_hook(0xd6089cusize, "41 bb 01 00 00 00", "merge removal completed", &MERGED),
        Point::keep(0xd5f8d6usize, "e8 45 95 a0 ff", "remove a disbanded unit"),
        Point::keep(0x648608usize, "e8 13 08 12 00", "disband all units by effect"),
        Point::keep(0x648f91usize, "e8 8a fe 11 00", "disband all land units by effect"),
        Point::keep(0xd5fc4dusize, "e8 5e fb fd ff", "disband an individual regiment"),
        Point::observe(0xd3f7b0usize, "48 89 5c 24 20 48 89 54 24 10 55 56 57 41 56 41", "detach a regiment from a unit", 2, Some(regiment), Some(finish)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transferring_every_regiment_does_not_split_the_army() {
        let owner = Tag((1 << 32) | (1 << 56));
        assert!(split_result(owner, true, true).is_some());
        assert!(split_result(owner, false, true).is_none());
        assert!(split_result(owner, true, false).is_none());
        assert!(split_result(Tag(0), true, true).is_none());
    }
}
