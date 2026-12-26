//! The game uses the same finishing routine for real construction and
//! add_building. Only a committed slot write establishes either result.
use super::*;
use eu4_harmony_core_native::{
    memory::hooked_memory,
    objects::{
        campaign::functions::{FINISH_BUILDING, FINISH_BUILDING_BYTES},
        Building, Construction,
    },
};
use std::cell::Cell;

#[derive(Clone, Copy)]
struct Installation {
    building: usize,
    province: usize,
    construction: bool,
    replaced: bool,
}

thread_local! {
    static INSTALLING: Cell<Option<Installation>> = const { Cell::new(None) };
}

fn watching() -> bool {
    monitor::watches(Source::Building) || monitor::watches(Source::Addition)
}

fn begin(call: &mut Call) {
    if let Some(parent) = INSTALLING.take() {
        call.set_state(Box::into_raw(Box::new(parent)) as usize);
    }
    if !watching() {
        return;
    }
    let m = call.memory();
    let Some(c) = Construction::from_addr(call.arg(0)) else { return };
    let (Ok(building), Ok(Some(province))) = (c.makes(&m), c.province(&m)) else { return };
    let current = Installation { building, province: province.addr(), construction: call.caller() != m.at(0x622852usize), replaced: false };
    INSTALLING.set(Some(current));
}

fn end(call: &mut Call) {
    let parent = call.state() as *mut Installation;
    // SAFETY: only a nested finish saves its parent, once per invocation.
    // The paired observer restores it even on exception.
    INSTALLING.set((!parent.is_null()).then(|| unsafe { *Box::from_raw(parent) }));
}

pub(super) fn cleared(call: &mut Call) {
    let Some(mut current) = INSTALLING.get() else { return };
    // This call in the obsolescence loop is reached only for an
    // occupied slot. Multiple lower tiers still mean one replacement.
    if call.result().is_some() && call.caller() == call.memory().at(0x2538f5usize) && call.arg(0) == current.province + Province::BUILDINGS {
        current.replaced = true;
        INSTALLING.set(Some(current));
    }
}

fn actions(construction: bool, replaced: bool, factory: bool) -> impl Iterator<Item = Action> {
    [
        (BuildingAdded, true),
        (BuildingReplaced, replaced),
        (ManufactoryAdded, factory),
        (BuildingCompleted, construction),
        (BuildingUpgraded, construction && replaced),
        (ManufactoryCompleted, construction && factory),
    ]
    .into_iter()
    .filter_map(|(action, yes)| yes.then_some(action))
}

fn added(province: usize, building: usize) -> Option<()> {
    if !watching() {
        return None;
    }
    let m = hooked_memory();
    let id = Province::from_addr(province)?.id(&m).ok()?;
    if id <= 0 {
        return None;
    }
    let factory = Building::from_addr(building)?.is_goods_manufactory(&m).ok()?;
    let installation = INSTALLING.get().filter(|i| i.province == province && i.building == building);
    for a in actions(installation.is_some_and(|i| i.construction), installation.is_some_and(|i| i.replaced), factory) {
        monitor::observe(Event::province(a, id as u32));
    }
    Some(())
}

eu4_harmony_core_native::mid_hook! {
    ADDED(ctx) -> Done = 0xa0493f => {
        ctx.r8 = ctx.rbx;
        ctx.rdx = ctx.rdi;
        added(ctx.rdi, ctx.rsi);
        Exit::Done
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(0x62284dusize, "e8 be 0f c3 ff", "finish a temporary construction for add_building"),
        Point::keep(0x2538a2usize, "48 8b 5e 38", "province during building replacement").uses(&[Construction::PROVINCE]),
        Point::observe(FINISH_BUILDING, FINISH_BUILDING_BYTES, "identify building construction or instant addition", 1, Some(begin), Some(end)),
        Point::keep(0x2538d5usize, "83 78 14 00 0f 84 cc 00 00 00", "skip an unoccupied obsolete slot"),
        Point::keep(0x2538f0usize, "e8 6b ba f9 ff", "clear an obsolete building"),
        Point::keep(0xa048c1usize, "0f 11 00 40 84 ed", "write the occupied building slot"),
        Point::mid_hook(0xa04939usize, "4c 8b c3 48 8b d7", "building slot filled before applying its effects", &ADDED),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_construction_also_reports_completion() {
        assert_eq!(actions(false, false, false).collect::<Vec<_>>(), [BuildingAdded]);
        assert_eq!(actions(false, true, false).collect::<Vec<_>>(), [BuildingAdded, BuildingReplaced]);
        assert_eq!(actions(true, true, false).collect::<Vec<_>>(), [BuildingAdded, BuildingReplaced, BuildingCompleted, BuildingUpgraded]);
        assert_eq!(actions(false, false, true).collect::<Vec<_>>(), [BuildingAdded, ManufactoryAdded]);
        assert_eq!(actions(true, false, true).collect::<Vec<_>>(), [BuildingAdded, ManufactoryAdded, BuildingCompleted, ManufactoryCompleted]);
    }
}
