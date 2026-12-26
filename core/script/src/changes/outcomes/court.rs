//! Successful changes to country institutions and personnel.
use super::*;
use eu4_harmony_core_native::objects::campaign::{globals, scope_fields};
use eu4_harmony_core_native::{memory::hooked_memory, objects::EstateEntry};

const LEAGUE: usize = 0x628;
const INSERTED: usize = 8;
const REWARD_RESULT: isize = 0x10;
const REWARD_OWNER: isize = 0x68;
const SCRIPT_RESULT: isize = 0x60;
const SCRIPT_FRAME: isize = 0x1a0;
const DECISION_OWNER: isize = 0x520;
const DEMAND_SCOPE: usize = 0x50;
const PROMOTING_COUNTRY: isize = 0xf0;
const CATEGORY: usize = 0x10;

fn league(call: &mut Call) {
    if !monitor::watches(Source::Court) {
        return;
    }
    let addr = call.arg(0) + LEAGUE;
    let member = Tag(call.arg(1) as u64);
    let contains = move |m: &Memory| -> Option<bool> {
        let entries = containers::entries(m, addr, 8, containers::MOST).ok()?;
        Some(entries.into_iter().any(|p| m.u64(p).ok() == Some(member.0)))
    };
    if member.normal() && contains(&call.memory()) == Some(false) {
        verify(call, move |m, _| contains(m)?.then(|| Event::country(ReligiousLeagueJoined, member)));
    }
}

// Use the same effective country as the effect and demand handlers.
fn scope_country(m: &Memory, scope: usize) -> Option<Tag> {
    let field = if m.u8(scope + scope_fields::OVERRIDE_VALID).ok()? != 0 { scope_fields::OVERRIDE_TAG } else { scope_fields::TAG };
    m.u64(scope + field).ok().map(Tag)
}

// The two mission callers receive an iterator and a byte indicating a new
// insertion. The invalid-scope path shares the script epilogue, so verify
// the returned result pointer before reading the byte.
fn mission(result: usize, expected: usize, owner: impl FnOnce(&Memory) -> Option<Tag>) {
    if result != expected || !monitor::watches(Source::Court) {
        return;
    }
    let m = hooked_memory();
    if matches!(m.u8(result + INSERTED), Ok(1)) {
        if let Some(tag) = owner(&m) {
            monitor::observe(Event::country(MissionCompleted, tag));
        }
    }
}

