//! Additional entry points for Paradox scripts in common/on_actions.
//! War declarations run immediately. Other sources dispatch at a game frame.
use super::ON_WAR_DECLARED;
use eu4_harmony_core_base::log;
use eu4_harmony_core_native::{
    game_string,
    memory::Memory,
    objects::{
        campaign::functions::{PERFORM_ACTION, PERFORM_ACTION_BYTES},
        DiplomaticAction,
    },
    points::{GameFunction, Point},
};
use eu4_harmony_core_world::{conditions, GResult};

const ON_ACTION_MANAGER: usize = 0x242bd68;
const FIND_ACTION: GameFunction<2> = GameFunction::at(0x47dcc0);
const DECLARATION_SLOT: usize = 0x6f0;

// The diplomatic effect and on_war_declared can both call add_to_war.
eu4_harmony_core_native::mid_hook! {
    PARTICIPANTS_READY(ctx) -> Done = 0x502df1 => {
        crate::changes::wars::participants_ready(ctx.rbx);
        // SAFETY: replay the declaration pointer load on the successful path.
        ctx.rcx = unsafe { *(ctx.frame_addr(DECLARATION_SLOT as isize) as *const usize) };
        Exit::Done
    }
}

// Only the success path reaches this cleanup, after both sides joined and
// the scripted diplomatic effect ran. No live war pointer crosses dispatch.
eu4_harmony_core_native::mid_hook! {
    WAR_DECLARED(ctx) -> Done = 0x502e06 => {
        let m = eu4_harmony_core_native::memory::hooked_memory();
        crate::changes::wars::created(&m, ctx.rbx);
        if let Err(e) = war_declared(&m, ctx.frame_addr(DECLARATION_SLOT as isize)) {
            log!("{} failed: {}", ON_WAR_DECLARED.name, e.message);
        }
        ctx.rcx = ctx.frame_addr(0x390);
        Exit::Done
    }
}

fn war_declared(m: &Memory, slot: usize) -> GResult<()> {
    let Some(binding) = find(m, ON_WAR_DECLARED.name)? else { return Ok(()) };
    let Some(declaration) = DiplomaticAction::from_addr(m.ptr(slot)?) else { return Ok(()) };
    let (from, to) = (declaration.from(m)?, declaration.to(m)?);
    let special = eu4_harmony_core_world::special_countries(m)?;
    if !super::monitor::ordinary(from, &special) || !super::monitor::ordinary(to, &special) {
        return Ok(());
    }
    let (_from, mut scope) = conditions::Scope::with_country_from(m, from, to)?;
    binding.run(m, &mut scope)
}

/// Both addresses belong to the current manager and are valid only for
/// synchronous dispatch. Keep the keyword alone between calls.
pub(super) struct Binding {
    manager: usize,
    action: usize,
}

impl Binding {
    fn run(self, m: &Memory, scope: &mut conditions::Scope<'_>) -> GResult<()> {
        PERFORM_ACTION.call(m, [self.manager, self.action, scope.address()])?;
        eu4_harmony_core_native::speed_up::note_world_state_changed();
        Ok(())
    }
}

pub(super) fn find(m: &Memory, key: &str) -> GResult<Option<Binding>> {
    let manager = m.ptr(m.at(ON_ACTION_MANAGER))?;
    if manager == 0 {
        return Ok(None);
    }
    // A miss returns null, unlike the C-string wrapper with its fallback object.
    let action = game_string::with_string(m, key.as_bytes(), |name| FIND_ACTION.call(m, [manager, name]))?;
    Ok((action != 0).then_some(Binding { manager, action }))
}

pub(super) fn perform(m: &Memory, key: &str, scope: &mut conditions::Scope<'_>) -> GResult<()> {
    if let Some(binding) = find(m, key)? {
        binding.run(m, scope)?;
    }
    Ok(())
}

pub fn points() -> Vec<Point> {
    vec![
        Point::keep(0x9446e4usize, "48 8b 05 7d 76 ae 01", "on action manager").uses(&[ON_ACTION_MANAGER]),
        Point::keep(FIND_ACTION, "48 89 5c 24 18 48 89 7c 24 20 41 56 48 83 ec 20 4c 8b", "look up an on action by name"),
        Point::keep(PERFORM_ACTION, PERFORM_ACTION_BYTES, "run an on action"),
        Point::mid_hook(0x502deausize, "48 8b 8d f0 06 00 00", "participants ready before diplomatic script", &PARTICIPANTS_READY).uses(&[DECLARATION_SLOT]),
        Point::keep(0x502df1usize, "e8 da 96 fe ff", "run the scripted diplomatic effect after initialization"),
        Point::keep(0x502df6usize, "48 8b cb e8 52 cb 88 00 90", "new war in RBX after the initial participants join"),
        Point::mid_hook(0x502dffusize, "48 8d 8d 90 03 00 00", "on_war_declared after the declaration", &WAR_DECLARED),
    ]
}
