//! Record the actual membership stores. A battle can begin and end
//! between two frames. No unit or battle pointer survives a hook.
use super::*;
use crate::catalogue::Action;
use eu4_harmony_core_native::objects::campaign::UNIT_TAKEN_OUT;
use eu4_harmony_core_native::{memory::hooked_memory, objects::Battle};

const KIND: usize = 0x60;
const LAND: usize = 0xe61f0;
const SIEGE: usize = 0xe6250;
const PHASE_DAYS: usize = 0x38;
const BREACH: usize = 0x60;
const BREACH_PROGRESS: usize = 0x64;
const ORIGINAL_CONTROLLER: usize = 0x54;

fn army(m: &Memory, address: usize) -> Option<Unit> {
    let u = Unit::from_addr(address)?;
    (u.vtable(m).ok()? == m.at(classes::ARMY)).then_some(u)
}

fn transition(old: bool, new: bool, start: Action, end: Action) -> Option<Action> {
    (old != new).then_some(if new { start } else { end })
}

fn report_army(address: usize, action: Option<Action>) -> Option<()> {
    let a = action?;
    if !monitor::watches(Source::ArmyState) {
        return None;
    }
    let m = hooked_memory();
    let tag = army(&m, address)?.owner(&m).ok()?;
    if tag.normal() {
        monitor::observe(Event::country(a, tag));
    }
    Some(())
}

fn fleet(address: usize, next: usize) {
    // SAFETY: these are the game's stores to the live army's transport.
    let old = unsafe { ((address + Unit::FLEET) as *mut usize).replace(next) };
    report_army(address, transition(old != 0, next != 0, ArmyEmbarked, ArmyDisembarked));
}

fn retreat(address: usize, first: Option<u8>, second: u8) {
    // SAFETY: the two adjacent bytes start at an odd address. The follower
    // path changes only the second flag. Preserve the first in that case.
    let flags = (address + Unit::RETREATING) as *mut u8;
    let (old, new) = unsafe {
        let a = flags.read();
        let b = flags.add(1).replace(second);
        if let Some(v) = first {
            flags.write(v);
        }
        (a | b, first.unwrap_or(a) | second)
    };
    report_army(address, transition(old != 0, new != 0, ArmyRetreatStarted, ArmyRetreatEnded));
}

fn membership(address: usize, next: usize) -> Option<()> {
    // SAFETY: the original instruction stores a pointer in the live unit.
    let old = unsafe { ((address + Unit::BATTLE) as *mut usize).replace(next) };
    if old == next || !monitor::watches(Source::Combat) {
        return None;
    }
    let m = hooked_memory();
    let unit = army(&m, address)?;
    let owner = unit.owner(&m).ok()?;
    let id = unit.location(&m).ok()??.id(&m).ok()?;
    if !owner.normal() || id <= 0 {
        return None;
    }
    if old != 0 {
        monitor::observe(Event::province(ArmyLeftBattle, id as u32).from(owner).if_surviving(unit.id(&m).ok()?));
    }
    if next != 0 {
        monitor::observe(Event::province(ArmyJoinedBattle, id as u32).from(owner));
    }
    Some(())
}

fn attacker(m: &Memory, battle: &Battle) -> Option<Tag> {
    let side = battle.sides().get(m, 0).ok()??;
    side.countries().get(m, 0, 4096).ok()??.tag(m).ok().filter(|t| t.valid())
}

fn combat(address: usize, action: Action) -> Option<()> {
    if !monitor::watches(Source::Combat) {
        return None;
    }
    let m = hooked_memory();
    let kind = m.vslot(address, KIND).ok()?;
    let a = match action {
        BattleStarted if kind == m.at(SIEGE) => SiegeStarted,
        BattleStarted | BattlePhaseChanged if kind == m.at(LAND) => action,
        FortBreached | AssaultFailed | SiegeAbandoned if kind == m.at(SIEGE) => action,
        _ => return None,
    };
    let battle = Battle::from_addr(address)?;
    let tag = attacker(&m, &battle)?;
    let province = battle.province(&m).ok()??;
    let id = province.id(&m).ok()?;
    if a == SiegeAbandoned && (battle.settled(&m).ok()? || province.controller(&m).ok()?.0 != m.u64(address + ORIGINAL_CONTROLLER).ok()?) {
        return None;
    }
    if id > 0 {
        monitor::observe(Event::province(a, id as u32).from(tag));
    }
    Some(())
}

