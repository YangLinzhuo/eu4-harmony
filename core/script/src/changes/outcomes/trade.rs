//! Merchant assignment and travel are distinct from arrival.
use super::*;
use eu4_harmony_core_native::objects::{Construction, TradeNodeEntry};
use world::envoys::{HAS_MERCHANT, MISSION};
const TRAVEL: usize = 0x98;
const RETURNING: i32 = 2;

// A new trade task is attached to a specific merchant. Arrival and
// changes of trade policy leave that link alone.
fn dispatch(call: &mut Call) {
    if !monitor::watches(Source::Commerce) {
        return;
    }
    let m = call.memory();
    let Some(task) = Construction::from_addr(call.arg(0)) else { return };
    let merchant = call.arg(2);
    let Ok(owner) = task.country(&m) else { return };
    if !owner.normal() || merchant == 0 || m.ptr(merchant + MISSION).ok().is_none_or(|previous| previous == task.addr()) {
        return;
    }
    verify(call, move |m, _| {
        (m.ptr(merchant + MISSION).ok()? == task.addr() && m.i32(task.addr() + TRAVEL).ok()? != RETURNING).then(|| Event::country(MerchantSent, owner))
    });
}

fn recall(call: &mut Call) {
    if !monitor::watches(Source::Commerce) {
        return;
    }
    let m = call.memory();
    let Some(task) = Construction::from_addr(call.arg(0)) else { return };
    let Ok(owner) = task.country(&m) else { return };
    if owner.normal() && m.i32(task.addr() + TRAVEL).is_ok_and(|phase| phase != RETURNING) {
        verify(call, move |m, _| (m.i32(task.addr() + TRAVEL).ok()? == RETURNING).then(|| Event::country(MerchantRecalled, owner)));
    }
}

fn select(call: &mut Call) {
    if !monitor::watches(Source::Commerce) {
        return;
    }
    let m = call.memory();
    // Arrival and automatic node updates use the same setter to
    // initialize a default. Only count an explicit policy selection.
    if call.caller() != m.at(0xc2681usize) {
        return;
    }
    let Some(entry) = TradeNodeEntry::from_addr(call.arg(0)) else { return };
    let Ok(owner) = entry.country(&m) else { return };
    let Ok(old) = entry.policy(&m) else { return };
    if !owner.normal() || m.u8(entry.addr() + HAS_MERCHANT).ok() != Some(1) {
        return;
    }
    verify(call, move |m, _| {
        let new = entry.policy(m).ok()?;
        (new != 0 && new != old).then(|| Event::country(TradePolicyChanged, owner))
    });
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(0x25c9c4usize, "89 af 98 00 00 00", "store merchant travel phase").uses(&[TRAVEL]),
        Point::keep(0xc267cusize, "e8 ef b4 a9 00", "apply selected trade policy"),
        Point::keep(0xb5dbd3usize, "48 8b 8b b0 00 00 00", "active merchant policy").uses(&[TradeNodeEntry::POLICY]),
        Point::observe(0xb5db70usize, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57", "replace a node trade policy", 3, Some(select), Some(finish)),
        Point::keep(0x25c7a4usize, "49 8b 40 10", "merchant assignment").uses(&[MISSION]),
        Point::observe(0x25c780usize, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57", "assign a merchant mission", 4, Some(dispatch), Some(finish)),
        Point::observe(0x25ba70usize, "48 89 5c 24 08 57 48 83 ec 20 4c 8b 05 f7 43 0e 02", "return a merchant from a node", 1, Some(recall), Some(finish)),
    ]
}
