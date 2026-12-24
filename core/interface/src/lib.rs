//! Native game `.gui` interface integration: host-window element binding,
//! extension windows and pop-ups, window ordering, and native tooltips.

#[macro_use]
extern crate eu4_harmony_core_base;

pub(crate) mod bound_element;
mod native_gui;
pub mod responsive_ui;
pub mod tooltips;
mod truncated_text;
pub mod ui;
pub mod window_ordering;
pub mod windows;

use eu4_harmony_core_base::Result;
use eu4_harmony_core_native::{
    hooks::Call,
    layout::NativeObject,
    memory::Memory,
    objects::{
        gui::{classes, functions},
        GuiButton, GuiElement, GuiWindow, MainMenu, MainMenuFirstPage,
    },
    points::Point,
};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    OnceLock,
};

const BUTTON_DESTROY: usize = 0x10b5670;
/// Root window deleting destructor, reached from the GUI manager's sweep.
const WINDOW_DELETE: usize = 0x1546510;
const MENU_FRAME: usize = 0x10d2e80;

/// Sprite name for non-moveable framework window frames and extension windows
/// (all button states keep the panel's original colors).
pub(crate) const FIXED_BACKGROUND_SPRITE: &str = "GFX_eu4harmony_fixed_window_background";

/// Callback resolving a truncated single-line `CEditBox` tooltip against a lazy
/// reader for the native tooltip's existing main string (`None` aborts the
/// merge when reading the native string fails).
pub type EditBoxTooltip = fn(&Memory, usize, &mut dyn FnMut() -> Option<Vec<u8>>) -> Option<Vec<u8>>;

/// Callbacks wired by top-level `app` so `interface` never depends on
/// `lua`, `speed`, `text`, or `framework_ui`.
pub struct InterfaceHooks {
    pub mod_id: fn(usize) -> Option<String>,
    pub on_main_menu_frame: fn(usize, bool),
    pub pointer_over_framework_ui: fn() -> bool,
    pub edit_box_tooltip: EditBoxTooltip,
}

static HOOKS: OnceLock<InterfaceHooks> = OnceLock::new();

pub fn set_hooks(hooks: InterfaceHooks) {
    let _ = HOOKS.set(hooks);
}

/// Plans all host-window `.gui` splices for startup: mod interface fragments,
/// adapted button areas, and panel button strip entry buttons.
pub fn plan_ui(
    mods: &[eu4_harmony_core_base::mods::DiscoveredMod],
    include: impl Fn(usize) -> bool,
    plan: &mut eu4_harmony_core_native::splice::Plan,
) -> (Vec<String>, Vec<eu4_harmony_core_base::hosts::Host>) {
    let (notes, frames) = ui::splice_mod_fragments(mods, include, plan);
    windows::splice_entries(plan);
    responsive_ui::plan(plan);
    (notes, frames)
}

pub(crate) fn mod_id(extension: usize) -> Option<String> {
    HOOKS.get().and_then(|h| (h.mod_id)(extension))
}

pub(crate) fn in_game(m: &Memory) -> bool {
    eu4_harmony_core_world::context(m).is_ok()
}

pub(crate) fn modifiers_held() -> eu4_harmony_core_render::input::HeldModifiers {
    eu4_harmony_core_render::input::modifiers_held()
}

fn on_main_menu_frame(frontend: usize, show_corner: bool) {
    if let Some(h) = HOOKS.get() {
        (h.on_main_menu_frame)(frontend, show_corner);
    }
}

pub(crate) fn pointer_over_framework_ui() -> bool {
    HOOKS.get().is_some_and(|h| (h.pointer_over_framework_ui)())
}

pub(crate) fn edit_box_tooltip(m: &Memory, target: usize, existing: &mut dyn FnMut() -> Option<Vec<u8>>) -> Option<Vec<u8>> {
    HOOKS.get().and_then(|h| (h.edit_box_tooltip)(m, target, existing))
}

pub(crate) fn player_letters(m: &Memory) -> Option<String> {
    eu4_harmony_core_world::context(m).ok().map(|ctx| String::from_utf8_lossy(&ctx.player.letters()).into_owned())
}