fn breach(address: usize, next: i32) {
    // SAFETY: all three paths store the new count on a live siege.
    let old = unsafe { ((address + BREACH) as *mut i32).replace(next) };
    if old == 0 && next > 0 {
        combat(address, FortBreached);
    }
}

const ASSAULTING: usize = 0x74;
fn assault(call: &mut Call) {
    let m = call.memory();
    let addr = call.arg(0);
    if monitor::watches(Source::ArmyResults) && call.arg(1) as u8 != 0 && m.u8(addr + ASSAULTING).ok() == Some(0) {
        super::outcomes::verify(call, move |m, _| {
            if m.u8(addr + ASSAULTING).ok()? == 0 {
                return None;
            }
            let battle = Battle::from_addr(addr)?;
            let id = province_id(battle.province(m).ok()??.id(m).ok()?)?;
            Some(Event::province(AssaultStarted, id).from(attacker(m, &battle)?))
        });
    }
    // Only the branch where the garrison survives. The success branch
    // also stops the assault but returns to 0x23e4dc.
    if call.caller() == call.memory().at(0x23e3fcusize) {
        combat(call.arg(0), AssaultFailed);
    }
}

fn removed(call: &mut Call) {
    super::outcomes::military::disband(call);
    if !monitor::watches(Source::Combat) && !monitor::watches(Source::Ships) {
        return;
    }
    let m = call.memory();
    // Defeat can clear the battle pointer before requesting deletion.
    let combat = [0x21eec0usize, 0x21f460, 0x23a7e4].into_iter().any(|rva| call.caller() == m.at(rva));
    let Some(u) = Unit::from_addr(call.arg(1)) else { return };
    let Ok(class) = u.vtable(&m) else { return };
    if class == m.at(classes::FLEET) && combat && monitor::watches(Source::Ships) {
        // A fleet can be wiped outright with ships still attached. Prizes
        // and individually sunk ships have already left the roster.
        if let (Ok(owner), Ok(ships)) = (u.owner(&m), u.regiments().read(&m, containers::MOST)) {
            if owner.normal() {
                for _ in ships {
                    monitor::observe(Event::country(ShipSunk, owner));
                }
            }
        }
        return;
    }
    if class != m.at(classes::ARMY) || !monitor::watches(Source::Combat) {
        return;
    }
    // A retreat flag also survives administrative removal, including
    // disband and cleanup. Require the combat resolution caller.
    if !combat {
        return;
    }
    let Ok(owner) = u.owner(&m) else { return };
    if is_rebel(owner) {
        if let Some(id) = u.location(&m).ok().flatten().and_then(|p| p.id(&m).ok()).filter(|id| *id > 0) {
            monitor::observe(Event::province(RebelsDefeated, id as u32));
        }
    } else if owner.normal() {
        monitor::observe(Event::country(ArmyDestroyed, owner));
    }
}

