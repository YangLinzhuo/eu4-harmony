//! Record one event for a directed relation. The two countries' local
//! references to a subsidy are linked before the world accepts the record.
use super::*;
use eu4_harmony_core_native::objects::{CountryRelation, DiplomaticAction};

const FLAGS: usize = 0x46;
const SENDER: usize = 0x10;
const RECIPIENT: usize = 0x18;
const REMOVED: usize = 0x28;
const FABRICATION_TARGET: usize = 0x40;

fn embargo(call: &mut Call) {
    if !monitor::watches(Source::Treaties) {
        return;
    }
    let m = call.memory();
    let addr = call.arg(0);
    let Some(r) = CountryRelation::from_addr(addr) else { return };
    let Ok(sender) = m.u64(addr + super::super::diplomacy::OWNER).map(Tag) else { return };
    let Ok(other) = r.other(&m) else { return };
    let Ok(old) = m.u8(addr + FLAGS) else { return };
    verify(call, move |m, _| {
        let new = m.u8(addr + FLAGS).ok()?;
        ((new ^ old) & 2 != 0).then(|| Event::country(if new & 2 != 0 { EmbargoStarted } else { EmbargoEnded }, sender).from(other))
    });
}

fn relation(call: &mut Call, a: Action) {
    if !monitor::watches(Source::Treaties) {
        return;
    }
    let m = call.memory();
    let addr = call.arg(usize::from(a == SubsidiesStarted));
    if a == SubsidiesStarted && call.caller() != m.at(0x5479d9usize) {
        return;
    }
    let Ok(sender) = m.u64(addr + SENDER).map(Tag) else { return };
    let Ok(other) = m.u64(addr + RECIPIENT).map(Tag) else { return };
    if !sender.normal() || !other.normal() || sender == other {
        return;
    }
    if a == SubsidiesEnded && m.u8(addr + REMOVED).ok() != Some(0) {
        return;
    }
    verify(call, move |m, result| {
        let success = match a {
            SubsidiesStarted => result as u8 != 0,
            SubsidiesEnded => m.u8(addr + REMOVED).ok()? != 0,
            GuaranteeGiven => m.u8(addr + REMOVED).ok()? == 0,
            _ => false,
        };
        success.then(|| Event::country(a, sender).from(other))
    });
}

fn fabricate(call: &mut Call) {
    if !monitor::watches(Source::Treaties) {
        return;
    }
    let m = call.memory();
    let Some(action) = DiplomaticAction::from_addr(call.arg(0)) else { return };
    let (Ok(sender), Ok(target)) = (action.from(&m), action.to(&m)) else { return };
    let Some(p) = m.ptr(call.arg(0) + FABRICATION_TARGET).ok().and_then(Province::from_addr) else { return };
    let claimed = move |m: &Memory| Some(p.claims().read(m, containers::MOST).ok()?.contains(&sender));
    if claimed(&m) == Some(false) {
        verify(call, move |m, _| claimed(m)?.then(|| Event::country(ClaimFabricated, sender).from(target)));
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(0xa6fe82usize, "80 62 46 fd 44 08 4a 46", "embargo flag").uses(&[FLAGS]),
        Point::observe(0xa6fe20usize, "48 8b 05 51 00 8d 01 44 0f b6 ca 48 8b d1 48 83", "set directed trade embargo", 2, Some(embargo), Some(finish)),
        Point::keep(0x520e89usize, "48 89 48 10 48 89 50 18", "diplomatic relation participants").uses(&[SENDER, RECIPIENT]),
        Point::keep(0xa5f2bbusize, "c6 43 28 00", "mark linked relation active").uses(&[REMOVED]),
        Point::observe(
            0xa5f230usize,
            "40 53 48 83 ec 20 48 8b 41 10 48 8b d9 4c 8b 51",
            "link guarantee to both countries",
            1,
            Some(|c| relation(c, GuaranteeGiven)),
            Some(finish),
        ),
        Point::keep(0x5479d4usize, "e8 17 99 f9 ff", "register subsidy agreement"),
        Point::observe(
            0x4e12f0usize,
            "48 89 5c 24 08 44 88 44 24 18 55 56 57 41 56 41",
            "insert diplomatic agreement",
            3,
            Some(|c| relation(c, SubsidiesStarted)),
            Some(finish),
        ),
        Point::observe(
            0xa62f80usize,
            "40 53 48 83 ec 20 48 8b d9 48 8d 54 24 30 e8 2d",
            "terminate subsidy agreement",
            1,
            Some(|c| relation(c, SubsidiesEnded)),
            Some(finish),
        ),
        Point::keep(0x5754f9usize, "49 8b 4d 40 e8 be 14 49 00", "fabrication target province").uses(&[FABRICATION_TARGET]),
        Point::observe(0x575490usize, "48 89 5c 24 18 55 56 57 41 54 41 55 41 56 41 57", "fabricate a claim", 1, Some(fabricate), Some(finish)),
    ]
}