pub(crate) fn resolve_shield_country(m: &Memory, named: Option<&str>) -> Result<Option<u64>> {
    let Ok(ctx) = eu4_harmony_core_world::context(m) else {
        return Ok(None);
    };
    let letters = match named {
        Some(s) => s.to_string(),
        None => String::from_utf8_lossy(&ctx.player.letters()).into_owned(),
    };
    let bytes: [u8; 3] = letters.as_bytes().try_into().map_err(|_| format!("{letters:?} is not a tag"))?;
    let tag = eu4_harmony_core_world::country_named(m, &ctx, eu4_harmony_remote::CountryTag(bytes)).map_err(|e| e.message)?;
    Ok(Some(tag.0))
}

/// Whether the main menu shows its first page ([`MainMenu::PAGE`];
/// `0x10daf60` switches pages).
fn main_menu_page(m: &Memory, menu: MainMenu) -> Result<bool> {
    if !menu.is_class(m, classes::MAIN_MENU)? {
        return Err("unexpected main menu object".into());
    }
    Ok(menu.page(m)? == MainMenu::FIRST_PAGE)
}

/// The native main-menu multiplayer button while page 0 is alive, kept disabled
/// because Harmony currently supports single player only.
static MULTIPLAYER_BUTTON: AtomicUsize = AtomicUsize::new(0);

/// Tooltip text for the disabled main-menu multiplayer button when hovered.
/// Rendered by EU4's native `ToolTip_Font`, so it follows the startup session
/// language (`lang::player()`) whose font pages are loaded rather than `lang::ui()`.
pub(crate) fn multiplayer_tooltip(target: usize) -> Option<Vec<u8>> {
    if target == 0 || MULTIPLAYER_BUTTON.load(Ordering::Relaxed) != target {
        return None;
    }
    let words = eu4_harmony_core_base::loc::framework(eu4_harmony_core_base::lang::player(), "EU4HARMONY_MULTIPLAYER_UNSUPPORTED", &[]);
    Some(eu4_harmony_core_native::game_text::from_str(&words))
}

/// Finds `multi_player_button` inside page 0's `mainmenu_panel_bottom` and
/// disables it so the game's per-frame Steam/dialog refresh (`0x10eff90`,
/// `0x10f0860`) cannot re-enable it.
fn disable_multiplayer_button(m: &Memory, menu: MainMenu) -> Result<()> {
    if menu.pages(m)? == 0 {
        return Err("main menu has no pages array".into());
    }
    let page0 = MainMenuFirstPage::from_addr(menu.page_interface(m, MainMenu::FIRST_PAGE)?).ok_or("unexpected main menu first page object")?;
    if !page0.is_class(m, classes::MAIN_MENU_FIRST_PAGE)? {
        return Err("unexpected main menu first page object".into());
    }
    let mainmenu = page0.window(m)?.ok_or("unexpected main menu root window")?;
    if !mainmenu.is_class(m, classes::WINDOW)? {
        return Err("unexpected main menu root window".into());
    }
    let entries = mainmenu.subwindows().read(m, eu4_harmony_core_native::containers::MOST).map_err(|_| "unexpected main menu subwindows vector")?;
    let mut panel: Option<GuiWindow> = None;
    for entry in entries.into_iter().take(64) {
        if entry.name().read(m).is_ok_and(|name| name == b"mainmenu_panel_bottom") {
            panel = entry.window(m)?;
            break;
        }
    }
    let Some(panel) = panel else {
        return Err("mainmenu_panel_bottom subwindow not found".into());
    };
    if !panel.is_class(m, classes::WINDOW)? {
        return Err("mainmenu_panel_bottom subwindow not found".into());
    }
    let Some(button) = native_gui::lookup(m, panel, (GuiWindow::FIND_BUTTON, functions::FIND_BUTTON), "multi_player_button")? else {
        return Err("multi_player_button not found".into());
    };
    if !button.is_class(m, classes::BUTTON)? {
        return Err("multi_player_button not found".into());
    }
    if native_gui::element_name(m, button)? != b"multi_player_button" {
        return Err("multi_player_button lookup returned another element".into());
    }
    if button.vslot(m, GuiElement::ENABLE)? != m.at(native_gui::SET_ENABLED) {
        return Err("multi_player_button enable method changed".into());
    }
    native_gui::SET_ENABLED.call(m, [button.addr(), 0])?;
    MULTIPLAYER_BUTTON.store(button.addr(), Ordering::Relaxed);
    Ok(())
}