eu4_harmony_core_native::mid_hook! {
    LOSE(ctx) -> Done = 0x21eb9f => {
        membership(ctx.r14, ctx.r12);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    SECONDARY(ctx) -> Done = 0x21edde => {
        retreat(ctx.r14, None, 1);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    SECONDARY_OTHER(ctx) -> Done = 0x21ee5b => {
        retreat(ctx.r14, None, 1);
        Exit::Done
    }
}

fn cleanup(call: &mut Call) {
    // The attacking side still owns its country list at teardown entry.
    combat(call.arg(0), SiegeAbandoned);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeat_stores_are_silent_and_opposite_changes_survive() {
        let events: Vec<_> = [0u8, 1, 3, 2, 0, 0].windows(2).filter_map(|v| transition(v[0] != 0, v[1] != 0, ArmyRetreatStarted, ArmyRetreatEnded)).collect();
        assert_eq!(events, [ArmyRetreatStarted, ArmyRetreatEnded]);
    }
}

eu4_harmony_core_native::mid_hook! {
    EMBARK(ctx) -> Done = 0x90adcc => {
        fleet(ctx.rax, ctx.rbx);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    DISEMBARK(ctx) -> Done = 0x90ae98 => {
        fleet(ctx.rax, 0);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    RETREAT(ctx) -> Done = 0xd4a4c2 => {
        retreat(ctx.rdi, Some(ctx.rbp as u8), ctx.rbp as u8);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    RETREAT_OTHER(ctx) -> Done = 0xd4a4d2 => {
        retreat(ctx.rdi, Some(ctx.rbp as u8), ctx.rbp as u8);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    FOLLOW(ctx) -> Done = 0xd4a540 => {
        retreat(ctx.rcx, None, ctx.rdx as u8);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    RESET(ctx) -> Done = 0xd3e992 => {
        retreat(ctx.rsi, Some(0), 0);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    ARRIVE(ctx) -> Done = 0xd52a60 => {
        retreat(ctx.r12, Some(0), 0);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    JOIN(ctx) -> Done = 0x23b1b7 => {
        membership(ctx.rbx, ctx.rdi);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    DEFEND(ctx) -> Done = 0x24846f => {
        membership(ctx.r14, ctx.rdi);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    DEFEND_OTHER(ctx) -> Done = 0x2484b2 => {
        membership(ctx.rsi, ctx.rdi);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    REINFORCE(ctx) -> Done = 0x22ab4c => {
        membership(ctx.rdi, ctx.rsi);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    CLEAR(ctx) -> Done = 0x21f516 => {
        membership(ctx.rdi, ctx.rbp);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    LEAVE(ctx) -> Done = 0x23b30f => {
        membership(ctx.rdi, 0);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    START(ctx) -> Done = 0x2484c1 => {
        // SAFETY: replay the load of the province unit list.
        ctx.rbx = unsafe { *((ctx.r13 + Province::UNITS) as *const usize) };
        combat(ctx.rdi, BattleStarted);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    PHASE_CHANGE(ctx) -> Done = 0x22ca28 => {
        // The no-change branch jumps directly to 0x22ca35.
        // SAFETY: replay the counter reset immediately before the toggle.
        unsafe {
            *((ctx.r14 + PHASE_DAYS) as *mut u32) = 0;
        }
        combat(ctx.r14, BattlePhaseChanged);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    ROLL(ctx) -> Done = 0x23ffcd => {
        breach(ctx.rbp, ctx.rax as i32); // SAFETY: replay the adjacent progress store.
        unsafe {
            *((ctx.rbp + BREACH_PROGRESS) as *mut u32) = ctx.r11 as u32;
        }
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    BARRAGE(ctx) -> Done = 0x951021 => {
        breach(ctx.r14, ctx.rax as i32);
        ctx.rdi = 0; // The following cmp overwrites the xor flags.
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    BARRAGE_OTHER(ctx) -> Done = 0x951206 => {
        breach(ctx.rcx, ctx.rax as i32);
        ctx.rdx = ctx.frame_addr(0x270);
        Exit::Done
    }
}

fn spawn(address: usize) {
    if !monitor::watches(Source::Registration) {
        return;
    }
    let Some(p) = Province::from_addr(address) else { return };
    if let Ok(id) = p.id(&hooked_memory()) {
        if id > 0 {
            monitor::observe(Event::province(RebelsSpawned, id as u32));
        }
    }
}

eu4_harmony_core_native::mid_hook! {
    DEFEAT(ctx) -> Done = 0x21ee0d => {
        retreat(ctx.r14, Some(1), 1);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    FALLBACK(ctx) -> Done = 0x21ee81 => {
        retreat(ctx.r14, Some(1), 1);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    SCATTER(ctx) -> Done = 0x90f0f3 => {
        retreat(ctx.r13, Some(1), 1);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    DETACH(ctx) -> Done = 0xa9e2a7 => {
        retreat(ctx.rdi, Some(1), 1);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    DETACH_OTHER(ctx) -> Done = 0xaa4671 => {
        retreat(ctx.r12, Some(1), 1);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    ROUT(ctx) -> Done = 0xd6b9f7 => {
        retreat(ctx.rbx, None, 1);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    STOP(ctx) -> Done = 0xd4f10d => {
        retreat(ctx.rcx, None, 0);
        Exit::Done
    }
}

eu4_harmony_core_native::mid_hook! {
    SPAWN(ctx) -> Done = 0xa9c783 => {
        // SAFETY: restore the province argument to the placement method.
        ctx.rdx = unsafe { *(ctx.frame_addr(0x130) as *const usize) };
        spawn(ctx.rdx);
        Exit::Done
    }
}

pub(super) fn points() -> Vec<Point> {
    vec![
        Point::mid_hook(0x21ee03usize, "66 41 c7 86 03 02 00 00 01 01", "order retreat after defeat", &DEFEAT).uses(&[Unit::RETREATING]),
        Point::mid_hook(0x21ee77usize, "66 41 c7 86 03 02 00 00 01 01", "order retreat on the alternate defeat path", &FALLBACK).uses(&[Unit::RETREATING]),
        Point::mid_hook(0x90f0e9usize, "66 41 c7 85 03 02 00 00 01 01", "retreat after transport loss", &SCATTER).uses(&[Unit::RETREATING]),
        Point::mid_hook(0xa9e29eusize, "66 c7 87 03 02 00 00 01 01", "retreat after a faction change", &DETACH).uses(&[Unit::RETREATING]),
        Point::mid_hook(0xaa4666usize, "66 41 c7 84 24 03 02 00 00 01 01", "retreat on alternate faction change", &DETACH_OTHER).uses(&[Unit::RETREATING]),
        Point::mid_hook(0xd6b9f0usize, "c6 83 04 02 00 00 01", "order a secondary retreat", &ROUT).uses(&[Unit::RETREATING + 1]),
        Point::mid_hook(0xd4f106usize, "c6 81 04 02 00 00 00", "reset the secondary retreat flag", &STOP).uses(&[Unit::RETREATING + 1]),
        Point::mid_hook(0xa9c77cusize, "48 8b 95 30 01 00 00", "place a new rebel army", &SPAWN),
        Point::keep(0x21eebbusize, "e8 60 9f 54 00", "defeated unit with no retreat"),
        Point::keep(0x21f45busize, "e8 c0 99 54 00", "remove a combat casualty"),
        Point::keep(0x23a7dfusize, "e8 3c e6 52 00", "remove an army during settlement"),
        Point::observe(
            0x768e20usize,
            "48 89 5c 24 08 48 89 74 24 18 48 89 7c 24 20 55",
            "remove a unit from the world",
            3,
            Some(removed),
            Some(super::outcomes::finish),
        ),
        Point::mid_hook(0x21eb98usize, "4d 89 a6 c0 00 00 00", "detach the losing side", &LOSE).uses(&[Unit::BATTLE]),
        Point::mid_hook(0x21edd6usize, "41 c6 86 04 02 00 00 01", "set the retreat flag before updating followers", &SECONDARY).uses(&[Unit::RETREATING + 1]),
        Point::mid_hook(0x21ee53usize, "41 c6 86 04 02 00 00 01", "set the retreat flag on the alternate defeat path", &SECONDARY_OTHER)
            .uses(&[Unit::RETREATING + 1]),
        Point::keep(0x248457usize, "ff 50 60 83 f8 03", "combat kind method").uses(&[KIND]),
        Point::keep(LAND, "b8 01 00 00 00 c3", "land battle kind"),
        Point::keep(SIEGE, "b8 03 00 00 00 c3", "siege kind"),
        Point::keep(0x23c163usize, "48 8b 80 70 04 00 00 48 89 43 54", "record controller at siege creation").uses(&[ORIGINAL_CONTROLLER]),
        Point::observe(0x23a690usize, "40 53 57 41 57 48 83 ec 30 48 83 79 30 00 4c 8b", "combat teardown", 1, Some(cleanup), None),
        Point::keep(0x23e3f7usize, "e8 64 e5 ff ff", "assault fails with the garrison intact"),
        Point::keep(0x23c9c8usize, "40 88 77 74", "write siege assault flag").uses(&[ASSAULTING]),
        Point::observe(
            0x23c960usize,
            "48 89 5c 24 08 48 89 74 24 10 44 88 44 24 18 57",
            "change assault state",
            3,
            Some(assault),
            Some(super::outcomes::finish),
        ),
        Point::mid_hook(0x90adc5usize, "48 89 98 18 02 00 00", "load an army", &EMBARK).uses(&[Unit::FLEET]),
        Point::mid_hook(0x90ae8dusize, "48 c7 80 18 02 00 00 00 00 00 00", "unload an army", &DISEMBARK).uses(&[Unit::FLEET]),
        Point::mid_hook(0xd4a4b4usize, "40 88 af 03 02 00 00 40 88 af 04 02 00 00", "change both retreat flags", &RETREAT)
            .uses(&[Unit::RETREATING, Unit::RETREATING + 1]),
        Point::mid_hook(0xd4a4c4usize, "40 88 af 03 02 00 00 40 88 af 04 02 00 00", "change both retreat flags on the alternate path", &RETREAT_OTHER)
            .uses(&[Unit::RETREATING, Unit::RETREATING + 1]),
        Point::mid_hook(0xd4a53ausize, "88 91 04 02 00 00", "change the secondary retreat flag", &FOLLOW).uses(&[Unit::RETREATING + 1]),
        Point::mid_hook(0xd3e989usize, "66 c7 86 03 02 00 00 00 00", "reset retreat flags", &RESET).uses(&[Unit::RETREATING]),
        Point::mid_hook(0xd52a55usize, "66 41 c7 84 24 03 02 00 00 00 00", "finish a retreat on arrival", &ARRIVE).uses(&[Unit::RETREATING]),
        Point::mid_hook(0x23b1b0usize, "48 89 bb c0 00 00 00", "join the attacking side", &JOIN).uses(&[Unit::BATTLE]),
        Point::mid_hook(0x248468usize, "49 89 be c0 00 00 00", "attach the first defender", &DEFEND).uses(&[Unit::BATTLE]),
        Point::mid_hook(0x2484abusize, "48 89 be c0 00 00 00", "attach the alternate defender", &DEFEND_OTHER).uses(&[Unit::BATTLE]),
        Point::mid_hook(0x22ab45usize, "48 89 b7 c0 00 00 00", "reinforce a battle", &REINFORCE).uses(&[Unit::BATTLE]),
        Point::mid_hook(0x21f50fusize, "48 89 af c0 00 00 00", "detach units at settlement", &CLEAR).uses(&[Unit::BATTLE]),
        Point::mid_hook(UNIT_TAKEN_OUT, "48 c7 87 c0 00 00 00 00 00 00 00", "detach an individual unit", &LEAVE).uses(&[Unit::BATTLE]),
        Point::mid_hook(0x2484bausize, "49 8b 9d 50 03 00 00", "combat established before reinforcements", &START).uses(&[Province::UNITS]),
        Point::mid_hook(0x22ca20usize, "41 c7 46 38 00 00 00 00", "reset the phase duration", &PHASE_CHANGE).uses(&[PHASE_DAYS]),
        Point::keep(0x22ca28usize, "33 c0 41 39 46 40 0f 94 c0 41 89 46 40", "toggle the phase after its duration expires"),
        Point::mid_hook(0x23ffc6usize, "89 45 60 44 89 5d 64", "breach on siege roll", &ROLL).uses(&[BREACH, BREACH_PROGRESS]),
        Point::mid_hook(0x95101busize, "41 89 46 60 33 ff", "breach on bombardment", &BARRAGE).uses(&[BREACH]),
        Point::keep(0x951021usize, "83 7e 20 32", "comparison replaces barrage flags before the branch"),
        Point::mid_hook(0x9511fcusize, "89 41 60 48 8d 95 70 02 00 00", "breach on alternate bombardment", &BARRAGE_OTHER).uses(&[BREACH]),
    ]
}