eu4_harmony_core_native::mid_hook! {
    REWARDED(ctx) -> Done = 0x8d7cdd => {
        // SAFETY: replay the load of the game's world pointer.
        ctx.rcx = unsafe { *(hooked_memory().at(globals::WORLD) as *const usize) };
        mission(ctx.rax, ctx.frame_addr(REWARD_RESULT), |m| m.u64(ctx.frame_addr(REWARD_OWNER)).ok().map(Tag));
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    COMPLETED_BY_SCRIPT(ctx) -> Done = 0x6b947e => {
        ctx.r11 = ctx.stack_addr(SCRIPT_FRAME);
        mission(ctx.rax, ctx.stack_addr(SCRIPT_RESULT), |m| scope_country(m, ctx.rbx));
        Exit::Done
    }
}

fn privilege(call: &mut Call) {
    if !monitor::watches(Source::Court) {
        return;
    }
    let Some(entry) = EstateEntry::from_addr(call.arg(0)) else { return };
    let key = call.arg(1);
    let owner = Tag(call.arg(2) as u64);
    if !owner.normal() || key == 0 {
        return;
    }
    let has = move |m: &Memory| Some(entry.granted().ptr_values(m, containers::MOST).ok()?.contains(&key));
    let Some(old) = has(&call.memory()) else { return };
    verify(call, move |m, _| {
        let now = has(m)?;
        (old != now).then(|| Event::country(if now { EstatePrivilegeGranted } else { EstatePrivilegeRevoked }, owner))
    });
}

fn policy(call: &mut Call) {
    if !monitor::watches(Source::Court) {
        return;
    }
    let lists = call.arg(0);
    let key = call.arg(1);
    let Some(c) = lists.checked_sub(Country::ACTIVE_POLICIES).and_then(Country::from_addr) else { return };
    let Ok(owner) = c.tag(&call.memory()) else { return };
    let has = move |m: &Memory| -> Option<bool> {
        for i in 0..3 {
            let base = lists + Country::POLICY_LISTS + i * Country::POLICY_STRIDE - containers::ARRAY_DATA;
            for item in containers::array(m, base, containers::MOST).ok()? {
                if m.ptr(item + Country::POLICY_DEFINITION).ok()? == key {
                    return Some(true);
                }
            }
        }
        Some(false)
    };
    let Some(old) = has(&call.memory()) else { return };
    verify(call, move |m, _| {
        let now = has(m)?;
        (old != now).then(|| Event::country(if now { PolicyEnacted } else { PolicyRemoved }, owner))
    });
}

// Both writes are inline. The game already resolved the advisor ID and
// the paying country. The notification must follow the skill increment.
eu4_harmony_core_native::mid_hook! {
    PROMOTED(ctx) -> Done = 0x1c68ff => {
        // SAFETY: replay the epilogue's restore of the saved register.
        ctx.rbx = unsafe { *(ctx.stack_addr(0x1f8) as *const usize) };
        if monitor::watches(Source::Court) {
            if let Ok(owner) = hooked_memory().u64(ctx.frame_addr(PROMOTING_COUNTRY)).map(Tag) {
                monitor::observe(Event::country(AdvisorPromoted,owner));
            }
        }
        Exit::Done
    }
}

// The treasury credit and clamped corruption store have both run. A mod
// can change the corruption cost without changing the debasement itself.
eu4_harmony_core_native::mid_hook! {
    DEBASED(ctx) -> Done = 0x5d4d94 => {
        // SAFETY: restore the local pointer used to update the cooldown.
        ctx.rax = unsafe { *(ctx.frame_addr(0x180) as *const usize) };
        if monitor::watches(Source::Court) {
            if let Some(owner) = Country::from_addr(ctx.rsi).and_then(|c| c.tag(&hooked_memory()).ok()) {
                monitor::observe(Event::country(CurrencyDebased,owner));
            }
        }
        Exit::Done
    }
}

fn abdicate(call: &mut Call) {
    let m = call.memory();
    if !monitor::watches(Source::Court) || call.caller() != m.at(0x2bc942usize) {
        return;
    }
    let Some(c) = Country::from_addr(call.arg(0)) else { return };
    let (Ok(owner), Ok(Some(old))) = (c.tag(&m), c.ruler(&m)) else { return };
    verify(call, move |m, _| (c.ruler(m).ok()?.map(|r| r.addr()) != Some(old.addr())).then(|| Event::country(Abdication, owner)));
}
fn factions(m: &Memory, c: Country) -> Option<BTreeMap<u64, i32>> {
    c.rebel_factions().read(m, containers::MOST).ok()?.into_iter().map(|r| Some((r.id(m).ok()?, r.progress(m).ok()?))).collect()
}

fn spending(call: &mut Call) {
    if !monitor::watches(Source::Court) {
        return;
    }
    let m = call.memory();
    let Ok(kind) = m.i32(call.arg(0) + CATEGORY) else { return };
    if !matches!(kind, 15 | 21) {
        return;
    }
    let t = Tag(call.arg(1) as u64);
    let Some(c) = country(&m, t) else { return };
    if kind == 15 {
        let Ok(old) = c.inflation(&m) else { return };
        verify(call, move |m, _| (c.inflation(m).ok()? < old).then(|| Event::country(InflationReduced, t)));
    } else {
        let Some(old) = factions(&m, c) else { return };
        verify(call, move |m, _| {
            let now = factions(m, c)?;
            old.iter().any(|(k, v)| now.get(k).is_some_and(|n| n < v)).then(|| Event::country(HarshTreatment, t))
        });
    }
}

// The game resolves the decision's root country before applying its
// effects and keeps the tag in this frame, including for province scopes.
eu4_harmony_core_native::mid_hook! {
    DECIDED(ctx) -> Done = 0x48a222 => {
        // SAFETY: replay the load of the world's human player flags.
        ctx.rdx = unsafe { *((ctx.rcx + World::HUMANS) as *const usize) };
        if monitor::watches(Source::Court) {
            if let Ok(owner) = hooked_memory().u64(ctx.frame_addr(DECISION_OWNER)) {
                monitor::observe(Event::country(DecisionTaken, Tag(owner)));
            }
        }
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    ACCEPTED(ctx) -> Done = 0xaa9ab3 => {
        // SAFETY: restore the local list after the faction's effects.
        ctx.rbx = unsafe { *(ctx.stack_addr(0x50) as *const usize) };
        if monitor::watches(Source::Court) {
            if let Some(owner) = scope_country(&hooked_memory(), ctx.r13 + DEMAND_SCOPE) {
                monitor::observe(Event::country(RebelDemandsAccepted, owner));
            }
        }
        Exit::Done
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::keep(0xa7f34dusize, "48 81 c1 28 06 00 00", "league member vector").uses(&[LEAGUE]),
        Point::observe(0xa7f340usize, "48 89 54 24 10 53 48 83 ec 20 48 8b d9 48 81 c1", "add country to religious league", 2, Some(league), Some(finish)),
        Point::keep(0x429af1usize, "4c 8b f2", "save the insertion result pointer"),
        Point::keep(0x429ba9usize, "41 c6 46 08 00 49 8b c6", "return an existing entry").uses(&[INSERTED]),
        Point::keep(0x429db3usize, "41 c6 46 08 01 e9 f1 fd ff ff", "return a newly inserted entry").uses(&[INSERTED]),
        Point::keep(0x8d7aacusize, "48 8b 59 70 48 89 5d 68", "preserve the mission owner's tag").uses(&[REWARD_OWNER as usize]),
        Point::keep(0x8d7ccdusize, "48 8d 55 10 e8 fa 1d b5 ff", "insert after the mission reward").uses(&[REWARD_RESULT as usize]),
        Point::mid_hook(0x8d7cd6usize, "48 8b 0d 9b 81 a6 01", "mission reward registered", &REWARDED).uses(&[globals::WORLD]),
        Point::keep(
            0x6b912fusize,
            "48 8b da 48 8b f9 b8 44 00 00 00 b9 2c 00 00 00 80 7a 4b 00 0f 44 c1 48 8b 14 10",
            "effective country of the mission scope",
        )
        .uses(&[scope_fields::OVERRIDE_TAG, scope_fields::TAG, scope_fields::OVERRIDE_VALID]),
        Point::keep(0x6b946cusize, "48 8d 54 24 60 e8 5a 06 d7 ff", "insert scripted mission").uses(&[SCRIPT_RESULT as usize]),
        Point::mid_hook(0x6b9476usize, "4c 8d 9c 24 a0 01 00 00", "scripted mission result", &COMPLETED_BY_SCRIPT).uses(&[SCRIPT_FRAME as usize]),
        Point::keep(0x489ebfusize, "48 8d 95 20 05 00 00 49 8d 4f 70 e8 11 dd 26 00", "resolve the decision's country").uses(&[DECISION_OWNER as usize]),
        Point::keep(0x48a211usize, "ff 50 78", "apply a decision effect"),
        Point::mid_hook(0x48a21busize, "48 8b 91 48 1d 00 00", "decision effect returned", &DECIDED).uses(&[World::HUMANS]),
        Point::keep(0xaa91dcusize, "4c 8b e9", "retain the demand command"),
        Point::keep(0xaa9aa2usize, "49 8d 55 50 49 8b cc e8 62 97 ff ff", "accept faction demands in the command scope").uses(&[DEMAND_SCOPE]),
        Point::keep(0xaa323dusize, "b8 44 00 00 00 b9 2c 00 00 00 44 38 62 4b 0f 44 c1 48 8b 04 10", "effective country accepting demands").uses(&[
            scope_fields::OVERRIDE_TAG,
            scope_fields::TAG,
            scope_fields::OVERRIDE_VALID,
        ]),
        Point::mid_hook(0xaa9aaeusize, "48 8b 5c 24 50", "faction demands took effect", &ACCEPTED),
        Point::observe(0x71fb10usize, "4c 89 44 24 18 48 89 54 24 10 55 53 56 57 41 54", "grant estate privilege", 3, Some(privilege), Some(finish)),
        Point::observe(0x71ff80usize, "48 89 5c 24 08 48 89 74 24 20 4c 89 44 24 18 55", "remove estate privilege", 3, Some(privilege), Some(finish)),
        Point::keep(0x48a965usize, "48 81 c1 40 01 00 00", "country policies").uses(&[Country::ACTIVE_POLICIES]),
        Point::keep(0x958b20usize, "4e 8b 5c d9 10", "active policy lists").uses(&[Country::POLICY_LISTS]),
        Point::keep(0x958b02usize, "4c 8d 1c 40 4d 03 db 45 33 e4 45 8b c4 4e 8d 34 d9 4d 63 56 1c", "index a policy category by six pointer widths"),
        Point::keep(0x958b38usize, "48 39 73 10", "policy definition in active record").uses(&[Country::POLICY_DEFINITION]),
        Point::observe(0x958780usize, "48 89 5c 24 10 48 89 74 24 18 48 89 7c 24 20 55", "activate policy", 2, Some(policy), Some(finish)),
        Point::observe(0x958ad0usize, "48 89 5c 24 08 48 89 74 24 10 48 89 7c 24 18 4c", "deactivate policy", 2, Some(policy), Some(finish)),
        Point::keep(0x1c658busize, "4c 89 9d f0 00 00 00", "save the promoting country").uses(&[PROMOTING_COUNTRY as usize]),
        Point::keep(0x1c68f4usize, "ff 40 40", "increment the resolved advisor's skill"),
        Point::mid_hook(0x1c68f7usize, "48 8b 9c 24 f8 01 00 00", "advisor skill increased", &PROMOTED),
        Point::keep(0x2bc93dusize, "e8 2e e8 04 00", "abdication calls ruler replacement"),
        Point::observe(0x30b170usize, "88 54 24 10 55 53 56 57 41 54 41 55 41 56 41 57", "replace ruler by abdication", 2, Some(abdicate), Some(finish)),
        Point::keep(0x5d4d87usize, "89 8e d0 0e 00 00", "commit debasement corruption"),
        Point::mid_hook(0x5d4d8dusize, "48 8b 85 80 01 00 00", "currency debased", &DEBASED),
        Point::keep(0x94f1b1usize, "4c 63 46 10", "power spending category").uses(&[CATEGORY]),
        Point::observe(0x94f140usize, "48 89 5c 24 08 48 89 74 24 10 57 48 83 ec 30 48", "apply power spending", 2, Some(spending), Some(finish)),
    ]
}