fn menu_after(call: &mut Call) {
    static PAGE_ERROR_LOGGED: AtomicBool = AtomicBool::new(false);
    static MP_ERROR_LOGGED: AtomicBool = AtomicBool::new(false);
    let m = call.memory();
    if call.faulted() || eu4_harmony_core_base::thread_id() != eu4_harmony_core_base::main_thread() {
        return;
    }
    let menu = MainMenu::from_addr(call.arg(0));
    let show_corner = match menu.ok_or_else(|| "unexpected main menu object".to_string()).and_then(|menu| main_menu_page(&m, menu)) {
        Ok(page) => page,
        // The corner button then shows on every page of the main menu.
        Err(e) => {
            if !PAGE_ERROR_LOGGED.swap(true, Ordering::Relaxed) {
                log!("ui: main menu page unknown: {e}");
            }
            true
        }
    };
    if show_corner {
        if let Err(e) = menu.ok_or_else(|| "unexpected main menu object".to_string()).and_then(|menu| disable_multiplayer_button(&m, menu)) {
            if !MP_ERROR_LOGGED.swap(true, Ordering::Relaxed) {
                log!("ui: could not disable multiplayer button: {e}");
            }
        }
    }
    on_main_menu_frame(call.arg(0), show_corner);
}

fn button_destroy(call: &mut Call) {
    let Some(button) = GuiButton::from_addr(call.arg(0)) else {
        return;
    };
    let _ = MULTIPLAYER_BUTTON.compare_exchange(button.addr(), 0, Ordering::Relaxed, Ordering::Relaxed);
    native_gui::drop_taking_right(button);
    ui::button_gone(call.memory(), button);
}

/// Every teardown path of a root window passes here first (notice-window.md §3).
fn window_kill(call: &mut Call) {
    if let Some(window) = GuiWindow::from_addr(call.arg(0)) {
        window_teardown(call.memory(), window);
    }
}

/// Backstop for a root freed without passing the kill hook.
fn window_delete(call: &mut Call) {
    if let Some(window) = GuiWindow::from_addr(call.arg(0)) {
        window_teardown(call.memory(), window);
    }
}

fn window_teardown(m: Memory, window: GuiWindow) {
    window_ordering::retire(window);
    ui::window_gone(m, window);
    windows::killed(&m, window);
}

pub fn points() -> Vec<Point> {
    let mut all = native_gui::points();
    all.extend([
        Point::observe(BUTTON_DESTROY, "48 89 5c 24 08 57 48 83 ec 20 8b da 48 8b f9 e8", "button destructor", 2, Some(button_destroy), None),
        Point::observe(
            native_gui::WINDOW_KILL,
            "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57 48 83 ec 20 c6 81 f4 00 00 00 01",
            "window kill",
            1,
            Some(window_kill),
            None,
        ),
        Point::observe(
            WINDOW_DELETE,
            "48 89 5c 24 08 57 48 83 ec 20 8b da 48 8b f9 e8 0c 02 00 00 f6 c3 01 74 0d ba 80 0a 00 00",
            "window destructor",
            2,
            Some(window_delete),
            None,
        ),
        Point::observe(MENU_FRAME, "48 8b c4 48 89 58 10 55 56 57 41 54 41 55 41 56", "main menu frame", 2, None, Some(menu_after)),
        Point::keep(0x10db037usize, "41 8b 8e 00 09 00 00 49 8b 86 e8 08 00 00 48 8b 0c c8 48 8b 01 ff 50 18 41 89 be 00 09 00 00", "main menu page switch")
            .uses(&[MainMenu::PAGE]),
    ]);
    all.extend(ui::points());
    all.extend(windows::points());
    all.extend(window_ordering::points());
    all.extend(tooltips::points());
    all.extend(truncated_text::points());
    all
}

#[cfg(test)]
mod tests {
    #[cfg(not(miri))]
    fn declared_for_tests() -> Vec<super::Point> {
        let mut all = super::points();
        all.extend(eu4_harmony_core_render::points());
        all.extend(eu4_harmony_core_world::points());
        all.extend(eu4_harmony_core_native::game_string::points());
        all.extend(eu4_harmony_core_native::objects::points());
        all
    }

    #[cfg(not(miri))]
    extern "C" fn register_test_points_provider() {
        eu4_harmony_core_native::points::set_fallback_declared(declared_for_tests);
    }

    #[cfg(not(miri))]
    #[used]
    #[unsafe(link_section = ".CRT$XCU")]
    static REGISTER_TEST_POINTS: extern "C" fn() = register_test_points_provider;
}
