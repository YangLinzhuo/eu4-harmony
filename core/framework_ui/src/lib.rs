//! The framework UI (GLOSSARY, ADR framework-draws-its-own-ui): windows the
//! framework draws itself on top of the game's picture, with widgets of its
//! own: the notice window, the settings window, the restart prompt and the mods
//! window, and in the main menu and the in-game menu the corner bar that opens
//! them.
//!
//! [`frame`] runs once a frame on the main thread or the drawing thread, just
//! before the game presents (`hook`); the window procedure ([`input`]) hands
//! it the mouse and keyboard on the window's thread. The two share it under a
//! lock.
#[macro_use]
extern crate eu4_harmony_core_base;

mod d3d9;
pub mod fonts_page;
mod modal_stack;
pub mod mods_window;
pub mod peer_loaders;
mod settings_session;
pub mod software;
pub mod text;
pub mod update_notes;
pub mod widgets;

use eu4_harmony_core_base::settings::{self, Page, Settings};
use eu4_harmony_core_base::troubleshooting::local_dumps;
use eu4_harmony_core_base::{lang, loc};
use eu4_harmony_core_fonts::system_font::SystemFonts;
use eu4_harmony_core_render::window_input as input;
use eu4_harmony_loc::Language;
use fonts_page::{FontSystem, FontsPage};
use modal_stack::{Modal, ModalKind, ModalStack};
use settings_session::{
    DumpAction, DumpStatus, OpenSettings, SettingsSession, SettingsSnapshot, SettingsWords, ADV_PEER_LOADER_SWITCH, CANCEL, DISABLE_DUMPS, ENABLE_DUMPS,
    ISSUES, OPEN_ISSUES, OPEN_LOGS, RESET_PAGE, SAVE, TROUBLESHOOTING, VIEW_UPDATE_NOTES,
};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use widgets::{Action, ButtonStyle, Command, Measure, Rect, RowButton, Widget, Window};

/// Callbacks wired once by `app` so `framework_ui` never depends on `session`.
pub struct FrameworkUiHooks {
    pub request_restart: fn() -> Result<(), String>,
    pub switch_peer_loader: fn(&eu4_harmony_folders::peer_loaders::PeerLoader) -> Result<(), String>,
}

static HOOKS: OnceLock<FrameworkUiHooks> = OnceLock::new();

pub fn set_hooks(hooks: FrameworkUiHooks) {
    let _ = HOOKS.set(hooks);
}

fn words_with(key: &str, args: &[(&str, &str)]) -> String {
    loc::framework(lang::ui(), key, args)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CornerContext {
    None,
    MainMenu,
    InGameMenu,
}

/// Host seam for the framework UI shell: real game globals in production and
/// an in-process fake in unit tests.
trait UiHost {
    type Fonts: FontSystem;
    fn ui_language(&self) -> Language;
    fn install_channel(&self) -> eu4_harmony_folders::InstallChannel;
    fn build_commit(&self) -> Option<&'static str>;
    fn words(&self, key: &str, args: &[(&str, &str)]) -> String;
    fn words_in(&self, language: Language, key: &str, args: &[(&str, &str)]) -> String;
    fn mod_text(&self, id: &str, key: &str) -> Option<String>;
    fn current_settings(&self) -> Settings;
    fn next_settings(&self) -> Settings;
    fn save_settings(&mut self, settings: Settings, in_game: bool) -> Result<(), String>;
    fn display_refresh_rate(&self) -> u32;
    fn font_system(&self) -> Self::Fonts;
    fn mod_cards(&self) -> &[mods_window::Card];
    fn notice_current(&self) -> Option<eu4_harmony_core_base::notice::Showing>;
    fn post_notice(&mut self, key: &'static str, repeat: eu4_harmony_core_base::notice::Repeat, message: eu4_harmony_core_base::notice::Message);
    fn dismiss_notice(&mut self);
    fn troubleshooting_state(&self) -> eu4_harmony_core_base::troubleshooting::State;
    fn start_troubleshooting(&mut self);
    fn dumps_status(&self) -> std::io::Result<local_dumps::Configuration>;
    fn start_enable_dumps(&mut self) -> std::io::Result<()>;
    fn start_disable_dumps(&mut self) -> std::io::Result<()>;
    fn poll_dump_op(&mut self) -> Option<(DumpAction, std::io::Result<()>)>;
    fn dump_pending(&self) -> Option<DumpAction>;
    fn open_url(&mut self, url: &str) -> Result<(), String>;
    fn open_logs_folder(&mut self) -> Result<(), String>;
    fn request_restart(&mut self) -> Result<(), String>;
    fn update_notes_for(&self, language: Language, since: Option<&str>) -> Vec<crate::update_notes::VersionNotes>;
    fn has_update_notes(&self) -> bool {
        !self.update_notes_for(Language::English, None).is_empty()
    }
    fn update_notes_auto_show(&self) -> bool;
    fn set_update_notes_auto_show(&mut self, enabled: bool) -> Result<(), String>;
    fn take_pending_update_notes(&mut self) -> Option<crate::update_notes::PendingUpdateNotes>;
    fn peer_loaders(&self) -> Vec<eu4_harmony_folders::peer_loaders::PeerLoader>;
    fn take_pending_peer_loader_prompt(&mut self) -> Option<crate::peer_loaders::PendingPrompt>;
    fn dismiss_peer_loaders(&mut self, ids: &[String]) -> Result<(), String>;
    fn switch_peer_loader(&mut self, peer: &eu4_harmony_folders::peer_loaders::PeerLoader) -> Result<(), String>;
}

struct LiveHost {
    dump_request: Option<(DumpAction, std::thread::JoinHandle<std::io::Result<()>>)>,
}

impl LiveHost {
    fn new() -> Self {
        Self { dump_request: None }
    }
}

fn wide_nul(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn open_url_in_browser(url: &str) -> Result<(), String> {
    let url = url.to_string();
    std::thread::Builder::new()
        .name("harmony-open-url".into())
        .spawn(move || {
            use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
            use windows_sys::Win32::UI::Shell::ShellExecuteW;
            use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
            let verb = wide_nul("open");
            let target = wide_nul(&url);
            let com = unsafe { CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) };
            let result =
                unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), target.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) } as isize;
            if com >= 0 {
                unsafe { CoUninitialize() };
            }
            if result <= 32 {
                log!("framework UI: failed to open {url}: ShellExecuteW returned {result}");
            }
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
}

impl UiHost for LiveHost {
    type Fonts = Option<SystemFonts>;

    fn ui_language(&self) -> Language {
        lang::ui()
    }

    fn install_channel(&self) -> eu4_harmony_folders::InstallChannel {
        eu4_harmony_core_base::paths::install_channel()
    }

    fn build_commit(&self) -> Option<&'static str> {
        eu4_harmony_core_base::paths::build_commit()
    }

    fn words(&self, key: &str, args: &[(&str, &str)]) -> String {
        words_with(key, args)
    }

    fn words_in(&self, language: Language, key: &str, args: &[(&str, &str)]) -> String {
        loc::framework(language, key, args)
    }

    fn mod_text(&self, id: &str, key: &str) -> Option<String> {
        loc::mod_text_in(lang::ui(), id, key)
    }

    fn current_settings(&self) -> Settings {
        settings::current()
    }

    fn next_settings(&self) -> Settings {
        settings::next()
    }

    fn save_settings(&mut self, chosen: Settings, in_game: bool) -> Result<(), String> {
        settings::save(chosen, in_game)
    }

    fn display_refresh_rate(&self) -> u32 {
        eu4_harmony_core_render::d3d9::display_refresh_rate()
    }

    fn font_system(&self) -> Self::Fonts {
        match SystemFonts::new() {
            Ok(fonts) => Some(fonts),
            Err(e) => {
                log!("framework UI: DirectWrite font system unavailable for settings: {e}");
                None
            }
        }
    }

    fn mod_cards(&self) -> &[mods_window::Card] {
        mods_window::cards()
    }

    fn notice_current(&self) -> Option<eu4_harmony_core_base::notice::Showing> {
        eu4_harmony_core_base::notice::current()
    }

    fn post_notice(&mut self, key: &'static str, repeat: eu4_harmony_core_base::notice::Repeat, message: eu4_harmony_core_base::notice::Message) {
        eu4_harmony_core_base::notice::post(key, repeat, message);
    }

    fn dismiss_notice(&mut self) {
        eu4_harmony_core_base::notice::dismiss();
    }

    fn troubleshooting_state(&self) -> eu4_harmony_core_base::troubleshooting::State {
        eu4_harmony_core_base::troubleshooting::state()
    }

    fn start_troubleshooting(&mut self) {
        eu4_harmony_core_base::troubleshooting::start();
    }

    fn dumps_status(&self) -> std::io::Result<local_dumps::Configuration> {
        local_dumps::status()
    }

    fn start_enable_dumps(&mut self) -> std::io::Result<()> {
        let request = std::thread::Builder::new().name("harmony Windows dump setup".into()).spawn(|| local_dumps::enable().map(|_| ()))?;
        self.dump_request = Some((DumpAction::Enable, request));
        Ok(())
    }

    fn start_disable_dumps(&mut self) -> std::io::Result<()> {
        let request = std::thread::Builder::new().name("harmony Windows dump cleanup".into()).spawn(|| local_dumps::disable().map(|_| ()))?;
        self.dump_request = Some((DumpAction::Disable, request));
        Ok(())
    }

    fn poll_dump_op(&mut self) -> Option<(DumpAction, std::io::Result<()>)> {
        if !self.dump_request.as_ref().is_some_and(|(_, request)| request.is_finished()) {
            return None;
        }
        let (action, request) = self.dump_request.take().expect("finished request");
        let outcome = request.join().unwrap_or_else(|_| Err(std::io::Error::other("dump worker thread stopped")));
        Some((action, outcome))
    }

    fn dump_pending(&self) -> Option<DumpAction> {
        self.dump_request.as_ref().map(|(action, _)| *action)
    }

    fn open_url(&mut self, url: &str) -> Result<(), String> {
        open_url_in_browser(url)
    }

    fn open_logs_folder(&mut self) -> Result<(), String> {
        let game = eu4_harmony_core_base::game_dir().ok_or("the game folder is not known")?;
        let user = eu4_harmony_core_base::paths::user_dir(game)?;
        let logs = eu4_harmony_folders::UserFolder::new(user).logs();
        let _ = std::fs::create_dir_all(&logs);
        open_url_in_browser(&logs.to_string_lossy())
    }

    fn request_restart(&mut self) -> Result<(), String> {
        HOOKS.get().map_or_else(|| Err("restart is unavailable".into()), |h| (h.request_restart)())
    }

    fn update_notes_for(&self, language: Language, since: Option<&str>) -> Vec<crate::update_notes::VersionNotes> {
        crate::update_notes::notes_for(language, since)
    }

    fn has_update_notes(&self) -> bool {
        crate::update_notes::has_current_notes()
    }

    fn update_notes_auto_show(&self) -> bool {
        crate::update_notes::auto_show()
    }

    fn set_update_notes_auto_show(&mut self, enabled: bool) -> Result<(), String> {
        crate::update_notes::set_auto_show(enabled)
    }

    fn take_pending_update_notes(&mut self) -> Option<crate::update_notes::PendingUpdateNotes> {
        crate::update_notes::take_pending_auto_show()
    }

    fn peer_loaders(&self) -> Vec<eu4_harmony_folders::peer_loaders::PeerLoader> {
        crate::peer_loaders::discovered()
    }

    fn take_pending_peer_loader_prompt(&mut self) -> Option<crate::peer_loaders::PendingPrompt> {
        crate::peer_loaders::take_pending_prompt()
    }

    fn dismiss_peer_loaders(&mut self, ids: &[String]) -> Result<(), String> {
        crate::peer_loaders::dismiss(ids)
    }

    fn switch_peer_loader(&mut self, peer: &eu4_harmony_folders::peer_loaders::PeerLoader) -> Result<(), String> {
        HOOKS.get().map_or_else(|| Err("loader switching is unavailable".into()), |h| (h.switch_peer_loader)(peer))
    }
}

/// Self-contained framework UI shell: owns screen/scale/mouse, menu
/// freshness, the ordered modal stack, notice retention, and unified stacking
/// for drawing, input, tooltips, and debug inspection.
struct Shell<H: UiHost> {
    host: H,
    /// The screen and the mouse in GUI units, `scale` pixels each.
    screen: (f32, f32),
    mouse: (f32, f32),
    scale: f32,
    frame: u64,
    main_menu_frame: Option<u64>,
    in_game_menu: bool,
    /// The notice on screen, by its number.
    notice: Option<(u64, Window)>,
    modals: ModalStack<H::Fonts>,
    last_dump_outcome: Option<DumpStatus>,
}

struct FrameworkUi {
    font: text::UiFont,
    backend: d3d9::Backend,
    shell: Shell<LiveHost>,
}

// Its Direct3D objects are used only on the main thread; DirectWrite, which
// the window's thread reaches through the font, is free-threaded.
unsafe impl Send for FrameworkUi {}

static UI: Mutex<Option<FrameworkUi>> = Mutex::new(None);
static FAILED: AtomicBool = AtomicBool::new(false);
static FRAME: AtomicU64 = AtomicU64::new(0);
static MAIN_MENU_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
static MODAL: AtomicBool = AtomicBool::new(false);
/// Lock-free mirror of whether `Event::Move` must run interactively under `UI`
/// (a modal window or draggable notice is currently open). When false, bare
/// `WM_MOUSEMOVE` messages record their latest client coordinates atomically
/// without locking `UI` or cloning `Settings`.
static INTERACTIVE_MOVE: AtomicBool = AtomicBool::new(false);
static PENDING_MOUSE_DIRTY: AtomicBool = AtomicBool::new(false);
static PENDING_MOUSE_XY: AtomicU64 = AtomicU64::new(0);

#[inline]
fn pack_f32_pair(x: f32, y: f32) -> u64 {
    u64::from(x.to_bits()) | (u64::from(y.to_bits()) << 32)
}

#[inline]
fn unpack_f32_pair(packed: u64) -> (f32, f32) {
    (f32::from_bits(packed as u32), f32::from_bits((packed >> 32) as u32))
}

#[inline]
fn record_pending_mouse(x: f32, y: f32) {
    PENDING_MOUSE_XY.store(pack_f32_pair(x, y), Ordering::Relaxed);
    PENDING_MOUSE_DIRTY.store(true, Ordering::Release);
}

#[inline]
fn flush_pending_mouse<H: UiHost>(shell: &mut Shell<H>) {
    if PENDING_MOUSE_DIRTY.swap(false, Ordering::AcqRel) {
        let (x, y) = unpack_f32_pair(PENDING_MOUSE_XY.load(Ordering::Relaxed));
        shell.set_client_mouse(x, y);
    }
}

/// The main menu drew this frame; its corner card shows while it does.
pub fn main_menu_frame() {
    MAIN_MENU_FRAME.store(FRAME.load(Ordering::Relaxed), Ordering::Relaxed);
}

/// Whether a modal window (settings, mods, or restart confirmation) is open.
pub fn modal() -> bool {
    MODAL.load(Ordering::Relaxed)
}

/// What a corner bar item opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Opens {
    About,
    Mods,
    Settings,
}

/// One interactive target inside the compact Scheme A bottom-right corner card.
struct CornerItem {
    rect: Rect,
    /// Full semantic label (used by debug inspection and tests).
    #[cfg(any(feature = "dev", test))]
    label: String,
    /// Primary rendered line (brand header or action button label).
    primary: String,
    /// Optional secondary line under the brand header (codename and/or beta tag).
    subtitle: Option<String>,
    opens: Opens,
    is_brand: bool,
}

const CORNER_BRAND_SIZE: f32 = 15.5;
const CORNER_SUBTITLE_SIZE: f32 = 12.0;
const CORNER_ACTION_SIZE: f32 = 15.0;
const CORNER_BRAND_LEFT_INSET: f32 = 21.0;
const CORNER_MIN_WIDTH: f32 = 176.0;
const CORNER_MARGIN_RIGHT: f32 = 14.0;
const CORNER_MARGIN_BOTTOM: f32 = 10.0;

/// Formats a version badge with its optional localized city codename and beta
/// channel label (for example `v1.0.0 "Constantinople"` or
/// `v1.0.0「君士坦丁堡」内测版`).
fn format_version_badge(version: &str, codename: Option<&str>, channel: eu4_harmony_folders::InstallChannel, words_with: mods_window::Words) -> String {
    let base = format!("v{version}");
    let with_codename = match codename.filter(|c| !c.trim().is_empty()) {
        Some(name) => {
            let key = format!("EU4HARMONY_CODENAME_{}", name.trim().to_ascii_uppercase().replace([' ', '-'], "_"));
            let translated = words_with(&key, &[]);
            let shown = if translated == key { name.trim() } else { translated.as_str() };
            words_with("EU4HARMONY_VERSION_CODENAME_FORMAT", &[("VERSION", &base), ("CODENAME", shown)])
        }
        None => base,
    };
    if channel == eu4_harmony_folders::InstallChannel::Beta {
        format!("{with_codename} {}", words_with("EU4HARMONY_CHANNEL_BETA", &[]))
    } else {
        with_codename
    }
}

/// The active build's compact version badge for the corner bar (never includes
/// the build commit hash so the bar stays compact).
fn active_version_badge(channel: eu4_harmony_folders::InstallChannel, words_with: mods_window::Words) -> String {
    format_version_badge(env!("CARGO_PKG_VERSION"), eu4_harmony_folders::VERSION_CODENAME, channel, words_with)
}

/// Formats the About page version badge, appending the packaged short commit
/// hash when present so beta testers can report the exact build.
fn format_about_version_badge(
    version: &str,
    codename: Option<&str>,
    channel: eu4_harmony_folders::InstallChannel,
    commit: Option<&str>,
    words_with: mods_window::Words,
) -> String {
    let badge = format_version_badge(version, codename, channel, words_with);
    match commit.map(str::trim).filter(|s| !s.is_empty()) {
        Some(sha) => format!("{badge} ({sha})"),
        None => badge,
    }
}

/// The active build's version badge for the About page.
pub(crate) fn about_version_badge(channel: eu4_harmony_folders::InstallChannel, commit: Option<&str>, words_with: mods_window::Words) -> String {
    format_about_version_badge(env!("CARGO_PKG_VERSION"), eu4_harmony_folders::VERSION_CODENAME, channel, commit, words_with)
}

/// Formats the two lines shown in the compact corner card's brand header:
/// primary `Harmony vX.Y.Z` plus an optional secondary line carrying the
/// localized codename and/or beta label so the card stays narrow enough to fit
/// beside the main menu's `PersistentSocialButtons` at 1080p 1.0x.
fn corner_brand_lines(
    version: &str,
    codename: Option<&str>,
    channel: eu4_harmony_folders::InstallChannel,
    words_with: mods_window::Words,
) -> (String, Option<String>) {
    let primary = format!("Harmony v{version}");
    let quoted_codename = codename.map(str::trim).filter(|c| !c.is_empty()).map(|name| {
        let key = format!("EU4HARMONY_CODENAME_{}", name.to_ascii_uppercase().replace([' ', '-'], "_"));
        let translated = words_with(&key, &[]);
        let shown = if translated == key { name } else { translated.as_str() };
        let formatted = words_with("EU4HARMONY_VERSION_CODENAME_FORMAT", &[("VERSION", ""), ("CODENAME", shown)]);
        let trimmed = formatted.trim();
        if trimmed.is_empty() || trimmed == "EU4HARMONY_VERSION_CODENAME_FORMAT" {
            shown.to_string()
        } else {
            trimmed.to_string()
        }
    });
    let beta = (channel == eu4_harmony_folders::InstallChannel::Beta).then(|| words_with("EU4HARMONY_CHANNEL_BETA", &[]));
    let subtitle = match (quoted_codename, beta) {
        (Some(code), Some(beta)) => Some(format!("{code} {beta}")),
        (Some(code), None) => Some(code),
        (None, Some(beta)) => Some(beta),
        (None, None) => None,
    };
    (primary, subtitle)
}

/// The compact two-row corner card at the bottom right of the main menu and
/// in-game menu: brand/version header on top (`About`), `Mods | Settings` side
/// by side below. Narrow enough to sit beside the main menu's
/// `PersistentSocialButtons` at 1080p 1.0x.
fn corner(
    context: CornerContext,
    screen: (f32, f32),
    channel: eu4_harmony_folders::InstallChannel,
    measure: &dyn Measure,
    words_with: mods_window::Words,
) -> Vec<CornerItem> {
    if context == CornerContext::None {
        return Vec::new();
    }
    #[cfg(any(feature = "dev", test))]
    let full_brand = format!("Harmony {}", active_version_badge(channel, words_with));
    let (brand_primary, brand_subtitle) = corner_brand_lines(env!("CARGO_PKG_VERSION"), eu4_harmony_folders::VERSION_CODENAME, channel, words_with);
    let mods_label = words_with("EU4HARMONY_MODS_BUTTON", &[]);
    let settings_label = words_with("EU4HARMONY_SETTINGS_BUTTON", &[]);

    let brand_right_pad = 12.0;
    let brand_text_w =
        measure.width(&brand_primary, CORNER_BRAND_SIZE).max(brand_subtitle.as_deref().map_or(0.0, |sub| measure.width(sub, CORNER_SUBTITLE_SIZE)));
    let brand_min_w = (CORNER_BRAND_LEFT_INSET + brand_text_w + brand_right_pad).ceil();

    let action_pad_x = 11.0;
    let mods_min_w = (measure.width(&mods_label, CORNER_ACTION_SIZE) + 2.0 * action_pad_x).ceil();
    let settings_min_w = (measure.width(&settings_label, CORNER_ACTION_SIZE) + 2.0 * action_pad_x).ceil();

    let card_w = brand_min_w.max(mods_min_w + settings_min_w).max(CORNER_MIN_WIDTH).round();
    let half = (card_w / 2.0).round();
    let mods_w = if mods_min_w <= half && settings_min_w <= card_w - half {
        half
    } else {
        let extra = (card_w - mods_min_w - settings_min_w).max(0.0);
        (mods_min_w + extra * 0.5).round()
    };
    let settings_w = card_w - mods_w;

    let brand_h = if brand_subtitle.is_some() { 44.0 } else { 30.0 };
    let action_h = 32.0;
    let card_h = brand_h + action_h;

    let x = (screen.0 - CORNER_MARGIN_RIGHT - card_w).max(8.0).round();
    let y = (screen.1 - CORNER_MARGIN_BOTTOM - card_h).max(8.0).round();

    vec![
        CornerItem {
            rect: Rect { x, y, w: card_w, h: brand_h },
            #[cfg(any(feature = "dev", test))]
            label: full_brand,
            primary: brand_primary,
            subtitle: brand_subtitle,
            opens: Opens::About,
            is_brand: true,
        },
        CornerItem {
            rect: Rect { x, y: y + brand_h, w: mods_w, h: action_h },
            #[cfg(any(feature = "dev", test))]
            label: mods_label.clone(),
            primary: mods_label,
            subtitle: None,
            opens: Opens::Mods,
            is_brand: false,
        },
        CornerItem {
            rect: Rect { x: x + mods_w, y: y + brand_h, w: settings_w, h: action_h },
            #[cfg(any(feature = "dev", test))]
            label: settings_label.clone(),
            primary: settings_label,
            subtitle: None,
            opens: Opens::Settings,
            is_brand: false,
        },
    ]
}

/// Renders a Scheme A floating tooltip card near the cursor, flipping left or
/// upward to remain within `screen`.
fn draw_tooltip(out: &mut Vec<Command>, measure: &dyn Measure, screen: (f32, f32), mouse: (f32, f32), text: &str) {
    const TIP_SIZE: f32 = 14.5;
    const TIP_LINE: f32 = TIP_SIZE + 5.5;
    const PAD_X: f32 = 12.0;
    const PAD_Y: f32 = 9.0;
    const MAX_W: f32 = 340.0;
    const MARGIN: f32 = 8.0;

    let wrap_w = (MAX_W - 2.0 * PAD_X).min((screen.0 - 2.0 * MARGIN - 2.0 * PAD_X).max(60.0));
    let mut lines = Vec::new();
    for para in text.split('\n') {
        if para.is_empty() {
            lines.push(String::new());
        } else {
            lines.extend(measure.wrap(para, TIP_SIZE, wrap_w));
        }
    }
    if lines.is_empty() {
        return;
    }
    let widest = lines.iter().map(|line| measure.width(line, TIP_SIZE)).fold(0.0_f32, f32::max);
    let w = (widest + 2.0 * PAD_X).ceil();
    let h = (lines.len() as f32 * TIP_LINE - (TIP_LINE - TIP_SIZE) + 2.0 * PAD_Y).ceil();

    let mut x = mouse.0 + 14.0;
    if x + w > screen.0 - MARGIN {
        x = mouse.0 - w - 10.0;
    }
    x = x.clamp(MARGIN, (screen.0 - w - MARGIN).max(MARGIN)).round();

    let mut y = mouse.1 + 18.0;
    if y + h > screen.1 - MARGIN {
        y = mouse.1 - h - 10.0;
    }
    y = y.clamp(MARGIN, (screen.1 - h - MARGIN).max(MARGIN)).round();

    let rect = Rect { x, y, w, h };
    out.push(Command::RoundFill { rect: Rect { x: x + 1.0, y: y + 2.0, w, h }, color: 0x55000000, radius: 6.0 });
    out.push(Command::RoundFill { rect, color: widgets::LIST, radius: 5.0 });
    out.push(Command::RoundStroke { rect, color: widgets::BORDER_GOLD_SOFT, radius: 5.0, thickness: 1.0 });
    for (n, line) in lines.into_iter().enumerate() {
        out.push(Command::text(x + PAD_X, y + PAD_Y + n as f32 * TIP_LINE, line, TIP_SIZE, widgets::TEXT));
    }
}

const UPDATE_NOTES_WIDTH: f32 = 580.0;
pub const NOTICE_WIDTH: f32 = 460.0;

/// Interactive widget IDs on non-settings confirmation/update-notes modals.
const UPDATE_NOTES_AUTO_SHOW: &str = "auto_show_update_notes";
const UPDATE_NOTES_CLOSE: &str = "update_notes_close";
const RESTART_NOW: &str = "restart_now";
const RESTART_LATER: &str = "restart_later";
const DISCARD_CONFIRM: &str = "discard_confirm";
const DISCARD_CANCEL: &str = "discard_cancel";

/// Modal confirmation dialog shown after saving restart-required settings from
/// the main menu.
fn restart_prompt_window(words: &dyn Fn(&str) -> String) -> Window {
    let body = vec![Widget::Label(words("EU4HARMONY_RESTART_PROMPT_BODY"))];
    let footer = vec![Widget::ButtonRow(vec![
        RowButton { id: RESTART_LATER, label: words("EU4HARMONY_RESTART_LATER"), style: ButtonStyle::Normal, enabled: true, align_right: true },
        RowButton { id: RESTART_NOW, label: words("EU4HARMONY_RESTART_NOW"), style: ButtonStyle::Primary, enabled: true, align_right: true },
    ])];
    Window::new(words("EU4HARMONY_RESTART_PROMPT_TITLE"), body, 460.0).with_footer(footer)
}

/// Modal showing player-facing highlights for one or more recent Harmony
/// releases, shown once automatically after an update and re-openable from
/// Settings → About.
fn update_notes_window(
    entries: &[crate::update_notes::VersionNotes],
    auto_show: bool,
    channel: eu4_harmony_folders::InstallChannel,
    words_with: mods_window::Words,
) -> Window {
    let mut body = Vec::new();
    for (idx, entry) in entries.iter().enumerate() {
        if idx > 0 {
            body.push(Widget::Divider);
        }
        let version = if entry.version == env!("CARGO_PKG_VERSION") { active_version_badge(channel, words_with) } else { format!("v{}", entry.version) };
        body.push(Widget::ReleaseHeader { name: "Harmony".into(), version, summary: entry.notes.summary.clone() });
        for highlight in &entry.notes.highlights {
            body.push(Widget::Highlight { title: highlight.title.clone(), detail: highlight.detail.clone() });
        }
    }
    let footer = vec![
        Widget::Toggle { id: UPDATE_NOTES_AUTO_SHOW, label: words_with("EU4HARMONY_UPDATE_NOTES_AUTO_SHOW", &[]), on: auto_show },
        Widget::ButtonRow(vec![RowButton {
            id: UPDATE_NOTES_CLOSE,
            label: words_with("EU4HARMONY_UPDATE_NOTES_CLOSE", &[]),
            style: ButtonStyle::Primary,
            enabled: true,
            align_right: true,
        }]),
    ];
    Window::new(words_with("EU4HARMONY_UPDATE_NOTES_TITLE", &[]), body, UPDATE_NOTES_WIDTH).with_footer(footer)
}

/// Modal confirmation dialog shown when closing Settings with unsaved changes.
fn discard_prompt_window(words: &dyn Fn(&str) -> String) -> Window {
    let body = vec![Widget::Label(words("EU4HARMONY_DISCARD_PROMPT_BODY"))];
    let footer = vec![Widget::ButtonRow(vec![
        RowButton { id: DISCARD_CANCEL, label: words("EU4HARMONY_DISCARD_CANCEL"), style: ButtonStyle::Normal, enabled: true, align_right: true },
        RowButton { id: DISCARD_CONFIRM, label: words("EU4HARMONY_DISCARD_CONFIRM"), style: ButtonStyle::Danger, enabled: true, align_right: true },
    ])];
    Window::new(words("EU4HARMONY_DISCARD_PROMPT_TITLE"), body, 460.0).with_footer(footer)
}

/// Looks up framework wording in `language` when previewing a new language,
/// or in the host's current UI language otherwise.
fn host_words<H: UiHost>(host: &H, language: Option<Language>, key: &str, args: &[(&str, &str)]) -> String {
    match language {
        Some(language) => host.words_in(language, key, args),
        None => host.words(key, args),
    }
}

/// Builds a temporary [`SettingsWords`] adapter borrowing `host` so callers
/// can split-borrow `self.host` alongside `&mut self.modals`.
fn with_settings_words<H: UiHost, R>(host: &H, f: impl FnOnce(&SettingsWords<'_>) -> R) -> R {
    let words_with = |lang, key: &str, args: &[(&str, &str)]| host_words(host, lang, key, args);
    let words_in = |lang, key: &str| host.words_in(lang, key, &[]);
    let words = SettingsWords { words_with: &words_with, words_in: &words_in };
    f(&words)
}

impl<H: UiHost> Shell<H> {
    fn new(host: H) -> Self {
        Self {
            host,
            screen: (0.0, 0.0),
            mouse: (-1.0, -1.0),
            scale: 1.0,
            frame: 0,
            main_menu_frame: None,
            in_game_menu: false,
            notice: None,
            modals: ModalStack::default(),
            last_dump_outcome: None,
        }
    }

    fn modal(&self) -> bool {
        !self.modals.is_empty()
    }

    fn interactive_move(&self) -> bool {
        self.modal() || self.notice.is_some()
    }

    fn set_client_mouse(&mut self, x: f32, y: f32) {
        self.mouse = (x / self.scale, y / self.scale);
    }

    /// Single source of truth for the topmost modal window, shared by drawing,
    /// event dispatch, tooltip hit-testing, and debug inspection.
    fn active_modal(&self) -> Option<&Window> {
        self.modals.top_window()
    }

    fn in_main_menu(&self) -> bool {
        self.main_menu_frame.is_some_and(|menu| self.frame.saturating_sub(menu) <= 2)
    }

    fn corner_context(&self) -> CornerContext {
        if self.in_main_menu() {
            CornerContext::MainMenu
        } else if self.in_game_menu {
            CornerContext::InGameMenu
        } else {
            CornerContext::None
        }
    }

    fn sync_frame(&mut self, frame: u64, main_menu_frame: Option<u64>, in_game_menu: bool, pixels: (f32, f32), scale: f32) -> bool {
        self.frame = frame;
        self.main_menu_frame = main_menu_frame;
        self.in_game_menu = in_game_menu;
        self.scale = scale;
        let next_screen = (pixels.0 / scale, pixels.1 / scale);
        if next_screen != self.screen {
            self.screen = next_screen;
            if let Some((_, window)) = self.notice.as_mut() {
                window.set_screen(next_screen.0, next_screen.1);
            }
            self.modals.set_screen(next_screen.0, next_screen.1);
            return true;
        }
        false
    }

    fn clamp_open_windows(&mut self, measure: &dyn Measure) {
        if let Some((_, window)) = self.notice.as_mut() {
            window.clamp_to_screen(measure);
        }
        self.modals.clamp_to_screen(measure);
    }

    fn display_language(&self) -> Language {
        self.modals.settings().and_then(SettingsSession::preview_language).unwrap_or_else(|| self.host.ui_language())
    }

    fn open_settings(&mut self, measure: &dyn Measure) {
        self.open_settings_at(measure, None);
    }

    fn open_settings_at(&mut self, measure: &dyn Measure, initial_page: Option<Page>) {
        let in_game = self.corner_context() == CornerContext::InGameMenu;
        let next = self.host.next_settings();
        let current = self.host.current_settings();
        let fonts = FontsPage::new(self.host.font_system(), &next);
        let display_hz = self.host.display_refresh_rate();
        let dumps = if self.host.dump_pending().is_some() {
            DumpStatus::Pending
        } else if let Some(outcome) = self.last_dump_outcome.take() {
            outcome
        } else {
            DumpStatus::from_status(self.host.dumps_status())
        };
        let troubleshooting = self.host.troubleshooting_state();
        let has_update_notes = self.host.has_update_notes();
        let channel = self.host.install_channel();
        let build_commit = self.host.build_commit();
        let peer_loaders = self.host.peer_loaders();
        let snapshot = SettingsSnapshot { current: &current, troubleshooting: &troubleshooting, has_update_notes, channel, build_commit };
        let session = with_settings_words(&self.host, |words| {
            SettingsSession::open(
                OpenSettings { next, fonts, display_hz, dumps, peer_loaders, in_game, initial_page, screen: self.screen },
                &snapshot,
                words,
                measure,
            )
        });
        self.modals.push(Modal::Settings(Box::new(session)));
    }

    fn show_dump_status(&mut self, status: DumpStatus) {
        if let Some(settings) = self.modals.settings_mut() {
            with_settings_words(&self.host, |words| settings.set_dump_status(status, words));
        }
    }

    fn settings_chose(&mut self, measure: &dyn Measure, id: &str, index: usize) {
        let current = self.host.current_settings();
        let troubleshooting = self.host.troubleshooting_state();
        let has_update_notes = self.host.has_update_notes();
        let channel = self.host.install_channel();
        let build_commit = self.host.build_commit();
        let snapshot = SettingsSnapshot { current: &current, troubleshooting: &troubleshooting, has_update_notes, channel, build_commit };
        if let Some(settings) = self.modals.settings_mut() {
            with_settings_words(&self.host, |words| settings.chose(id, index, &snapshot, words, measure));
        }
    }

    fn settings_switched(&mut self, id: &str, on: bool) {
        let current = self.host.current_settings();
        if let Some(settings) = self.modals.settings_mut() {
            with_settings_words(&self.host, |words| settings.switched(id, on, &current, words));
        }
    }

    fn settings_slid(&mut self, id: &str, value: u32) {
        let current = self.host.current_settings();
        if let Some(settings) = self.modals.settings_mut() {
            with_settings_words(&self.host, |words| settings.slid(id, value, &current, words));
        }
    }

    fn reset_active_page(&mut self) {
        let current = self.host.current_settings();
        if let Some(settings) = self.modals.settings_mut() {
            with_settings_words(&self.host, |words| settings.reset_active_page(&current, words));
        }
    }

    fn settings_dirty(&self) -> bool {
        self.modals.settings().is_some_and(SettingsSession::is_dirty)
    }

    fn request_close_settings(&mut self, measure: &dyn Measure) {
        self.cancel_interactions();
        if self.settings_dirty() {
            let preview = self.modals.settings().and_then(SettingsSession::preview_language);
            let w = |key: &str| host_words(&self.host, preview, key, &[]);
            let mut prompt = discard_prompt_window(&w);
            prompt.center(measure, self.screen.0, self.screen.1);
            self.modals.push(Modal::DiscardPrompt(prompt));
        } else {
            self.close_settings();
        }
    }

    fn save_and_close_settings(&mut self, measure: &dyn Measure) {
        let Some((chosen, in_game)) = self.modals.settings().map(|s| (s.chosen(), s.in_game())) else { return };
        let needs_restart = !in_game && self.host.current_settings().waits_for_restart(&chosen);
        match self.host.save_settings(chosen.clone(), in_game) {
            Ok(()) => {
                log!("settings saved: {chosen:?}");
                self.modals.close_settings();
                if needs_restart {
                    let w = |key: &str| self.host.words(key, &[]);
                    let mut prompt = restart_prompt_window(&w);
                    prompt.center(measure, self.screen.0, self.screen.1);
                    self.modals.push(Modal::RestartPrompt(prompt));
                }
            }
            Err(e) => {
                log!("settings not saved: {e}");
                if let Some(settings) = self.modals.settings_mut() {
                    with_settings_words(&self.host, |words| settings.set_save_error(&e, words));
                }
            }
        }
    }

    fn close_settings(&mut self) {
        self.modals.close_settings();
    }

    fn open_mods(&mut self, measure: &dyn Measure) {
        let in_game = self.corner_context() == CornerContext::InGameMenu;
        let ww = |key: &str, args: &[(&str, &str)]| self.host.words(key, args);
        let mt = |id: &str, key: &str| self.host.mod_text(id, key);
        let mut window = mods_window::window(self.host.mod_cards(), &ww, &mt);
        window.center(measure, self.screen.0, self.screen.1);
        self.modals.push(Modal::Mods { window, in_game });
    }

    fn mod_chosen(&mut self, index: usize) {
        let ww = |key: &str, args: &[(&str, &str)]| self.host.words(key, args);
        let mt = |id: &str, key: &str| self.host.mod_text(id, key);
        let Some(card) = self.host.mod_cards().get(index) else { return };
        let body = mods_window::details(card, &ww, &mt);
        if let Some(window) = self.modals.mods_window_mut() {
            window.body = body;
            window.reset_body_scroll();
        }
    }

    fn close_mods(&mut self) {
        self.modals.remove(ModalKind::Mods);
    }

    fn open_update_notes(&mut self, measure: &dyn Measure, since: Option<&str>) {
        let in_game = self.corner_context() == CornerContext::InGameMenu;
        let preview = self.modals.settings().and_then(SettingsSession::preview_language);
        let language = preview.unwrap_or_else(|| self.host.ui_language());
        let entries = self.host.update_notes_for(language, since);
        if entries.is_empty() {
            return;
        }
        let auto_show = self.host.update_notes_auto_show();
        let channel = self.host.install_channel();
        let ww = |key: &str, args: &[(&str, &str)]| host_words(&self.host, preview, key, args);
        let mut window = update_notes_window(&entries, auto_show, channel, &ww);
        window.center(measure, self.screen.0, self.screen.1);
        self.modals.push(Modal::UpdateNotes { window, in_game });
    }

    fn close_update_notes(&mut self) {
        self.modals.remove(ModalKind::UpdateNotes);
    }

    fn open_peer_loader_prompt(&mut self, measure: &dyn Measure, pending: crate::peer_loaders::PendingPrompt) {
        if pending.peers.is_empty() {
            return;
        }
        let selected = pending.selected.min(pending.peers.len() - 1);
        let ww = |key: &str, args: &[(&str, &str)]| self.host.words(key, args);
        let mut window = crate::peer_loaders::prompt_window(&pending.peers, selected, &ww);
        window.center(measure, self.screen.0, self.screen.1);
        self.modals.push(Modal::PeerLoaderPrompt { window, peers: pending.peers, selected });
    }

    fn open_switch_loader_confirm(
        &mut self,
        measure: &dyn Measure,
        peer: eu4_harmony_folders::peer_loaders::PeerLoader,
        from_prompt: bool,
        error: Option<&str>,
    ) {
        self.cancel_interactions();
        let preview = (!from_prompt).then(|| self.modals.settings().and_then(SettingsSession::preview_language)).flatten();
        let ww = |key: &str, args: &[(&str, &str)]| host_words(&self.host, preview, key, args);
        let mut window = crate::peer_loaders::confirm_window(&peer, error, &ww);
        window.center(measure, self.screen.0, self.screen.1);
        self.modals.push(Modal::SwitchLoaderConfirm { window, peer, from_prompt });
    }

    fn dismiss_peer_loader_prompt(&mut self) {
        let ids: Vec<String> = self.modals.peer_loader_prompt_mut().map(|(peers, _)| peers.iter().map(|p| p.id.clone()).collect()).unwrap_or_default();
        self.modals.remove(ModalKind::PeerLoaderPrompt);
        if !ids.is_empty() {
            if let Err(e) = self.host.dismiss_peer_loaders(&ids) {
                log!("framework UI: failed to save dismissed peer loaders: {e}");
            }
        }
    }

    fn cancel_interactions(&mut self) {
        if let Some((_, window)) = self.notice.as_mut() {
            window.cancel_interaction();
        }
        self.modals.cancel_interactions();
    }

    /// Reconciles notices, in-game and main-menu modal lifetimes, async dump
    /// operations (even after Settings closed), and troubleshooting packing
    /// status once per frame.
    fn tick(&mut self, measure: &dyn Measure) {
        let left_main_menu = (self.main_menu_frame.is_some() || self.in_game_menu) && !self.in_main_menu();
        self.modals.evict_for_context(self.in_game_menu, left_main_menu);
        match (self.host.notice_current(), &mut self.notice) {
            (None, _) => self.notice = None,
            (Some(showing), Some((shown, window))) if *shown == showing.number => {
                window.title = showing.title;
                let same_body = matches!(window.body.as_slice(), [Widget::Label(text)] if *text == showing.text);
                if !same_body {
                    window.body = vec![Widget::Label(showing.text)];
                    window.clamp_to_screen(measure);
                }
            }
            (Some(showing), _) => {
                let mut window = Window::new(showing.title, vec![Widget::Label(showing.text)], NOTICE_WIDTH);
                window.center(measure, self.screen.0, self.screen.1);
                window.y = ((self.screen.1 * 0.6 - window.height(measure)) / 2.0).max(0.0).round();
                window.clamp_to_screen(measure);
                self.notice = Some((showing.number, window));
            }
        }
        if self.in_main_menu() && !self.modal() && self.notice.is_none() {
            if let Some(pending) = self.host.take_pending_update_notes() {
                self.open_update_notes(measure, pending.previous_seen.as_deref());
            } else if let Some(pending) = self.host.take_pending_peer_loader_prompt() {
                self.open_peer_loader_prompt(measure, pending);
            }
        }
        if let Some((action, result)) = self.host.poll_dump_op() {
            if let Err(ref e) = result {
                log!("Windows dump {action:?}: {e}");
            }
            let status = DumpStatus::from_op(action, result);
            if self.modals.settings().is_some() {
                self.show_dump_status(status);
            } else {
                self.last_dump_outcome = Some(status);
            }
        }
        if self.modals.settings().is_some() {
            let state = self.host.troubleshooting_state();
            if let Some(settings) = self.modals.settings_mut() {
                with_settings_words(&self.host, |words| settings.set_troubleshooting(&state, words));
            }
        }
    }

    fn event(&mut self, measure: &dyn Measure, event: input::Event) -> bool {
        use input::Event::*;
        let s = self.scale;
        let event = match event {
            Move(x, y) => Move(x / s, y / s),
            Down(x, y) => Down(x / s, y / s),
            Up(x, y) => Up(x / s, y / s),
            other => other,
        };
        if let Move(x, y) | Down(x, y) | Up(x, y) = event {
            self.mouse = (x, y);
        }
        if matches!(event, FocusLost) {
            self.cancel_interactions();
            return false;
        }
        if let Some(kind) = self.modals.top_kind() {
            let action = self.modals.top_window_mut().and_then(|w| Self::modal_event(w, measure, event));
            match kind {
                ModalKind::RestartPrompt => match action {
                    Some(Action::Pressed(RESTART_NOW)) => {
                        self.modals.remove(ModalKind::RestartPrompt);
                        if let Err(e) = self.host.request_restart() {
                            log!("framework UI: restart request failed: {e}");
                            self.host.post_notice(
                                "restart failed",
                                eu4_harmony_core_base::notice::Repeat::Always,
                                eu4_harmony_core_base::notice::Message::new("EU4HARMONY_RESTART_FAILED"),
                            );
                        }
                    }
                    Some(Action::Pressed(RESTART_LATER)) | Some(Action::Closed) => self.modals.remove(ModalKind::RestartPrompt),
                    _ => {}
                },
                ModalKind::DiscardPrompt => match action {
                    Some(Action::Pressed(DISCARD_CONFIRM)) => self.close_settings(),
                    Some(Action::Pressed(DISCARD_CANCEL)) | Some(Action::Closed) => self.modals.remove(ModalKind::DiscardPrompt),
                    _ => {}
                },
                ModalKind::UpdateNotes => match action {
                    Some(Action::Switched(UPDATE_NOTES_AUTO_SHOW, on)) => {
                        if let Err(e) = self.host.set_update_notes_auto_show(on) {
                            log!("framework UI: failed to save auto_show_update_notes: {e}");
                        }
                    }
                    Some(Action::Pressed(UPDATE_NOTES_CLOSE)) | Some(Action::Closed) => self.close_update_notes(),
                    _ => {}
                },
                ModalKind::PeerLoaderPrompt => match action {
                    Some(Action::Chose(crate::peer_loaders::PROMPT_SELECT, index)) => {
                        if let Some((peers, selected)) = self.modals.peer_loader_prompt_mut() {
                            if index < peers.len() {
                                *selected = index;
                            }
                        }
                    }
                    Some(Action::Pressed(crate::peer_loaders::PROMPT_SWITCH)) => {
                        let chosen = self.modals.peer_loader_prompt_mut().and_then(|(peers, selected)| peers.get(*selected).cloned());
                        if let Some(peer) = chosen {
                            self.open_switch_loader_confirm(measure, peer, true, None);
                        }
                    }
                    Some(Action::Pressed(crate::peer_loaders::PROMPT_STAY)) | Some(Action::Closed) => self.dismiss_peer_loader_prompt(),
                    _ => {}
                },
                ModalKind::SwitchLoaderConfirm => match action {
                    Some(Action::Pressed(crate::peer_loaders::CONFIRM_SWITCH)) => {
                        let pending = self.modals.switch_loader_confirm().map(|(peer, from_prompt)| (peer.clone(), from_prompt));
                        if let Some((peer, from_prompt)) = pending {
                            match self.host.switch_peer_loader(&peer) {
                                Ok(()) => {
                                    self.modals.remove(ModalKind::SwitchLoaderConfirm);
                                    if from_prompt {
                                        self.modals.remove(ModalKind::PeerLoaderPrompt);
                                    } else {
                                        self.close_settings();
                                    }
                                }
                                Err(e) => {
                                    log!("framework UI: failed to switch to peer loader {}: {e}", peer.product_name);
                                    self.open_switch_loader_confirm(measure, peer, from_prompt, Some(&e));
                                }
                            }
                        }
                    }
                    Some(Action::Pressed(crate::peer_loaders::CONFIRM_CANCEL)) | Some(Action::Closed) => {
                        self.modals.remove(ModalKind::SwitchLoaderConfirm);
                    }
                    _ => {}
                },
                ModalKind::Mods => match action {
                    Some(Action::Chose("mods", index)) => self.mod_chosen(index),
                    Some(Action::Closed) => self.close_mods(),
                    _ => {}
                },
                ModalKind::Settings => match action {
                    Some(Action::Chose(id, index)) => self.settings_chose(measure, id, index),
                    Some(Action::Switched(id, on)) => self.settings_switched(id, on),
                    Some(Action::Slid(id, value)) => self.settings_slid(id, value),
                    Some(Action::Pressed(SAVE)) => self.save_and_close_settings(measure),
                    Some(Action::Pressed(RESET_PAGE)) => self.reset_active_page(),
                    Some(Action::Pressed(OPEN_ISSUES)) => {
                        if let Err(e) = self.host.open_url(ISSUES) {
                            log!("framework UI: failed to open {ISSUES}: {e}");
                        }
                    }
                    Some(Action::Pressed(VIEW_UPDATE_NOTES)) => self.open_update_notes(measure, None),
                    Some(Action::Pressed(OPEN_LOGS)) => {
                        if let Err(e) = self.host.open_logs_folder() {
                            log!("framework UI: failed to open log folder: {e}");
                        }
                    }
                    Some(Action::Pressed(ENABLE_DUMPS)) => {
                        if self.host.dump_pending().is_none() {
                            let status = match self.host.start_enable_dumps() {
                                Ok(()) => DumpStatus::Pending,
                                Err(e) => DumpStatus::Failed(DumpAction::Enable, e.to_string()),
                            };
                            self.show_dump_status(status);
                        }
                    }
                    Some(Action::Pressed(DISABLE_DUMPS)) => {
                        if self.host.dump_pending().is_none() {
                            let status = match self.host.start_disable_dumps() {
                                Ok(()) => DumpStatus::Pending,
                                Err(e) => DumpStatus::Failed(DumpAction::Disable, e.to_string()),
                            };
                            self.show_dump_status(status);
                        }
                    }
                    Some(Action::Pressed(TROUBLESHOOTING)) => {
                        self.host.start_troubleshooting();
                        let state = self.host.troubleshooting_state();
                        if let Some(settings) = self.modals.settings_mut() {
                            with_settings_words(&self.host, |words| settings.set_troubleshooting(&state, words));
                        }
                    }
                    Some(Action::Pressed(ADV_PEER_LOADER_SWITCH)) => {
                        let chosen = self.modals.settings().filter(|s| !s.in_game()).and_then(|s| s.selected_peer_loader().cloned());
                        if let Some(peer) = chosen {
                            self.open_switch_loader_confirm(measure, peer, false, None);
                        }
                    }
                    Some(Action::Pressed(CANCEL)) | Some(Action::Pressed(_)) | Some(Action::Closed) => self.request_close_settings(measure),
                    None => {}
                },
            }
            return true;
        }
        if let Some((_, w)) = self.notice.as_mut() {
            match event {
                Move(x, y) => {
                    let dragging = w.is_dragging();
                    let _ = w.mouse_move(x, y);
                    if dragging {
                        return true;
                    }
                }
                Up(..) => {
                    let dragging = w.is_dragging();
                    w.mouse_up();
                    if dragging {
                        return true;
                    }
                }
                Down(x, y) if w.covers(measure, x, y) => {
                    if w.mouse_down(measure, x, y) == Some(Action::Closed) {
                        self.host.dismiss_notice();
                        self.notice = None;
                    }
                    return true;
                }
                _ => {}
            }
        }
        if let Down(x, y) = event {
            let w = |key: &str, args: &[(&str, &str)]| self.host.words(key, args);
            let ctx = self.corner_context();
            let hit = corner(ctx, self.screen, self.host.install_channel(), measure, &w).into_iter().find(|item| item.rect.contains(x, y));
            match hit.map(|item| item.opens) {
                Some(Opens::About) => self.open_settings_at(measure, Some(Page::About)),
                Some(Opens::Settings) => self.open_settings(measure),
                Some(Opens::Mods) => self.open_mods(measure),
                None => return false,
            }
            return true;
        }
        false
    }

    /// What the player did in a modal window `w`, which takes every event.
    fn modal_event(w: &mut Window, measure: &dyn Measure, event: input::Event) -> Option<Action> {
        use input::Event::*;
        match event {
            Move(x, y) => w.mouse_move(x, y),
            Up(..) => {
                w.mouse_up();
                None
            }
            Down(x, y) if w.covers(measure, x, y) => w.mouse_down(measure, x, y),
            Down(..) => None,
            Wheel(notches) => w.wheel(measure, notches),
            Escape => Some(Action::Closed),
            FocusLost => {
                w.cancel_interaction();
                None
            }
        }
    }

    fn commands(&self, measure: &dyn Measure) -> Vec<Command> {
        let mut out = Vec::new();
        let ctx = self.corner_context();
        if ctx != CornerContext::None && !self.modal() {
            let w = |key: &str, args: &[(&str, &str)]| self.host.words(key, args);
            let items = corner(ctx, self.screen, self.host.install_channel(), measure, &w);
            if let (Some(brand), Some(mods), Some(settings)) = (items.first(), items.get(1), items.get(2)) {
                let card = Rect { x: brand.rect.x, y: brand.rect.y, w: brand.rect.w, h: brand.rect.h + mods.rect.h };
                out.push(Command::RoundFill { rect: card, color: widgets::BACKGROUND, radius: 6.0 });
                for item in &items {
                    let r = item.rect;
                    if r.contains(self.mouse.0, self.mouse.1) {
                        out.push(Command::RoundFill {
                            rect: Rect { x: r.x + 3.0, y: r.y + 3.0, w: (r.w - 6.0).max(0.0), h: (r.h - 6.0).max(0.0) },
                            color: widgets::NAV_HOVER,
                            radius: 4.0,
                        });
                    }
                    if item.is_brand {
                        if let Some(sub) = &item.subtitle {
                            let bar_h = 26.0;
                            out.push(Command::RoundFill {
                                rect: Rect { x: r.x + 11.0, y: r.y + ((r.h - bar_h) / 2.0).round(), w: 3.0, h: bar_h },
                                color: widgets::BORDER,
                                radius: 1.5,
                            });
                            let block_h = CORNER_BRAND_SIZE + 3.0 + CORNER_SUBTITLE_SIZE;
                            let top = r.y + ((r.h - block_h) / 2.0).round();
                            out.push(Command::text(r.x + CORNER_BRAND_LEFT_INSET, top, item.primary.clone(), CORNER_BRAND_SIZE, widgets::TITLE_TEXT));
                            out.push(Command::text(
                                r.x + CORNER_BRAND_LEFT_INSET,
                                top + CORNER_BRAND_SIZE + 3.0,
                                sub.clone(),
                                CORNER_SUBTITLE_SIZE,
                                widgets::MUTED_TEXT,
                            ));
                        } else {
                            let bar_h = 13.0;
                            out.push(Command::RoundFill {
                                rect: Rect { x: r.x + 11.0, y: r.y + ((r.h - bar_h) / 2.0).round(), w: 3.0, h: bar_h },
                                color: widgets::BORDER,
                                radius: 1.5,
                            });
                            let ty = r.y + ((r.h - CORNER_BRAND_SIZE) / 2.0).round();
                            out.push(Command::text(r.x + CORNER_BRAND_LEFT_INSET, ty, item.primary.clone(), CORNER_BRAND_SIZE, widgets::TITLE_TEXT));
                        }
                    } else {
                        let tw = measure.width(&item.primary, CORNER_ACTION_SIZE);
                        let tx = r.x + ((r.w - tw) / 2.0).round();
                        let ty = r.y + ((r.h - CORNER_ACTION_SIZE) / 2.0).round();
                        out.push(Command::text(tx, ty, item.primary.clone(), CORNER_ACTION_SIZE, widgets::TEXT));
                    }
                }
                // Subtle horizontal divider between the brand row and action row.
                out.push(Command::Fill {
                    rect: Rect { x: card.x + 6.0, y: brand.rect.y + brand.rect.h, w: (card.w - 12.0).max(0.0), h: 1.0 },
                    color: widgets::BORDER_SUBTLE,
                });
                // Subtle vertical divider between Mods and Settings.
                out.push(Command::Fill {
                    rect: Rect { x: settings.rect.x, y: settings.rect.y + 6.0, w: 1.0, h: (settings.rect.h - 12.0).max(0.0) },
                    color: widgets::BORDER_SUBTLE,
                });
                out.push(Command::RoundStroke { rect: card, color: widgets::BORDER_WINDOW, radius: 6.0, thickness: 1.0 });
            }
        }
        if let Some((_, w)) = &self.notice {
            out.extend(w.draw(measure));
        }
        if let Some(w) = self.active_modal() {
            out.push(Command::Fill { rect: Rect { x: 0.0, y: 0.0, w: self.screen.0, h: self.screen.1 }, color: 0x80000000 });
            out.extend(w.draw(measure));
        }
        if let Some(content) = self.tooltip_content(measure) {
            let preview = self
                .modals
                .top_kind()
                .is_some_and(ModalKind::uses_settings_preview_language)
                .then(|| self.modals.settings().and_then(SettingsSession::preview_language))
                .flatten();
            let text = content.resolve(|key| Some(host_words(&self.host, preview, key, &[])));
            if !text.is_empty() {
                draw_tooltip(&mut out, measure, self.screen, self.mouse, &text);
            }
        }
        out
    }

    /// Topmost managed tooltip content at the current pointer, matching the
    /// exact stacking order of [`Self::commands`] and [`Self::event`].
    fn tooltip_content(&self, measure: &dyn Measure) -> Option<eu4_harmony_lua::Text> {
        let (x, y) = self.mouse;
        if !(Rect { x: 0.0, y: 0.0, w: self.screen.0, h: self.screen.1 }).contains(x, y) {
            return None;
        }
        if let Some(window) = self.active_modal() {
            return Some(window.tooltip_at(measure, x, y).unwrap_or_default());
        }
        if let Some(content) = self.notice.as_ref().and_then(|(_, window)| window.tooltip_at(measure, x, y)) {
            return Some(content);
        }
        let ctx = self.corner_context();
        if ctx != CornerContext::None {
            let w = |key: &str, args: &[(&str, &str)]| self.host.words(key, args);
            if corner(ctx, self.screen, self.host.install_channel(), measure, &w).into_iter().any(|item| item.rect.contains(x, y)) {
                return Some(Default::default());
            }
        }
        None
    }

    /// Projects the live framework UI layout and topmost modal stack state for
    /// read-only developer inspection (`dev` feature).
    #[cfg(feature = "dev")]
    fn debug_state(&self, measure: &dyn Measure) -> eu4_harmony_remote::framework_ui::UiState {
        use eu4_harmony_remote::framework_ui::{Control, PixelRect, UiState};

        let scale = self.scale;
        let to_px = |r: Rect| PixelRect { x: r.x * scale, y: r.y * scale, w: r.w * scale, h: r.h * scale };

        let ctx = self.corner_context();
        let corner_context = match ctx {
            CornerContext::None => "none",
            CornerContext::MainMenu => "main_menu",
            CornerContext::InGameMenu => "in_game_menu",
        }
        .to_string();

        let corner_items = if ctx != CornerContext::None && !self.modal() {
            let w = |key: &str, args: &[(&str, &str)]| self.host.words(key, args);
            corner(ctx, self.screen, self.host.install_channel(), measure, &w)
                .into_iter()
                .map(|item| Control {
                    id: match item.opens {
                        Opens::About => "about",
                        Opens::Mods => "mods",
                        Opens::Settings => "settings",
                    }
                    .into(),
                    kind: "corner".into(),
                    label: item.label,
                    enabled: true,
                    selected: None,
                    in_viewport: true,
                    rect: to_px(item.rect),
                })
                .collect()
        } else {
            Vec::new()
        };

        let active_modal = self.modals.top_kind().map_or("none", ModalKind::debug_name).to_string();

        let settings_page = self.modals.settings().and_then(SettingsSession::active_page).map(|p| {
            match p {
                Page::LanguageFonts => "language_fonts",
                Page::Sessions => "sessions",
                Page::GameSpeed => "game_speed",
                Page::Achievements => "achievements",
                Page::Display => "display",
                Page::Sound => "sound",
                Page::Advanced => "advanced",
                Page::About => "about",
            }
            .to_string()
        });

        let inspected_window = self.active_modal().or_else(|| self.notice.as_ref().map(|(_, w)| w));
        let (window, controls) = match inspected_window {
            Some(w) => {
                let (bounds, controls) = w.debug_controls(measure, scale);
                (Some(bounds), controls)
            }
            None => (None, Vec::new()),
        };

        UiState {
            width: self.screen.0 * scale,
            height: self.screen.1 * scale,
            scale,
            corner_context,
            active_modal,
            settings_page,
            language: self.display_language().id().to_string(),
            notice_visible: self.notice.is_some(),
            notice_title: self.notice.as_ref().map(|(_, w)| w.title.clone()),
            corner_items,
            window,
            controls,
        }
    }
}
impl FrameworkUi {
    fn new() -> eu4_harmony_core_base::Result<Self> {
        let ui_settings = Settings { language: Some(lang::ui()), ..settings::current() };
        let font = text::UiFont::for_settings(&ui_settings)?;
        Ok(Self { font, backend: d3d9::Backend::default(), shell: Shell::new(LiveHost::new()) })
    }

    fn sync_font_language(&self) {
        let wanted = self.shell.display_language();
        if self.font.language() == wanted {
            return;
        }
        self.font.set_language(wanted, settings::current().body_font.as_ref());
    }
}

/// Whether the pointer is currently over any framework UI surface, so the
/// game's native tooltip stays suppressed while framework UI draws its own
/// tooltips directly in [`Shell::commands`].
pub fn pointer_over_ui() -> bool {
    if FAILED.load(Ordering::Relaxed) || eu4_harmony_core_render::present::holding() {
        return false;
    }
    let Ok(mut guard) = UI.try_lock() else { return false };
    let Some(ui) = guard.as_mut() else { return false };
    flush_pending_mouse(&mut ui.shell);
    ui.shell.tooltip_content(&ui.font).is_some()
}

pub fn handle_input(event: input::Event) -> bool {
    if let input::Event::Move(x, y) = event {
        if !INTERACTIVE_MOVE.load(Ordering::Acquire) {
            record_pending_mouse(x, y);
            return false;
        }
    }
    let mut guard = UI.lock().unwrap_or_else(|e| e.into_inner());
    let Some(ui) = guard.as_mut() else { return false };
    if matches!(event, input::Event::Move(..)) {
        PENDING_MOUSE_DIRTY.store(false, Ordering::Relaxed);
    } else {
        flush_pending_mouse(&mut ui.shell);
    }
    ui.sync_font_language();
    let taken = ui.shell.event(&ui.font, event);
    ui.sync_font_language();
    MODAL.store(ui.shell.modal(), Ordering::Relaxed);
    INTERACTIVE_MOVE.store(ui.shell.interactive_move(), Ordering::Release);
    taken
}

/// Draws the framework UI on `device` (an `IDirect3DDevice9*`); called on the
/// main thread once a frame, after the game's scene has ended, just before it
/// presents. `scale` is the game's clamped GUI scale and `in_game_menu` says
/// whether the pause/ESC menu is currently open.
///
/// # Safety
/// `device` is null or the game's live device.
pub unsafe fn frame(device: *mut c_void, scale: f32, in_game_menu: bool, frame: Option<eu4_harmony_core_render::input::FrameSize>) {
    let frame_number = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
    if FAILED.load(Ordering::Relaxed) || device.is_null() {
        return;
    }
    let mut guard = UI.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        match FrameworkUi::new() {
            Ok(o) => *guard = Some(o),
            Err(e) => {
                // Expected on a system without the fonts: notices fall back to message boxes.
                log!("framework UI unavailable: {e}");
                FAILED.store(true, Ordering::Relaxed);
                eu4_harmony_core_base::notice::fall_back("the framework UI is unavailable");
                return;
            }
        }
    }
    let ui = guard.as_mut().expect("just made");
    let pixels = frame.map_or_else(|| unsafe { eu4_harmony_core_render::d3d9::screen(device) }, |f| (f.width as f32, f.height as f32));
    if pixels.0 <= 0.0 || pixels.1 <= 0.0 {
        return;
    }
    let menu = MAIN_MENU_FRAME.load(Ordering::Relaxed);
    ui.font.set_scale(scale);
    ui.sync_font_language();
    if ui.shell.sync_frame(frame_number, (menu != u64::MAX).then_some(menu), in_game_menu, pixels, scale) {
        ui.shell.clamp_open_windows(&ui.font);
    }
    flush_pending_mouse(&mut ui.shell);
    ui.shell.tick(&ui.font);
    ui.sync_font_language();
    MODAL.store(ui.shell.modal(), Ordering::Relaxed);
    INTERACTIVE_MOVE.store(ui.shell.interactive_move(), Ordering::Release);
    let commands = ui.shell.commands(&ui.font);
    if let Err(e) = unsafe { ui.backend.draw(device, &ui.font, &commands, scale) } {
        log!("framework UI draw failed: {e}");
        ui.backend.release();
    }
}

/// The game is about to reset the device; what lives in its default pool goes.
pub fn device_reset() {
    if let Some(ui) = UI.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        ui.backend.release();
    }
}

/// Read-only inspection of the live framework UI layout and state for
/// developer builds (`dev` feature). Never mutates UI state or bypasses input.
#[cfg(feature = "dev")]
pub fn answer_debug(
    request: eu4_harmony_remote::framework_ui::FrameworkUiRequest,
) -> std::result::Result<eu4_harmony_remote::framework_ui::FrameworkUiAnswer, eu4_harmony_remote::Error> {
    use eu4_harmony_remote::{
        framework_ui::{FrameworkUiAnswer, FrameworkUiRequest},
        Code, Error,
    };

    let FrameworkUiRequest::State {} = request;
    let mut guard = UI.lock().unwrap_or_else(|e| e.into_inner());
    let ui = guard.as_mut().ok_or_else(|| Error::new(Code::NotReady, "framework UI has not rendered a frame yet"))?;
    flush_pending_mouse(&mut ui.shell);
    Ok(FrameworkUiAnswer::State(ui.shell.debug_state(&ui.font)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_session::{
        advanced_page, main_menu_only_tooltip, settings_page, troubleshooting_line, MAIN_MENU_ONLY_KEY, SETTINGS_LIST, SETTINGS_WIDTH,
    };
    use eu4_harmony_core_base::settings::{FrameRateLimit, GameSpeed, ZoomCenter};
    use eu4_harmony_core_fonts::system_font::Face;
    use eu4_harmony_folders::InstallChannel;

    fn test_settings_session<F: FontSystem>(
        current: &Settings,
        next: &Settings,
        fonts: FontsPage<F>,
        display_hz: u32,
        has_update_notes: bool,
        in_game: bool,
        words_with: mods_window::Words<'_>,
    ) -> SettingsSession<F> {
        let idle = eu4_harmony_core_base::troubleshooting::State::Idle;
        let snapshot = SettingsSnapshot { current, troubleshooting: &idle, has_update_notes, channel: InstallChannel::Public, build_commit: None };
        let ww = |_: Option<Language>, key: &str, args: &[(&str, &str)]| words_with(key, args);
        let words = SettingsWords { words_with: &ww, words_in: &keys_in };
        SettingsSession::open(
            OpenSettings {
                next: next.clone(),
                fonts,
                display_hz,
                dumps: DumpStatus::NotConfigured,
                peer_loaders: Vec::new(),
                in_game,
                initial_page: None,
                screen: (1200.0, 900.0),
            },
            &snapshot,
            &words,
            &FixedMeasure,
        )
    }

    fn settings_window_of<H: UiHost>(shell: &Shell<H>) -> &Window {
        shell.modals.settings().expect("settings open").window()
    }

    fn settings_window_mut<H: UiHost>(shell: &mut Shell<H>) -> &mut Window {
        shell.modals.settings_mut().expect("settings open").window_mut()
    }

    fn modal_window<H: UiHost>(shell: &Shell<H>, kind: ModalKind) -> Option<&Window> {
        shell.modals.find(kind).map(Modal::window)
    }

    fn keys(key: &str) -> String {
        key.to_string()
    }

    fn keys_with(key: &str, args: &[(&str, &str)]) -> String {
        args.iter().fold(key.to_string(), |text, (name, value)| format!("{text} {name}={value}"))
    }

    fn keys_in(language: Language, key: &str) -> String {
        format!("{}:{key}", language.id())
    }

    fn ids(widgets: &[Widget]) -> Vec<&'static str> {
        widgets
            .iter()
            .filter_map(|w| match w {
                Widget::Toggle { id, .. } | Widget::Choice { id, .. } | Widget::Dropdown { id, .. } | Widget::Slider { id, .. } => Some(*id),
                Widget::Labeled { control, .. } => match control.as_ref() {
                    Widget::Choice { id, .. } | Widget::Dropdown { id, .. } | Widget::Slider { id, .. } => Some(*id),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    fn pages(shown: &Settings, display_hz: u32) -> Vec<Vec<Widget>> {
        Page::ALL.into_iter().map(|page| settings_page(page, shown, shown, display_hz, false, &keys_with)).collect()
    }

    fn every_setting_changed() -> Settings {
        let mut changed = Settings::default();
        for setting in &settings::SETTINGS {
            setting.change(&mut changed);
        }
        changed
    }

    #[test]
    fn every_setting_shows_on_exactly_one_page() {
        let pages = pages(&Settings::default(), 60);
        for setting in &settings::SETTINGS {
            let on: Vec<Page> = Page::ALL.into_iter().zip(&pages).filter(|(_, widgets)| ids(widgets).contains(&setting.key)).map(|(page, _)| page).collect();
            assert_eq!(on, [setting.page], "{}", setting.key);
            assert_eq!(pages.iter().flat_map(|w| ids(w)).filter(|id| *id == setting.key).count(), 1, "{}", setting.key);
        }
        for (page, widgets) in Page::ALL.into_iter().zip(&pages) {
            let content: Vec<&Widget> = widgets.iter().filter(|w| !matches!(w, Widget::PageHeader(_) | Widget::Divider)).collect();
            if page == Page::Display {
                assert_eq!(content.len(), 9);
                assert!(matches!(content[0], Widget::Labeled { control, .. } if matches!(control.as_ref(), Widget::Choice { id: "frame_rate_limit", .. })));
                assert!(matches!(content[1], Widget::Toggle { id: "vsync", .. }));
                assert!(matches!(content[2], Widget::Labeled { control, .. } if matches!(control.as_ref(), Widget::Slider { id: "zoom_smoothing", .. })));
                assert!(matches!(content[3], Widget::Labeled { control, .. } if matches!(control.as_ref(), Widget::Slider { id: "zoom_step", .. })));
                assert!(matches!(content[4], Widget::Labeled { control, .. } if matches!(control.as_ref(), Widget::Choice { id: "zoom_in_center", .. })));
                assert!(matches!(content[5], Widget::Labeled { control, .. } if matches!(control.as_ref(), Widget::Choice { id: "zoom_out_center", .. })));
                assert!(matches!(content[6], Widget::Toggle { id: "responsive_ui", .. }));
                assert!(matches!(content[7], Widget::Toggle { id: "clamp_popups", .. }));
                assert!(matches!(content[8], Widget::Toggle { id: "hd_ui_textures", .. }));
            } else if page == Page::GameSpeed {
                assert_eq!(content.len(), 5);
                for (i, widget) in content.iter().enumerate() {
                    let expected = format!("game_speed_{}", i + 1);
                    assert!(matches!(widget, Widget::Labeled { control, .. } if matches!(control.as_ref(), Widget::Slider { id, .. } if *id == expected)));
                }
            } else {
                assert!(content.iter().all(|w| matches!(w, Widget::Toggle { .. })), "{page:?}");
            }
        }
    }

    #[test]
    fn the_settings_session_draft_round_trips_and_preserves_manual_game_speed() {
        for shown in
            [Settings { language: Some(Language::English), ..Settings::default() }, Settings { language: Some(Language::English), ..every_setting_changed() }]
        {
            let session = test_settings_session(&shown, &shown, FontsPage::new(Some(fonts_page::tests::installed()), &shown), 60, false, false, &keys_with);
            assert_eq!(session.chosen(), shown);
            assert!(!session.is_dirty());
        }

        // A manually configured non-preset game speed stays intact until slid.
        let manual = Settings { game_speed_3: GameSpeed::days_per_second(7.5), ..Settings::default() };
        let mut session = test_settings_session(&manual, &manual, FontsPage::new(Some(fonts_page::tests::installed()), &manual), 60, false, false, &keys_with);
        assert_eq!(session.chosen().game_speed_3, GameSpeed::days_per_second(7.5));
        // Sliding it to another step replaces the manual value with the new preset;
        // sliding back to the opening index restores the manual baseline.
        let ww = |_: Option<Language>, key: &str, args: &[(&str, &str)]| keys_with(key, args);
        let words = SettingsWords { words_with: &ww, words_in: &keys_in };
        let target_idx = GameSpeed::days_per_second(15.0).slider_index();
        session.slid("game_speed_3", target_idx, &manual, &words);
        assert_eq!(session.chosen().game_speed_3, GameSpeed::days_per_second(15.0));
        assert!(session.is_dirty());
        session.slid("game_speed_3", manual.game_speed_3.slider_index(), &manual, &words);
        assert_eq!(session.chosen().game_speed_3, GameSpeed::days_per_second(7.5));
        assert!(!session.is_dirty());
    }

    #[test]
    fn the_settings_window_saved_unchanged_keeps_the_settings() {
        for language in Language::ALL {
            let following = Settings { language: Some(language), ..Settings::default() };
            let chosen = Settings {
                body_font: Some(Face::new("Microsoft YaHei", 700)),
                heading_font: Some(Face::new("Segoe UI", 600)),
                map_font: Some(Face::new("Gone", 700)),
                console_font: Some(Face::new("Cascadia Mono", 600)),
                ..every_setting_changed()
            };
            let chosen = Settings { language: Some(language), ..chosen };
            for next in [following, chosen] {
                for in_game in [false, true] {
                    for fonts in [Some(fonts_page::tests::installed()), None] {
                        let page = FontsPage::new(fonts, &next);
                        let session = test_settings_session(&next, &next, page, 180, false, in_game, &keys_with);
                        assert_eq!(session.chosen(), next, "{language:?} in_game={in_game}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_settings_window_saves_the_language_chosen() {
        let next = Settings { language: Some(Language::English), ..Settings::default() };
        let page = FontsPage::new(Some(fonts_page::tests::installed()), &next);
        let mut session = test_settings_session(&next, &next, page, 60, false, false, &keys_with);
        let korean = Language::ALL.iter().position(|&l| l == Language::Korean).unwrap();
        let idle = eu4_harmony_core_base::troubleshooting::State::Idle;
        let snapshot =
            SettingsSnapshot { current: &next, troubleshooting: &idle, has_update_notes: false, channel: InstallChannel::Public, build_commit: None };
        let ww = |_: Option<Language>, key: &str, args: &[(&str, &str)]| keys_with(key, args);
        let words = SettingsWords { words_with: &ww, words_in: &keys_in };
        session.chose("language", korean, &snapshot, &words, &FixedMeasure);
        assert_eq!(session.chosen(), Settings { language: Some(Language::Korean), ..next });
    }

    #[test]
    fn the_restart_line_shows_while_a_change_waits_for_the_next_start() {
        let current = Settings { language: Some(Language::English), ..Settings::default() };
        let session = test_settings_session(&current, &current, FontsPage::new(Some(fonts_page::tests::installed()), &current), 60, false, false, &keys_with);
        assert_eq!(session.footer_notice_text(), "");
        let mut sound = current.clone();
        sound.music_loudness = !sound.music_loudness;
        let session = test_settings_session(&current, &sound, FontsPage::new(Some(fonts_page::tests::installed()), &sound), 60, false, false, &keys_with);
        assert_eq!(session.footer_notice_text(), "");
        let mut outline = current.clone();
        outline.map_outline = !outline.map_outline;
        let session = test_settings_session(&current, &outline, FontsPage::new(Some(fonts_page::tests::installed()), &outline), 60, false, false, &keys_with);
        assert_eq!(session.footer_notice_text(), "EU4HARMONY_SETTINGS_RESTART");
        let mut session =
            test_settings_session(&current, &current, FontsPage::new(Some(fonts_page::tests::installed()), &current), 60, false, false, &keys_with);
        let korean = Language::ALL.iter().position(|&l| l == Language::Korean).unwrap();
        let idle = eu4_harmony_core_base::troubleshooting::State::Idle;
        let snapshot =
            SettingsSnapshot { current: &current, troubleshooting: &idle, has_update_notes: false, channel: InstallChannel::Public, build_commit: None };
        let ww = |_: Option<Language>, key: &str, args: &[(&str, &str)]| keys_with(key, args);
        let words = SettingsWords { words_with: &ww, words_in: &keys_in };
        session.chose("language", korean, &snapshot, &words, &FixedMeasure);
        assert_eq!(session.footer_notice_text(), "EU4HARMONY_SETTINGS_RESTART");
    }

    #[test]
    fn the_display_page_follows_the_refresh_rate_until_another_is_chosen() {
        struct Mono;
        impl Measure for Mono {
            fn width(&self, text: &str, size: f32) -> f32 {
                text.chars().count() as f32 * size / 2.0
            }
            fn wrap(&self, text: &str, size: f32, width: f32) -> Vec<String> {
                let per_line = (width / (size / 2.0)) as usize;
                text.chars().collect::<Vec<_>>().chunks(per_line.max(1)).map(|c| c.iter().collect()).collect()
            }
        }
        let text_pos = |w: &Window, needle: &str| {
            w.draw(&Mono)
                .into_iter()
                .find_map(|c| match c {
                    Command::Text { x, y, text, .. } if text == needle => Some((x + 2.0, y + 8.0)),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing text {needle:?}"))
        };

        let short_words = |key: &str| match key {
            "EU4HARMONY_SETTINGS_PAGE_DISPLAY" => "Display".to_string(),
            "EU4HARMONY_SETTINGS_FRAME_RATE_LIMIT" => "Frame rate limit".to_string(),
            "EU4HARMONY_SETTINGS_VSYNC" => "Vertical sync".to_string(),
            "EU4HARMONY_SETTINGS_ZOOM_SMOOTHING" => "Map zoom smoothing".to_string(),
            "EU4HARMONY_SETTINGS_ZOOM_STEP" => "Map zoom step".to_string(),
            "EU4HARMONY_SETTINGS_ZOOM_IN_CENTER" => "Map zoom-in center".to_string(),
            "EU4HARMONY_SETTINGS_ZOOM_OUT_CENTER" => "Map zoom-out center".to_string(),
            "EU4HARMONY_SETTINGS_ZOOM_CENTER_CURSOR" => "Mouse cursor".to_string(),
            "EU4HARMONY_SETTINGS_ZOOM_CENTER_SCREEN" => "Screen center".to_string(),
            "EU4HARMONY_SETTINGS_RESPONSIVE_UI" => "Responsive UI".to_string(),
            "EU4HARMONY_SETTINGS_CLAMP_POPUPS" => "Clamp pop-ups".to_string(),
            "EU4HARMONY_SETTINGS_HD_UI_TEXTURES" => "HD UI textures".to_string(),
            _ => key.to_string(),
        };

        let current = Settings { language: Some(Language::English), ..Settings::default() };
        let short_words_with = |key: &str, args: &[(&str, &str)]| if args.is_empty() { short_words(key) } else { keys_with(key, args) };
        let idle = eu4_harmony_core_base::troubleshooting::State::Idle;
        let snapshot =
            SettingsSnapshot { current: &current, troubleshooting: &idle, has_update_notes: false, channel: InstallChannel::Public, build_commit: None };
        let ww = |_: Option<Language>, key: &str, args: &[(&str, &str)]| short_words_with(key, args);
        let words = SettingsWords { words_with: &ww, words_in: &keys_in };
        let mut session = SettingsSession::open(
            OpenSettings {
                next: current.clone(),
                fonts: FontsPage::new(Some(fonts_page::tests::installed()), &current),
                display_hz: 180,
                dumps: DumpStatus::NotConfigured,
                peer_loaders: Vec::new(),
                in_game: false,
                initial_page: None,
                screen: (1200.0, 900.0),
            },
            &snapshot,
            &words,
            &Mono,
        );
        assert_eq!(session.chosen().frame_rate_limit, FrameRateLimit::Display);

        let display_idx = Page::ALL.iter().position(|&p| p == Page::Display).unwrap();
        let (dx, dy) = text_pos(session.window(), "Display");
        assert_eq!(session.window_mut().mouse_down(&Mono, dx, dy), Some(Action::Chose("pages", display_idx)));
        session.chose("pages", display_idx, &snapshot, &words, &Mono);
        let _ = text_pos(session.window(), "Frame rate limit");
        let (hx, hy) = text_pos(session.window(), "180");
        let (fx, fy) = text_pos(session.window(), "60");
        let (ux, uy) = text_pos(session.window(), "∞");
        assert_eq!(session.window().tooltip_at(&Mono, fx, fy), Some(Default::default()));
        assert_eq!(session.window().tooltip_at(&Mono, ux, uy), Some(eu4_harmony_lua::Text::key("EU4HARMONY_SETTINGS_FRAME_RATE_UNLIMITED_TOOLTIP".into())));

        assert_eq!(session.window_mut().mouse_down(&Mono, fx, fy), Some(Action::Chose("frame_rate_limit", 1)));
        session.chose("frame_rate_limit", 1, &snapshot, &words, &Mono);
        assert_eq!(session.footer_notice_text(), "");
        assert_eq!(session.chosen().frame_rate_limit, FrameRateLimit::Hz(60));

        assert_eq!(session.window_mut().mouse_down(&Mono, ux, uy), Some(Action::Chose("frame_rate_limit", 8)));
        session.chose("frame_rate_limit", 8, &snapshot, &words, &Mono);
        assert_eq!(session.footer_notice_text(), "");
        assert_eq!(session.chosen().frame_rate_limit, FrameRateLimit::Unlimited);

        assert_eq!(session.window_mut().mouse_down(&Mono, hx, hy), Some(Action::Chose("frame_rate_limit", 6)));
        session.chose("frame_rate_limit", 6, &snapshot, &words, &Mono);
        assert_eq!(session.chosen().frame_rate_limit, FrameRateLimit::Display);

        // VSync is a NextStart toggle on the Display page: toggling it in the
        // main menu shows the restart notice.
        let (vx, vy) = text_pos(session.window(), "Vertical sync");
        assert_eq!(session.window_mut().mouse_down(&Mono, vx, vy), Some(Action::Switched("vsync", false)));
        session.switched("vsync", false, &current, &words);
        assert_eq!(session.footer_notice_text(), "EU4HARMONY_SETTINGS_RESTART");
        assert!(!session.chosen().vsync);
        assert_eq!(session.window_mut().mouse_down(&Mono, vx, vy), Some(Action::Switched("vsync", true)));
        session.switched("vsync", true, &current, &words);
        assert_eq!(session.footer_notice_text(), "");
        assert!(session.chosen().vsync);

        let slider_tracks: Vec<Rect> = session
            .window()
            .draw(&Mono)
            .into_iter()
            .filter_map(|c| match c {
                Command::RoundFill { rect, color, .. } if color == widgets::CONTROL && (rect.h - 4.0).abs() < 0.1 => Some(rect),
                _ => None,
            })
            .collect();
        let _ = text_pos(session.window(), "50%");
        let _ = text_pos(session.window(), "Map zoom smoothing");
        assert_eq!(session.window_mut().mouse_down(&Mono, slider_tracks[0].x + 1.0, slider_tracks[0].y + 2.0), Some(Action::Slid("zoom_smoothing", 0)));
        session.slid("zoom_smoothing", 0, &current, &words);
        session.window_mut().mouse_up();
        let _ = text_pos(session.window(), "1.30×");
        let _ = text_pos(session.window(), "Map zoom step");
        assert_eq!(session.window_mut().mouse_down(&Mono, slider_tracks[1].x + 1.0, slider_tracks[1].y + 2.0), Some(Action::Slid("zoom_step", 105)));
        session.slid("zoom_step", 105, &current, &words);
        assert_eq!(
            session.window_mut().mouse_move(slider_tracks[1].x + slider_tracks[1].w + 20.0, slider_tracks[1].y + 2.0),
            Some(Action::Slid("zoom_step", 200))
        );
        session.slid("zoom_step", 200, &current, &words);
        session.window_mut().mouse_up();
        assert_eq!(session.footer_notice_text(), "");
        let saved = session.chosen();
        assert_eq!(saved.zoom_smoothing, 0);
        assert_eq!(saved.zoom_step, 200);
        assert_eq!(saved.zoom_in_center, ZoomCenter::Cursor);
        assert_eq!(saved.zoom_out_center, ZoomCenter::Cursor);

        let _ = text_pos(session.window(), "Map zoom-in center");
        let _ = text_pos(session.window(), "Map zoom-out center");
        let screen_positions: Vec<(f32, f32)> = session
            .window()
            .draw(&Mono)
            .into_iter()
            .filter_map(|c| match c {
                Command::Text { x, y, text, .. } if text == "Screen center" => Some((x + 2.0, y + 8.0)),
                _ => None,
            })
            .collect();
        assert_eq!(screen_positions.len(), 2);
        assert_eq!(session.window_mut().mouse_down(&Mono, screen_positions[0].0, screen_positions[0].1), Some(Action::Chose("zoom_in_center", 1)));
        session.chose("zoom_in_center", 1, &snapshot, &words, &Mono);
        assert_eq!(session.window_mut().mouse_down(&Mono, screen_positions[1].0, screen_positions[1].1), Some(Action::Chose("zoom_out_center", 1)));
        session.chose("zoom_out_center", 1, &snapshot, &words, &Mono);
        assert_eq!(session.footer_notice_text(), "");
        let saved = session.chosen();
        assert_eq!(saved.zoom_in_center, ZoomCenter::Screen);
        assert_eq!(saved.zoom_out_center, ZoomCenter::Screen);
    }

    fn has_action_button(page: &[Widget], target: &str) -> bool {
        page.iter().any(|w| match w {
            Widget::Button { id, .. } => *id == target,
            Widget::ButtonRow(buttons) => buttons.iter().any(|b| b.id == target),
            Widget::Labeled { control, .. } => matches!(control.as_ref(), Widget::Button { id, .. } if *id == target),
            _ => false,
        })
    }

    fn has_status_text(page: &[Widget], expected: &str) -> bool {
        page.iter().any(|w| match w {
            Widget::Label(l) => l == expected,
            Widget::Labeled { label, status, .. } => label == expected || status.as_deref() == Some(expected),
            _ => false,
        })
    }

    #[test]
    fn the_dump_controls_handle_not_configured_harmony_external_and_retry() {
        let cancelled = std::io::Error::from_raw_os_error(windows_sys::Win32::Foundation::ERROR_CANCELLED as i32);
        let settings = Settings::default();
        for (state, has_enable, has_disable, feedback) in [
            (DumpStatus::NotConfigured, true, false, None),
            (DumpStatus::Pending, false, false, Some("EU4HARMONY_DUMPS_PENDING")),
            (DumpStatus::Harmony, false, true, None),
            (DumpStatus::External, false, false, Some("EU4HARMONY_DUMPS_EXTERNAL")),
            (DumpStatus::from_op(DumpAction::Enable, Err(cancelled)), true, false, Some("EU4HARMONY_DUMPS_CANCELLED")),
            (DumpStatus::from_op(DumpAction::Enable, Err(std::io::Error::other("denied"))), true, false, Some("EU4HARMONY_DUMPS_FAILED ERROR=denied")),
            (DumpStatus::from_op(DumpAction::Disable, Err(std::io::Error::other("locked"))), false, true, Some("EU4HARMONY_DUMPS_DISABLE_FAILED ERROR=locked")),
        ] {
            let page = advanced_page(&settings, 60, &state, &[], 0, false, &keys, &keys_with);
            assert!(has_action_button(&page, OPEN_LOGS));
            assert_eq!(has_action_button(&page, ENABLE_DUMPS), has_enable);
            assert_eq!(has_action_button(&page, DISABLE_DUMPS), has_disable);
            if let Some(expected) = feedback {
                assert!(has_status_text(&page, expected), "expected {expected}");
            }
        }
    }

    #[test]
    fn the_about_page_shows_the_version_link_and_troubleshooting_result() {
        let current = Settings::default();
        let mut session =
            test_settings_session(&current, &current, FontsPage::new(Some(fonts_page::tests::installed()), &current), 60, false, false, &keys_with);
        let about = Page::ALL.iter().position(|&p| p == Page::About).unwrap();
        let version = about_version_badge(InstallChannel::Public, None, &keys_with);
        assert!(matches!(&session.window().pages[about][1], Widget::AboutHero { version: v, link_id: OPEN_ISSUES, .. } if *v == version));
        assert!(!has_action_button(&session.window().pages[about], VIEW_UPDATE_NOTES));
        session
            .window_mut()
            .set_label_after(TROUBLESHOOTING, troubleshooting_line(&eu4_harmony_core_base::troubleshooting::State::Saved("a.zip".into()), &keys_with));
        assert!(has_status_text(&session.window().pages[about], "EU4HARMONY_ABOUT_SAVED FILE=a.zip"));

        let with_notes = test_settings_session(&current, &current, FontsPage::new(Some(fonts_page::tests::installed()), &current), 60, true, false, &keys_with);
        assert!(has_action_button(&with_notes.window().pages[about], VIEW_UPDATE_NOTES));
    }

    #[test]
    fn version_badge_formats_localized_codename_and_beta_channel() {
        use eu4_harmony_folders::InstallChannel;
        let in_lang = |lang: Language| move |key: &str, args: &[(&str, &str)]| loc::framework(lang, key, args);
        assert_eq!(format_version_badge("0.4.0", None, InstallChannel::Public, &in_lang(Language::English)), "v0.4.0");
        assert_eq!(format_version_badge("0.4.0", None, InstallChannel::Beta, &in_lang(Language::SimpChinese)), "v0.4.0 内测版");
        assert_eq!(format_version_badge("1.0.0", Some("Constantinople"), InstallChannel::Public, &in_lang(Language::English)), "v1.0.0 \"Constantinople\"");
        assert_eq!(format_version_badge("1.0.0", Some("Constantinople"), InstallChannel::Public, &in_lang(Language::SimpChinese)), "v1.0.0「君士坦丁堡」");
        assert_eq!(format_version_badge("1.0.0", Some("Constantinople"), InstallChannel::Beta, &in_lang(Language::SimpChinese)), "v1.0.0「君士坦丁堡」 内测版");
        assert_eq!(
            format_version_badge("1.0.0", Some("Constantinople"), InstallChannel::Public, &in_lang(Language::Japanese)),
            "v1.0.0「コンスタンティノープル」"
        );
        // Unlocalized future codename falls back cleanly to its English name.
        assert_eq!(format_version_badge("2.0.0", Some("Samarkand"), InstallChannel::Public, &in_lang(Language::SimpChinese)), "v2.0.0「Samarkand」");
        assert_eq!(
            format_about_version_badge("0.4.0", Some("Constantinople"), InstallChannel::Beta, Some("b1948552"), &in_lang(Language::SimpChinese)),
            "v0.4.0「君士坦丁堡」 内测版 (b1948552)"
        );
        assert_eq!(
            format_about_version_badge("1.0.0", Some("Constantinople"), InstallChannel::Public, None, &in_lang(Language::English)),
            "v1.0.0 \"Constantinople\""
        );
    }

    #[test]
    fn corner_brand_lines_splits_codename_and_beta_into_subtitle() {
        use eu4_harmony_folders::InstallChannel;
        let in_lang = |lang: Language| move |key: &str, args: &[(&str, &str)]| loc::framework(lang, key, args);
        assert_eq!(corner_brand_lines("1.3.11", None, InstallChannel::Public, &in_lang(Language::English)), ("Harmony v1.3.11".into(), None));
        assert_eq!(
            corner_brand_lines("1.3.11", None, InstallChannel::Beta, &in_lang(Language::SimpChinese)),
            ("Harmony v1.3.11".into(), Some("内测版".into()))
        );
        assert_eq!(
            corner_brand_lines("1.0.0", Some("Constantinople"), InstallChannel::Public, &in_lang(Language::SimpChinese)),
            ("Harmony v1.0.0".into(), Some("「君士坦丁堡」".into()))
        );
        assert_eq!(
            corner_brand_lines("1.0.0", Some("Constantinople"), InstallChannel::Beta, &in_lang(Language::English)),
            ("Harmony v1.0.0".into(), Some("\"Constantinople\" Beta".into()))
        );
    }

    #[test]
    fn compact_corner_card_fits_beside_social_panel_at_1080p() {
        struct RealisticMeasure;
        impl Measure for RealisticMeasure {
            fn width(&self, text: &str, size: f32) -> f32 {
                text.chars().map(|c| if c.is_ascii() { size * 0.55 } else { size }).sum()
            }
            fn wrap(&self, text: &str, _size: f32, _width: f32) -> Vec<String> {
                vec![text.to_string()]
            }
        }
        let card_bounds = |items: &[CornerItem]| -> Rect {
            let b = &items[0].rect;
            let m = &items[1].rect;
            let s = &items[2].rect;
            assert_eq!(b.x, m.x);
            assert_eq!(m.y, b.y + b.h);
            assert_eq!(s.x, m.x + m.w);
            assert_eq!(s.y, m.y);
            assert_eq!(m.w + s.w, b.w);
            Rect { x: b.x, y: b.y, w: b.w, h: b.h + m.h }
        };

        // At 1920x1080 @ 1.0x, vanilla `PersistentSocialButtons`'s background
        // (`CENTER_DOWN` +436 -100, width 392) ends at x = 1688. Every supported
        // UI language must fit to its right with comfortable clearance.
        const SOCIAL_RIGHT_1080: f32 = 960.0 + 436.0 - 100.0 + 392.0;
        for lang in Language::ALL {
            let ww = |key: &str, args: &[(&str, &str)]| loc::framework(lang, key, args);
            let items = corner(CornerContext::MainMenu, (1920.0, 1080.0), InstallChannel::Public, &RealisticMeasure, &ww);
            let card = card_bounds(&items);
            assert_eq!(card.y, 1080.0 - CORNER_MARGIN_BOTTOM - card.h, "{lang:?}: {card:?}");
            assert!(card.x >= SOCIAL_RIGHT_1080 + 10.0, "{lang:?} corner card {card:?} overlaps PersistentSocialButtons right edge {SOCIAL_RIGHT_1080}");
        }
    }

    struct FixedMeasure;
    impl Measure for FixedMeasure {
        fn width(&self, text: &str, size: f32) -> f32 {
            text.chars().count() as f32 * size * 0.25
        }
        fn wrap(&self, text: &str, _: f32, _: f32) -> Vec<String> {
            vec![text.to_string()]
        }
    }

    struct FakeHost {
        ui_language: Language,
        install_channel: InstallChannel,
        build_commit: Option<&'static str>,
        real_loc: bool,
        current: Settings,
        next: Settings,
        saved: Vec<(Settings, bool)>,
        save_error: Option<String>,
        notice: Option<eu4_harmony_core_base::notice::Showing>,
        notice_key: Option<(u64, &'static str, &'static str)>,
        posted_notices: Vec<&'static str>,
        dismissed: usize,
        dumps_config: local_dumps::Configuration,
        dump_pending: Option<DumpAction>,
        dump_finished: Option<(DumpAction, std::io::Result<()>)>,
        troubleshooting: eu4_harmony_core_base::troubleshooting::State,
        cards: Vec<mods_window::Card>,
        opened_urls: Vec<String>,
        opened_logs: usize,
        restarts: usize,
        restart_error: Option<String>,
        update_notes: std::collections::BTreeMap<Language, Vec<crate::update_notes::VersionNotes>>,
        update_notes_auto_show: bool,
        pending_update_notes: Option<crate::update_notes::PendingUpdateNotes>,
        peer_loaders: Vec<eu4_harmony_folders::peer_loaders::PeerLoader>,
        pending_peer_loader_prompt: Option<crate::peer_loaders::PendingPrompt>,
        dismissed_peer_loaders: Vec<Vec<String>>,
        switched_peer_loaders: Vec<String>,
        switch_peer_error: Option<String>,
    }

    impl Default for FakeHost {
        fn default() -> Self {
            Self {
                ui_language: Language::English,
                install_channel: InstallChannel::Public,
                build_commit: None,
                real_loc: false,
                current: Settings::default(),
                next: Settings::default(),
                saved: Vec::new(),
                save_error: None,
                notice: None,
                notice_key: None,
                posted_notices: Vec::new(),
                dismissed: 0,
                dumps_config: local_dumps::Configuration::NotConfigured,
                dump_pending: None,
                dump_finished: None,
                troubleshooting: eu4_harmony_core_base::troubleshooting::State::Idle,
                cards: Vec::new(),
                opened_urls: Vec::new(),
                opened_logs: 0,
                restarts: 0,
                restart_error: None,
                update_notes: std::collections::BTreeMap::new(),
                update_notes_auto_show: true,
                pending_update_notes: None,
                peer_loaders: Vec::new(),
                pending_peer_loader_prompt: None,
                dismissed_peer_loaders: Vec::new(),
                switched_peer_loaders: Vec::new(),
                switch_peer_error: None,
            }
        }
    }

    impl UiHost for FakeHost {
        type Fonts = Option<fonts_page::Table>;
        fn ui_language(&self) -> Language {
            self.ui_language
        }
        fn install_channel(&self) -> InstallChannel {
            self.install_channel
        }
        fn build_commit(&self) -> Option<&'static str> {
            self.build_commit
        }
        fn words(&self, key: &str, args: &[(&str, &str)]) -> String {
            if self.real_loc {
                loc::framework(self.ui_language, key, args)
            } else {
                keys_with(key, args)
            }
        }
        fn words_in(&self, language: Language, key: &str, args: &[(&str, &str)]) -> String {
            if self.real_loc {
                loc::framework(language, key, args)
            } else {
                format!("{}:{}", language.id(), keys_with(key, args))
            }
        }
        fn mod_text(&self, id: &str, key: &str) -> Option<String> {
            self.real_loc.then(|| format!("{}:{id}:{key}", self.ui_language.id()))
        }
        fn current_settings(&self) -> Settings {
            self.current.clone()
        }
        fn next_settings(&self) -> Settings {
            self.next.clone()
        }
        fn save_settings(&mut self, chosen: Settings, in_game: bool) -> Result<(), String> {
            if let Some(err) = &self.save_error {
                return Err(err.clone());
            }
            if !in_game {
                if let Some(language) = chosen.language {
                    self.ui_language = language;
                }
            }
            self.next = chosen.clone();
            self.saved.push((chosen, in_game));
            Ok(())
        }
        fn display_refresh_rate(&self) -> u32 {
            60
        }
        fn font_system(&self) -> Self::Fonts {
            Some(fonts_page::tests::installed())
        }
        fn mod_cards(&self) -> &[mods_window::Card] {
            &self.cards
        }
        fn notice_current(&self) -> Option<eu4_harmony_core_base::notice::Showing> {
            if let Some((number, title_key, body_key)) = self.notice_key {
                return Some(eu4_harmony_core_base::notice::Showing { number, title: self.words(title_key, &[]), text: self.words(body_key, &[]) });
            }
            self.notice.clone()
        }
        fn post_notice(&mut self, key: &'static str, _repeat: eu4_harmony_core_base::notice::Repeat, _message: eu4_harmony_core_base::notice::Message) {
            self.posted_notices.push(key);
        }
        fn dismiss_notice(&mut self) {
            self.dismissed += 1;
            self.notice = None;
            self.notice_key = None;
        }
        fn troubleshooting_state(&self) -> eu4_harmony_core_base::troubleshooting::State {
            self.troubleshooting.clone()
        }
        fn start_troubleshooting(&mut self) {
            self.troubleshooting = eu4_harmony_core_base::troubleshooting::State::Packing;
        }
        fn dumps_status(&self) -> std::io::Result<local_dumps::Configuration> {
            Ok(self.dumps_config)
        }
        fn start_enable_dumps(&mut self) -> std::io::Result<()> {
            self.dump_pending = Some(DumpAction::Enable);
            Ok(())
        }
        fn start_disable_dumps(&mut self) -> std::io::Result<()> {
            self.dump_pending = Some(DumpAction::Disable);
            Ok(())
        }
        fn poll_dump_op(&mut self) -> Option<(DumpAction, std::io::Result<()>)> {
            let (action, done) = self.dump_finished.take()?;
            self.dump_pending = None;
            if done.is_ok() {
                self.dumps_config = match action {
                    DumpAction::Enable => local_dumps::Configuration::Harmony,
                    DumpAction::Disable => local_dumps::Configuration::NotConfigured,
                };
            }
            Some((action, done))
        }
        fn dump_pending(&self) -> Option<DumpAction> {
            self.dump_pending
        }
        fn open_url(&mut self, url: &str) -> Result<(), String> {
            self.opened_urls.push(url.to_string());
            Ok(())
        }
        fn open_logs_folder(&mut self) -> Result<(), String> {
            self.opened_logs += 1;
            Ok(())
        }
        fn request_restart(&mut self) -> Result<(), String> {
            if let Some(err) = &self.restart_error {
                return Err(err.clone());
            }
            self.restarts += 1;
            Ok(())
        }
        fn update_notes_for(&self, language: Language, since: Option<&str>) -> Vec<crate::update_notes::VersionNotes> {
            let entries = self.update_notes.get(&language).or_else(|| self.update_notes.get(&Language::English)).cloned().unwrap_or_default();
            let Some(prev) = since.and_then(crate::update_notes::parse_version) else {
                return entries;
            };
            entries.into_iter().filter(|e| crate::update_notes::parse_version(&e.version).is_some_and(|v| v > prev)).collect()
        }
        fn update_notes_auto_show(&self) -> bool {
            self.update_notes_auto_show
        }
        fn set_update_notes_auto_show(&mut self, enabled: bool) -> Result<(), String> {
            self.update_notes_auto_show = enabled;
            Ok(())
        }
        fn take_pending_update_notes(&mut self) -> Option<crate::update_notes::PendingUpdateNotes> {
            self.pending_update_notes.take()
        }
        fn peer_loaders(&self) -> Vec<eu4_harmony_folders::peer_loaders::PeerLoader> {
            self.peer_loaders.clone()
        }
        fn take_pending_peer_loader_prompt(&mut self) -> Option<crate::peer_loaders::PendingPrompt> {
            self.pending_peer_loader_prompt.take()
        }
        fn dismiss_peer_loaders(&mut self, ids: &[String]) -> Result<(), String> {
            self.dismissed_peer_loaders.push(ids.to_vec());
            Ok(())
        }
        fn switch_peer_loader(&mut self, peer: &eu4_harmony_folders::peer_loaders::PeerLoader) -> Result<(), String> {
            if let Some(err) = &self.switch_peer_error {
                return Err(err.clone());
            }
            self.switched_peer_loaders.push(peer.product_name.clone());
            Ok(())
        }
    }

    fn text_pos(w: &Window, needle: &str) -> (f32, f32) {
        w.draw(&FixedMeasure)
            .into_iter()
            .find_map(|c| match c {
                Command::Text { x, y, text, .. } if text == needle || (text.ends_with('…') && needle.starts_with(text.trim_end_matches('…'))) => {
                    Some((x + 2.0, y + 6.0))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing text {needle:?}"))
    }

    fn side_pos(w: &Window, page: Page) -> (f32, f32) {
        let index = Page::ALL.iter().position(|&p| p == page).unwrap();
        w.draw(&FixedMeasure)
            .into_iter()
            .filter_map(|c| match c {
                Command::Text { x, y, .. } if x < w.x + SETTINGS_LIST && y > w.y + 42.0 => Some((x + 2.0, y + 6.0)),
                _ => None,
            })
            .nth(index)
            .unwrap_or_else(|| panic!("missing side row {page:?}"))
    }

    #[test]
    fn shell_corner_buttons_version_link_modal_stacking_and_expiry() {
        let mut shell = Shell::new(FakeHost::default());
        shell.sync_frame(10, Some(10), false, (1280.0, 720.0), 1.0);
        let items = corner(CornerContext::MainMenu, shell.screen, shell.host.install_channel(), &FixedMeasure, &keys_with);
        assert_eq!(items.len(), 3);
        let brand = items.iter().find(|i| i.opens == Opens::About).unwrap();
        assert!(brand.label.contains(env!("CARGO_PKG_VERSION")));
        let settings_item = items.iter().find(|i| i.opens == Opens::Settings).unwrap();

        // Clicking the version badge opens Settings directly on the About page.
        assert!(shell.event(&FixedMeasure, input::Event::Down(brand.rect.x + 4.0, brand.rect.y + 4.0)));
        assert_eq!(shell.modals.settings().unwrap().active_page(), Some(Page::About));
        // Clicking the GitHub issues link opens the URL in the host.
        let (lx, ly) = text_pos(settings_window_of(&shell), &format!("EU4HARMONY_ABOUT_ISSUES ISSUES={ISSUES}"));
        assert!(shell.event(&FixedMeasure, input::Event::Down(lx, ly)));
        assert_eq!(shell.host.opened_urls, [ISSUES]);
        assert!(shell.event(&FixedMeasure, input::Event::Escape));
        assert!(!shell.modal());

        // Hovering corner items suppresses native tooltips without showing one of their own.
        let (cx, cy) = (settings_item.rect.x + 4.0, settings_item.rect.y + 4.0);
        assert!(!shell.event(&FixedMeasure, input::Event::Move(cx, cy)));
        assert_eq!(shell.tooltip_content(&FixedMeasure), Some(Default::default()));
        assert!(shell.event(&FixedMeasure, input::Event::Down(cx, cy)));
        let (sv_x, sv_y) = text_pos(settings_window_of(&shell), "EU4HARMONY_SETTINGS_SAVE");
        assert_eq!(settings_window_of(&shell).tooltip_at(&FixedMeasure, sv_x, sv_y), Some(Default::default()));
        assert!(shell.event(&FixedMeasure, input::Event::Escape));
        assert!(!shell.modal());

        // Main-menu bar expires once frame advances more than 2 frames past main_menu_frame.
        shell.sync_frame(13, Some(10), false, (1280.0, 720.0), 1.0);
        assert!(!shell.in_main_menu());
        assert_eq!(shell.tooltip_content(&FixedMeasure), None);
        assert!(!shell.event(&FixedMeasure, input::Event::Down(cx, cy)));
    }

    #[test]
    fn shell_reset_page_save_error_and_restart_prompt_flow() {
        let host = FakeHost {
            current: Settings { language: Some(Language::English), ..Settings::default() },
            next: Settings { language: Some(Language::English), music_loudness: false, return_without_restart: false, ..Settings::default() },
            ..FakeHost::default()
        };
        let mut shell = Shell::new(host);
        shell.sync_frame(1, Some(1), false, (1280.0, 720.0), 1.0);
        shell.open_settings(&FixedMeasure);

        // Switch to Sound page and click Restore defaults: resets Sound only, not Sessions.
        let (sx, sy) = side_pos(settings_window_of(&shell), Page::Sound);
        assert!(shell.event(&FixedMeasure, input::Event::Down(sx, sy)));
        let (rx, ry) = text_pos(settings_window_of(&shell), "EU4HARMONY_SETTINGS_RESET_PAGE");
        assert!(shell.event(&FixedMeasure, input::Event::Down(rx, ry)));
        assert_eq!(settings_window_of(&shell).is_on("music_loudness"), Some(true));
        assert_eq!(settings_window_of(&shell).is_on("return_without_restart"), Some(false));

        // Save error keeps Settings open and displays the error in the footer.
        shell.host.save_error = Some("disk full".into());
        let (sv_x, sv_y) = text_pos(settings_window_of(&shell), "EU4HARMONY_SETTINGS_SAVE");
        assert!(shell.event(&FixedMeasure, input::Event::Down(sv_x, sv_y)));
        assert!(shell.modals.settings().is_some());
        assert_eq!(shell.modals.settings().unwrap().footer_notice_text(), "EU4HARMONY_SETTINGS_SAVE_FAILED ERROR=disk full");

        // Switch to LanguageFonts, toggle map_outline (requires restart), clear error, and save.
        shell.host.save_error = None;
        let (lx, ly) = side_pos(settings_window_of(&shell), Page::LanguageFonts);
        assert!(shell.event(&FixedMeasure, input::Event::Down(lx, ly)));
        shell.settings_switched("map_outline", false);
        let (sv_x, sv_y) = text_pos(settings_window_of(&shell), "EU4HARMONY_SETTINGS_SAVE");
        assert!(shell.event(&FixedMeasure, input::Event::Down(sv_x, sv_y)));
        // Settings closed and restart confirmation modal popped up.
        assert!(shell.modals.settings().is_none());
        assert_eq!(shell.modals.top_kind(), Some(ModalKind::RestartPrompt));
        let (rn_x, rn_y) = text_pos(modal_window(&shell, ModalKind::RestartPrompt).unwrap(), "EU4HARMONY_RESTART_NOW");
        assert!(shell.event(&FixedMeasure, input::Event::Down(rn_x, rn_y)));
        assert_eq!(shell.modals.top_kind(), None);
        assert_eq!(shell.host.restarts, 1);

        // If restarting fails, Shell reports it through UiHost::post_notice.
        shell.host.restart_error = Some("cannot spawn".into());
        shell.open_settings(&FixedMeasure);
        let (sv_x, sv_y) = text_pos(settings_window_of(&shell), "EU4HARMONY_SETTINGS_SAVE");
        assert!(shell.event(&FixedMeasure, input::Event::Down(sv_x, sv_y)));
        assert_eq!(shell.modals.top_kind(), Some(ModalKind::RestartPrompt));
        let (rn_x, rn_y) = text_pos(modal_window(&shell, ModalKind::RestartPrompt).unwrap(), "EU4HARMONY_RESTART_NOW");
        assert!(shell.event(&FixedMeasure, input::Event::Down(rn_x, rn_y)));
        assert_eq!(shell.host.posted_notices, ["restart failed"]);
    }

    #[test]
    fn shell_in_game_menu_corner_buttons_settings_and_auto_close() {
        let mut shell = Shell::new(FakeHost::default());
        shell.sync_frame(20, None, false, (1280.0, 720.0), 1.0);
        assert_eq!(shell.corner_context(), CornerContext::None);
        assert!(shell.commands(&FixedMeasure).is_empty());

        shell.sync_frame(21, None, true, (1280.0, 720.0), 1.0);
        assert_eq!(shell.corner_context(), CornerContext::InGameMenu);
        let items = corner(CornerContext::InGameMenu, shell.screen, shell.host.install_channel(), &FixedMeasure, &keys_with);
        assert_eq!(items.len(), 3);
        let mods_rect = items.iter().find(|i| i.opens == Opens::Mods).unwrap().rect;
        let settings_rect = items.iter().find(|i| i.opens == Opens::Settings).unwrap().rect;

        let (mx, my) = (mods_rect.x + 4.0, mods_rect.y + 4.0);
        assert!(!shell.event(&FixedMeasure, input::Event::Move(mx, my)));
        assert_eq!(shell.tooltip_content(&FixedMeasure), Some(Default::default()));
        assert!(shell.event(&FixedMeasure, input::Event::Down(mx, my)));
        assert!(matches!(shell.modals.find(ModalKind::Mods), Some(Modal::Mods { in_game: true, .. })));

        shell.sync_frame(22, None, false, (1280.0, 720.0), 1.0);
        shell.tick(&FixedMeasure);
        assert!(!shell.modal());

        shell.sync_frame(23, None, true, (1280.0, 720.0), 1.0);
        let (sx, sy) = (settings_rect.x + 4.0, settings_rect.y + 4.0);
        assert!(shell.event(&FixedMeasure, input::Event::Down(sx, sy)));
        let settings = shell.modals.settings_mut().expect("settings open");
        assert!(settings.in_game());
        assert_eq!(settings.active_page(), Some(Page::Sessions));
        assert_eq!(settings.footer_notice_text(), "");

        let (ax, ay) = side_pos(settings_window_of(&shell), Page::Achievements);
        assert!(shell.event(&FixedMeasure, input::Event::Down(ax, ay)));
        assert_eq!(shell.modals.settings().unwrap().footer_notice_text(), MAIN_MENU_ONLY_KEY);
        let (tx, ty) = text_pos(settings_window_of(&shell), "EU4HARMONY_SETTINGS_ACHIEVEMENTS_OUTSIDE_IRONMAN");
        assert_eq!(settings_window_of(&shell).tooltip_at(&FixedMeasure, tx, ty), Some(main_menu_only_tooltip()));
        assert!(shell.event(&FixedMeasure, input::Event::Move(tx, ty)));
        let cmds = shell.commands(&FixedMeasure);
        assert!(
            cmds.iter().any(|c| matches!(c, Command::Text { text, .. } if text == MAIN_MENU_ONLY_KEY)),
            "self-drawn tooltip renders locked-setting explanation"
        );
        assert!(shell.event(&FixedMeasure, input::Event::Down(tx, ty)));
        assert!(!settings_window_of(&shell).is_on("achievements_outside_ironman").unwrap());

        let (sound_x, sound_y) = side_pos(settings_window_of(&shell), Page::Sound);
        assert!(shell.event(&FixedMeasure, input::Event::Down(sound_x, sound_y)));
        assert_eq!(shell.modals.settings().unwrap().footer_notice_text(), "");
        let (ml_x, ml_y) = text_pos(settings_window_of(&shell), "EU4HARMONY_SETTINGS_MUSIC_LOUDNESS");
        assert!(shell.event(&FixedMeasure, input::Event::Down(ml_x, ml_y)));
        let (save_x, save_y) = text_pos(settings_window_of(&shell), "EU4HARMONY_SETTINGS_SAVE");
        assert!(shell.event(&FixedMeasure, input::Event::Down(save_x, save_y)));
        assert!(!shell.modal());
        assert_eq!(shell.host.saved.len(), 1);
        assert!(shell.host.saved[0].1);
        assert_eq!(shell.host.saved[0].0.music_loudness, !Settings::default().music_loudness);
        assert_eq!(shell.host.saved[0].0.achievements_outside_ironman, Settings::default().achievements_outside_ironman);

        assert!(shell.event(&FixedMeasure, input::Event::Down(sx, sy)));
        assert!(shell.modal());
        shell.sync_frame(24, None, false, (1280.0, 720.0), 1.0);
        shell.tick(&FixedMeasure);
        assert!(!shell.modal());
        assert_eq!(shell.host.saved.len(), 1);
    }

    #[test]
    fn shell_in_game_display_page_locks_vsync_and_preserves_it_on_page_reset() {
        let initial = Settings { language: Some(Language::English), vsync: false, frame_rate_limit: FrameRateLimit::Hz(60), ..Settings::default() };
        let host = FakeHost { current: initial.clone(), next: initial, ..Default::default() };
        let mut shell = Shell::new(host);
        shell.sync_frame(1, None, true, (1280.0, 720.0), 1.0);
        shell.open_settings_at(&FixedMeasure, Some(Page::Display));

        let window = settings_window_of(&shell);
        assert_eq!(window.is_on("vsync"), Some(false));
        assert_eq!(window.is_enabled("vsync"), Some(false));
        assert_eq!(window.is_enabled("frame_rate_limit"), Some(true));

        // Clicking disabled VSync does nothing.
        let (vx, vy) = text_pos(settings_window_of(&shell), "EU4HARMONY_SETTINGS_VSYNC");
        assert!(shell.event(&FixedMeasure, input::Event::Down(vx, vy)));
        assert_eq!(settings_window_of(&shell).is_on("vsync"), Some(false));

        // Resetting Display page in-game resets frame_rate_limit to Display
        // while keeping the disabled vsync toggle off both visually and in draft.
        let (rx, ry) = text_pos(settings_window_of(&shell), "EU4HARMONY_SETTINGS_RESET_PAGE");
        assert!(shell.event(&FixedMeasure, input::Event::Down(rx, ry)));
        assert_eq!(settings_window_of(&shell).is_on("vsync"), Some(false));
        assert_eq!(settings_window_of(&shell).is_enabled("vsync"), Some(false));
        let chosen = shell.modals.settings().unwrap().chosen();
        assert!(!chosen.vsync);
        assert_eq!(chosen.frame_rate_limit, FrameRateLimit::Display);
    }

    #[test]
    fn shell_reaps_async_dump_setup_and_disable_after_settings_closes() {
        let host =
            FakeHost { notice: Some(eu4_harmony_core_base::notice::Showing { number: 1, title: "First".into(), text: "Body".into() }), ..Default::default() };
        let mut shell = Shell::new(host);
        shell.sync_frame(1, Some(1), false, (1280.0, 720.0), 1.0);
        shell.tick(&FixedMeasure);

        let notice = &mut shell.notice.as_mut().unwrap().1;
        notice.x = 77.0;
        notice.y = 88.0;
        shell.host.notice = Some(eu4_harmony_core_base::notice::Showing { number: 1, title: "Updated".into(), text: "Body".into() });
        shell.tick(&FixedMeasure);
        let notice = &shell.notice.as_ref().unwrap().1;
        assert_eq!((notice.x, notice.y), (77.0, 88.0));
        assert_eq!(notice.title, "Updated");

        shell.open_settings(&FixedMeasure);
        shell.host.start_enable_dumps().unwrap();
        shell.close_settings();
        shell.host.dump_finished = Some((DumpAction::Enable, Ok(())));
        shell.tick(&FixedMeasure);
        assert!(shell.host.dump_pending().is_none());

        shell.open_settings(&FixedMeasure);
        let advanced = Page::ALL.iter().position(|&p| p == Page::Advanced).unwrap();
        let page = &settings_window_of(&shell).pages[advanced];
        assert!(has_status_text(page, "EU4HARMONY_DUMPS_CONFIGURED"));
        assert!(has_action_button(page, DISABLE_DUMPS));

        // Disabling transitions back to NotConfigured (Enable button shown).
        shell.host.start_disable_dumps().unwrap();
        shell.host.dump_finished = Some((DumpAction::Disable, Ok(())));
        shell.tick(&FixedMeasure);
        let page = &settings_window_of(&shell).pages[advanced];
        assert!(has_action_button(page, ENABLE_DUMPS));
    }

    #[test]
    fn shell_confirms_before_discarding_unsaved_settings_changes() {
        let mut shell = Shell::new(FakeHost::default());
        shell.sync_frame(1, Some(1), false, (1280.0, 720.0), 1.0);
        shell.open_settings(&FixedMeasure);

        // Clean settings close directly on Escape without a confirmation dialog.
        assert!(shell.event(&FixedMeasure, input::Event::Escape));
        assert!(shell.modals.is_empty());

        // Dirty settings prompt before closing; Keep editing preserves the draft, Discard closes.
        shell.open_settings(&FixedMeasure);
        let (sx, sy) = side_pos(settings_window_of(&shell), Page::Sound);
        assert!(shell.event(&FixedMeasure, input::Event::Down(sx, sy)));
        let (ml_x, ml_y) = text_pos(settings_window_of(&shell), "EU4HARMONY_SETTINGS_MUSIC_LOUDNESS");
        assert!(shell.event(&FixedMeasure, input::Event::Down(ml_x, ml_y)));

        assert!(shell.event(&FixedMeasure, input::Event::Escape));
        assert!(shell.modals.settings().is_some());
        assert_eq!(shell.modals.top_kind(), Some(ModalKind::DiscardPrompt));

        let (keep_x, keep_y) = text_pos(modal_window(&shell, ModalKind::DiscardPrompt).unwrap(), "EU4HARMONY_DISCARD_CANCEL");
        assert!(shell.event(&FixedMeasure, input::Event::Down(keep_x, keep_y)));
        assert_eq!(shell.modals.top_kind(), Some(ModalKind::Settings));
        assert_eq!(settings_window_of(&shell).is_on("music_loudness"), Some(!Settings::default().music_loudness));

        let (cancel_x, cancel_y) = text_pos(settings_window_of(&shell), "EU4HARMONY_SETTINGS_CANCEL");
        assert!(shell.event(&FixedMeasure, input::Event::Down(cancel_x, cancel_y)));
        assert_eq!(shell.modals.top_kind(), Some(ModalKind::DiscardPrompt));
        let (disc_x, disc_y) = text_pos(modal_window(&shell, ModalKind::DiscardPrompt).unwrap(), "EU4HARMONY_DISCARD_CONFIRM");
        assert!(shell.event(&FixedMeasure, input::Event::Down(disc_x, disc_y)));
        assert!(shell.modals.is_empty());
        assert!(shell.host.saved.is_empty());
    }

    #[test]
    fn shell_advanced_page_handles_remote_control_open_logs_and_in_game_locking() {
        let mut shell = Shell::new(FakeHost::default());
        shell.sync_frame(1, Some(1), false, (1280.0, 720.0), 1.0);
        shell.open_settings_at(&FixedMeasure, Some(Page::Advanced));

        let (logs_x, logs_y) = text_pos(settings_window_of(&shell), "EU4HARMONY_ADVANCED_OPEN_LOGS");
        assert!(shell.event(&FixedMeasure, input::Event::Down(logs_x, logs_y)));
        assert_eq!(shell.host.opened_logs, 1);

        // Enabling remote control requires restart and triggers the restart prompt on Save.
        let (rc_x, rc_y) = text_pos(settings_window_of(&shell), "EU4HARMONY_SETTINGS_REMOTE_CONTROL");
        assert!(shell.event(&FixedMeasure, input::Event::Down(rc_x, rc_y)));
        assert_eq!(settings_window_of(&shell).is_on("remote_control"), Some(true));
        assert_eq!(shell.modals.settings().unwrap().footer_notice_text(), "EU4HARMONY_SETTINGS_RESTART");
        let (sv_x, sv_y) = text_pos(settings_window_of(&shell), "EU4HARMONY_SETTINGS_SAVE");
        assert!(shell.event(&FixedMeasure, input::Event::Down(sv_x, sv_y)));
        assert_eq!(shell.modals.top_kind(), Some(ModalKind::RestartPrompt));
        assert!(shell.host.saved[0].0.remote_control);
        shell.modals.remove(ModalKind::RestartPrompt);

        // In-game: remote control toggle is locked, while Open log folder and dump controls remain usable.
        shell.sync_frame(20, None, true, (1280.0, 720.0), 1.0);
        shell.open_settings_at(&FixedMeasure, Some(Page::Advanced));
        let (rc_x, rc_y) = text_pos(settings_window_of(&shell), "EU4HARMONY_SETTINGS_REMOTE_CONTROL");
        assert_eq!(settings_window_of(&shell).tooltip_at(&FixedMeasure, rc_x, rc_y), Some(main_menu_only_tooltip()));
        assert!(shell.event(&FixedMeasure, input::Event::Down(rc_x, rc_y)));
        assert_eq!(settings_window_of(&shell).is_on("remote_control"), Some(true));
        let (logs_x, logs_y) = text_pos(settings_window_of(&shell), "EU4HARMONY_ADVANCED_OPEN_LOGS");
        assert!(shell.event(&FixedMeasure, input::Event::Down(logs_x, logs_y)));
        assert_eq!(shell.host.opened_logs, 2);
    }

    #[test]
    fn switching_language_previews_settings_immediately_and_saving_updates_all_framework_ui() {
        let initial = Settings { language: Some(Language::English), frame_rate_limit: FrameRateLimit::Hz(75), ..Settings::default() };
        let host = FakeHost {
            ui_language: Language::English,
            real_loc: true,
            current: initial.clone(),
            next: initial,
            notice_key: Some((1, "EU4HARMONY_NOTICE_TITLE", "EU4HARMONY_IRONMAN_SAVE_FAILED")),
            cards: vec![mods_window::Card {
                id: "rc".into(),
                name: "Regional Combat".into(),
                version: Some("1.0".into()),
                description: Some("RC_DESC".into()),
                permissions: Default::default(),
                data_folder: "data/rc".into(),
            }],
            ..FakeHost::default()
        };
        let en = |key: &str| loc::framework(Language::English, key, &[]);
        let zh = |key: &str| loc::framework(Language::SimpChinese, key, &[]);
        let mut shell = Shell::new(host);
        shell.sync_frame(1, Some(1), false, (1280.0, 720.0), 1.0);
        shell.tick(&FixedMeasure);
        assert_eq!(shell.notice.as_ref().unwrap().1.title, en("EU4HARMONY_NOTICE_TITLE"));
        assert!(matches!(shell.notice.as_ref().unwrap().1.body.as_slice(), [Widget::Label(t)] if *t == en("EU4HARMONY_IRONMAN_SAVE_FAILED")));

        // Open Settings, tweak Sound and Display (from custom 75 Hz to 60 Hz),
        // move the window, then switch language to Simplified Chinese.
        shell.open_settings(&FixedMeasure);
        {
            let w = settings_window_mut(&mut shell);
            w.x = 123.0;
            w.y = 45.0;
        }
        let (sx, sy) = side_pos(settings_window_of(&shell), Page::Sound);
        assert!(shell.event(&FixedMeasure, input::Event::Down(sx, sy)));
        let (ml_x, ml_y) = text_pos(settings_window_of(&shell), &en("EU4HARMONY_SETTINGS_MUSIC_LOUDNESS"));
        assert!(shell.event(&FixedMeasure, input::Event::Down(ml_x, ml_y)));

        let (dx, dy) = side_pos(settings_window_of(&shell), Page::Display);
        assert!(shell.event(&FixedMeasure, input::Event::Down(dx, dy)));
        let (fx, fy) = text_pos(settings_window_of(&shell), "60");
        assert!(shell.event(&FixedMeasure, input::Event::Down(fx, fy)));

        let (lx, ly) = side_pos(settings_window_of(&shell), Page::LanguageFonts);
        assert!(shell.event(&FixedMeasure, input::Event::Down(lx, ly)));
        let zh_idx = Language::ALL.iter().position(|&l| l == Language::SimpChinese).unwrap();
        shell.settings_chose(&FixedMeasure, "language", zh_idx);

        // Preview takes effect immediately on the entire settings window while
        // keeping window position and draft edits across pages; host ui_language
        // stays English until saved.
        assert_eq!(shell.display_language(), Language::SimpChinese);
        assert_eq!(shell.host.ui_language(), Language::English);
        assert_eq!(shell.modals.settings().unwrap().footer_notice_text(), zh("EU4HARMONY_SETTINGS_RESTART"));
        let w = settings_window_of(&shell);
        assert_eq!(w.title, zh("EU4HARMONY_SETTINGS_TITLE"));
        assert_eq!(w.side.as_ref().unwrap().items[0], zh("EU4HARMONY_SETTINGS_PAGE_LANGUAGE_FONTS"));
        assert_eq!((w.x, w.y), (123.0, 45.0));
        assert_eq!(w.is_on("music_loudness"), Some(false));

        // Cancelling opens the discard confirmation in the preview language;
        // confirming discards the preview and restores the display language.
        let (cx, cy) = text_pos(settings_window_of(&shell), &zh("EU4HARMONY_SETTINGS_CANCEL"));
        assert!(shell.event(&FixedMeasure, input::Event::Down(cx, cy)));
        let discard = modal_window(&shell, ModalKind::DiscardPrompt).expect("discard prompt shown");
        assert_eq!(discard.title, zh("EU4HARMONY_DISCARD_PROMPT_TITLE"));
        let (dc_x, dc_y) = text_pos(discard, &zh("EU4HARMONY_DISCARD_CONFIRM"));
        assert!(shell.event(&FixedMeasure, input::Event::Down(dc_x, dc_y)));
        assert!(shell.modals.is_empty());
        assert_eq!(shell.display_language(), Language::English);
        assert_eq!(shell.host.ui_language(), Language::English);
        assert!(shell.host.saved.is_empty());

        // Reopen, edit Sound + Display + Language, and save.
        shell.open_settings(&FixedMeasure);
        let (sx, sy) = side_pos(settings_window_of(&shell), Page::Sound);
        assert!(shell.event(&FixedMeasure, input::Event::Down(sx, sy)));
        let (ml_x, ml_y) = text_pos(settings_window_of(&shell), &en("EU4HARMONY_SETTINGS_MUSIC_LOUDNESS"));
        assert!(shell.event(&FixedMeasure, input::Event::Down(ml_x, ml_y)));
        let (dx, dy) = side_pos(settings_window_of(&shell), Page::Display);
        assert!(shell.event(&FixedMeasure, input::Event::Down(dx, dy)));
        let (fx, fy) = text_pos(settings_window_of(&shell), "60");
        assert!(shell.event(&FixedMeasure, input::Event::Down(fx, fy)));
        let (lx, ly) = side_pos(settings_window_of(&shell), Page::LanguageFonts);
        assert!(shell.event(&FixedMeasure, input::Event::Down(lx, ly)));
        shell.settings_chose(&FixedMeasure, "language", zh_idx);
        let (sv_x, sv_y) = text_pos(settings_window_of(&shell), &zh("EU4HARMONY_SETTINGS_SAVE"));
        assert!(shell.event(&FixedMeasure, input::Event::Down(sv_x, sv_y)));

        // Saved settings keep all draft edits; host UI language updated at once,
        // and the restart prompt is shown in the new language.
        assert_eq!(shell.host.ui_language(), Language::SimpChinese);
        assert_eq!(shell.host.saved.len(), 1);
        assert_eq!(shell.host.saved[0].0.language, Some(Language::SimpChinese));
        assert!(!shell.host.saved[0].0.music_loudness);
        assert_eq!(shell.host.saved[0].0.frame_rate_limit, FrameRateLimit::Hz(60));
        let prompt = modal_window(&shell, ModalKind::RestartPrompt).expect("restart prompt shown");
        assert_eq!(prompt.title, zh("EU4HARMONY_RESTART_PROMPT_TITLE"));
        assert!(matches!(prompt.body.as_slice(), [Widget::Label(t)] if *t == zh("EU4HARMONY_RESTART_PROMPT_BODY")));

        // Choosing "Restart later" leaves the corner bar, existing notice window,
        // and newly opened Mods window all in the new language.
        let (rl_x, rl_y) = text_pos(prompt, &zh("EU4HARMONY_RESTART_LATER"));
        assert!(shell.event(&FixedMeasure, input::Event::Down(rl_x, rl_y)));
        shell.tick(&FixedMeasure);
        assert_eq!(shell.notice.as_ref().unwrap().1.title, zh("EU4HARMONY_NOTICE_TITLE"));
        assert!(matches!(shell.notice.as_ref().unwrap().1.body.as_slice(), [Widget::Label(t)] if *t == zh("EU4HARMONY_IRONMAN_SAVE_FAILED")));
        let cmds = shell.commands(&FixedMeasure);
        assert!(cmds.iter().any(|c| matches!(c, Command::Text { text, .. } if *text == zh("EU4HARMONY_SETTINGS_BUTTON"))));
        assert!(cmds.iter().any(|c| matches!(c, Command::Text { text, .. } if *text == zh("EU4HARMONY_MODS_BUTTON"))));
        shell.open_mods(&FixedMeasure);
        let mods = modal_window(&shell, ModalKind::Mods).unwrap();
        assert_eq!(mods.title, zh("EU4HARMONY_MODS_TITLE"));
        assert!(has_status_text(&mods.body, "simp_chinese:rc:RC_DESC"));
    }

    #[test]
    fn narrow_screen_shrinks_settings_and_mods_so_save_and_close_stay_inside_viewport() {
        let mut shell = Shell::new(FakeHost::default());
        // 1280x720 at 2.0x GUI scale -> 640x360 effective GUI units.
        shell.sync_frame(1, Some(1), false, (1280.0, 720.0), 2.0);
        shell.open_settings(&FixedMeasure);
        let settings = settings_window_of(&shell);
        assert!(settings.width <= 640.0, "settings width {} must fit inside 640", settings.width);
        assert!(settings.x >= 0.0 && settings.x + settings.width <= 640.0);
        let (save_x, _save_y) = text_pos(settings, "EU4HARMONY_SETTINGS_SAVE");
        assert!(save_x > 0.0 && save_x < 640.0, "Save button at x={save_x} must stay clickable");

        // Growing back to 1080p restores the preferred 800-unit width.
        assert!(shell.sync_frame(2, Some(2), false, (1920.0, 1080.0), 1.0));
        shell.clamp_open_windows(&FixedMeasure);
        assert_eq!(settings_window_of(&shell).width, SETTINGS_WIDTH);

        // Leaving the main menu closes main-menu modals so MODAL does not leak into gameplay.
        shell.sync_frame(10, Some(2), false, (1920.0, 1080.0), 1.0);
        shell.tick(&FixedMeasure);
        assert!(!shell.modal());
    }

    #[test]
    fn opening_discard_prompt_cancels_in_progress_settings_drag() {
        let mut shell = Shell::new(FakeHost::default());
        shell.sync_frame(1, Some(1), false, (1920.0, 1080.0), 1.0);
        shell.open_settings(&FixedMeasure);
        // Make settings dirty on Display page, then start dragging the title bar.
        let (dx, dy) = side_pos(settings_window_of(&shell), Page::Display);
        assert!(shell.event(&FixedMeasure, input::Event::Down(dx, dy)));
        let (fx, fy) = text_pos(settings_window_of(&shell), "120");
        assert!(shell.event(&FixedMeasure, input::Event::Down(fx, fy)));
        assert!(shell.settings_dirty());
        let (wx, wy) = {
            let w = settings_window_of(&shell);
            (w.x, w.y)
        };
        assert!(shell.event(&FixedMeasure, input::Event::Down(wx + 40.0, wy + 12.0)));
        assert!(settings_window_of(&shell).is_dragging());

        // Press Esc while still holding the mouse button: discard prompt opens
        // and clears the drag so dismissing it by Esc does not leave drag stuck.
        assert!(shell.event(&FixedMeasure, input::Event::Escape));
        assert_eq!(shell.modals.top_kind(), Some(ModalKind::DiscardPrompt));
        assert!(!settings_window_of(&shell).is_dragging());
        assert!(shell.event(&FixedMeasure, input::Event::Up(wx + 40.0, wy + 12.0)));
        assert!(shell.event(&FixedMeasure, input::Event::Escape));
        assert_eq!(shell.modals.top_kind(), Some(ModalKind::Settings));
        assert!(shell.event(&FixedMeasure, input::Event::Move(wx + 200.0, wy + 150.0)));
        let w = settings_window_of(&shell);
        assert_eq!((w.x, w.y), (wx, wy));
    }

    #[test]
    fn update_notes_auto_show_waits_for_clear_main_menu_and_persists_toggle() {
        use crate::update_notes::{Highlight, LocalizedNotes, PendingUpdateNotes, VersionNotes};
        let mut host =
            FakeHost { real_loc: true, pending_update_notes: Some(PendingUpdateNotes { previous_seen: Some("1.0.1".into()) }), ..FakeHost::default() };
        host.update_notes.insert(
            Language::English,
            vec![
                VersionNotes {
                    version: env!("CARGO_PKG_VERSION").into(),
                    notes: LocalizedNotes {
                        summary: "English summary.".into(),
                        highlights: vec![Highlight { title: "Faster saves".into(), detail: "Saves are faster.".into() }],
                    },
                },
                VersionNotes {
                    version: "1.0.9".into(),
                    notes: LocalizedNotes {
                        summary: "Earlier release summary.".into(),
                        highlights: vec![Highlight { title: "Earlier fix".into(), detail: "Fixed something earlier.".into() }],
                    },
                },
            ],
        );
        host.update_notes.insert(
            Language::SimpChinese,
            vec![
                VersionNotes {
                    version: env!("CARGO_PKG_VERSION").into(),
                    notes: LocalizedNotes {
                        summary: "中文摘要。".into(),
                        highlights: vec![Highlight { title: "存档更快".into(), detail: "存档保存更迅速。".into() }],
                    },
                },
                VersionNotes {
                    version: "1.0.9".into(),
                    notes: LocalizedNotes {
                        summary: "上一版本中文摘要。".into(),
                        highlights: vec![Highlight { title: "早期修复".into(), detail: "修复了早期问题。".into() }],
                    },
                },
            ],
        );
        host.notice = Some(eu4_harmony_core_base::notice::Showing { number: 1, title: "Notice".into(), text: "Wait".into() });
        let mut shell = Shell::new(host);
        shell.sync_frame(1, Some(1), false, (1920.0, 1080.0), 1.0);
        shell.tick(&FixedMeasure);
        assert!(modal_window(&shell, ModalKind::UpdateNotes).is_none(), "notice blocks automatic update notes popup");
        assert!(shell.host.pending_update_notes.is_some(), "pending flag stays queued until shown");

        // Once the notice clears, the next main menu tick shows every missed release since 1.0.1.
        shell.host.notice = None;
        shell.tick(&FixedMeasure);
        assert_eq!(shell.modals.top_kind(), Some(ModalKind::UpdateNotes));
        assert!(shell.host.pending_update_notes.is_none());
        let auto_win = modal_window(&shell, ModalKind::UpdateNotes).unwrap();
        assert_eq!(auto_win.is_on(UPDATE_NOTES_AUTO_SHOW), Some(true));
        let headers: Vec<&str> = auto_win
            .body
            .iter()
            .filter_map(|w| match w {
                Widget::ReleaseHeader { summary, .. } => Some(summary.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(headers, vec!["English summary.", "Earlier release summary."]);
        assert!(auto_win.body.iter().any(|w| matches!(w, Widget::Divider)));

        // Toggling the footer switch persists immediately; Got it closes the modal.
        let toggle_label = loc::framework(Language::English, "EU4HARMONY_UPDATE_NOTES_AUTO_SHOW", &[]);
        let (tx, ty) = text_pos(modal_window(&shell, ModalKind::UpdateNotes).unwrap(), &toggle_label);
        assert!(shell.event(&FixedMeasure, input::Event::Down(tx, ty)));
        assert!(!shell.host.update_notes_auto_show);
        assert_eq!(modal_window(&shell, ModalKind::UpdateNotes).unwrap().is_on(UPDATE_NOTES_AUTO_SHOW), Some(false));

        let close_label = loc::framework(Language::English, "EU4HARMONY_UPDATE_NOTES_CLOSE", &[]);
        let (cx, cy) = text_pos(modal_window(&shell, ModalKind::UpdateNotes).unwrap(), &close_label);
        assert!(shell.event(&FixedMeasure, input::Event::Down(cx, cy)));
        assert!(shell.modals.is_empty());

        // Re-opening from Settings -> About respects language preview and shows recent releases.
        shell.open_settings(&FixedMeasure);
        let zh_idx = Language::ALL.iter().position(|&l| l == Language::SimpChinese).unwrap();
        shell.settings_chose(&FixedMeasure, "language", zh_idx);
        let (ax, ay) = side_pos(settings_window_of(&shell), Page::About);
        assert!(shell.event(&FixedMeasure, input::Event::Down(ax, ay)));
        let btn_label = loc::framework(Language::SimpChinese, "EU4HARMONY_ABOUT_UPDATE_NOTES", &[]);
        let (bx, by) = text_pos(settings_window_of(&shell), &btn_label);
        assert!(shell.event(&FixedMeasure, input::Event::Down(bx, by)));
        let notes_win = modal_window(&shell, ModalKind::UpdateNotes).unwrap();
        assert_eq!(notes_win.title, loc::framework(Language::SimpChinese, "EU4HARMONY_UPDATE_NOTES_TITLE", &[]));
        let zh_headers: Vec<&str> = notes_win
            .body
            .iter()
            .filter_map(|w| match w {
                Widget::ReleaseHeader { summary, .. } => Some(summary.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(zh_headers, vec!["中文摘要。", "上一版本中文摘要。"]);
        assert_eq!(notes_win.is_on(UPDATE_NOTES_AUTO_SHOW), Some(false));

        // Pressing Esc closes only the update notes modal and keeps Settings open with preview active.
        assert!(shell.event(&FixedMeasure, input::Event::Escape));
        assert_eq!(shell.modals.top_kind(), Some(ModalKind::Settings));
        assert_eq!(shell.display_language(), Language::SimpChinese);
    }

    #[test]
    fn pending_mouse_fast_path_packs_coords_flushes_with_current_scale_and_tracks_interactive_move() {
        for (x, y) in [(0.0f32, 0.0), (123.5, 456.25), (-42.75, -0.5), (3840.0, 2160.0)] {
            assert_eq!(unpack_f32_pair(pack_f32_pair(x, y)), (x, y));
        }

        let mut shell = Shell::new(FakeHost::default());
        shell.sync_frame(1, Some(1), false, (1920.0, 1080.0), 1.0);
        assert!(!shell.interactive_move());

        // Fast-path move records raw client pixels; flushing after a GUI scale
        // change converts using the live scale and clears the dirty flag.
        record_pending_mouse(300.0, 150.0);
        assert!(PENDING_MOUSE_DIRTY.load(Ordering::Acquire));
        shell.sync_frame(2, Some(2), false, (1920.0, 1080.0), 1.5);
        flush_pending_mouse(&mut shell);
        assert!(!PENDING_MOUSE_DIRTY.load(Ordering::Acquire));
        assert_eq!(shell.mouse, (200.0, 100.0));

        // A second flush when clean must not overwrite a direct move.
        shell.set_client_mouse(90.0, 45.0);
        flush_pending_mouse(&mut shell);
        assert_eq!(shell.mouse, (60.0, 30.0));

        // Moving onto the main-menu corner card through the pending fast path
        // makes `tooltip_content` suppress native tooltips once flushed, and a
        // subsequent click opens Settings and enables `interactive_move`.
        let w = |key: &str, args: &[(&str, &str)]| shell.host.words(key, args);
        let settings_item = corner(CornerContext::MainMenu, shell.screen, shell.host.install_channel(), &FixedMeasure, &w)
            .into_iter()
            .find(|item| item.opens == Opens::Settings)
            .expect("settings corner item");
        let cx = (settings_item.rect.x + settings_item.rect.w * 0.5) * shell.scale;
        let cy = (settings_item.rect.y + settings_item.rect.h * 0.5) * shell.scale;
        record_pending_mouse(cx, cy);
        flush_pending_mouse(&mut shell);
        assert!(shell.tooltip_content(&FixedMeasure).is_some());
        assert!(shell.event(&FixedMeasure, input::Event::Down(cx, cy)));
        assert!(shell.modal());
        assert!(shell.interactive_move());

        // Closing the modal returns `interactive_move` to false; a visible
        // notice sets it back to true until dismissed.
        assert!(shell.event(&FixedMeasure, input::Event::Escape));
        assert!(!shell.modal());
        assert!(!shell.interactive_move());

        shell.host.notice = Some(eu4_harmony_core_base::notice::Showing { number: 1, title: "Notice".into(), text: "Body".into() });
        shell.tick(&FixedMeasure);
        assert!(!shell.modal());
        assert!(shell.interactive_move());

        shell.host.notice = None;
        shell.tick(&FixedMeasure);
        assert!(!shell.interactive_move());
    }

    #[cfg(feature = "dev")]
    #[test]
    fn shell_debug_state_mirrors_modal_stack_precedence_and_notice_fallback() {
        use crate::update_notes::{Highlight, LocalizedNotes, VersionNotes};

        let mut host = FakeHost {
            notice: Some(eu4_harmony_core_base::notice::Showing { number: 1, title: "Notice Title".into(), text: "Body".into() }),
            ..FakeHost::default()
        };
        host.update_notes.insert(
            Language::English,
            vec![VersionNotes {
                version: env!("CARGO_PKG_VERSION").into(),
                notes: LocalizedNotes { summary: "Summary".into(), highlights: vec![Highlight { title: "One".into(), detail: "Detail".into() }] },
            }],
        );
        let mut shell = Shell::new(host);
        shell.sync_frame(1, Some(1), false, (1280.0, 720.0), 1.0);
        shell.tick(&FixedMeasure);

        // No modal open: corner bar items + notice window inspected.
        let s0 = shell.debug_state(&FixedMeasure);
        assert_eq!(s0.corner_context, "main_menu");
        assert_eq!(s0.active_modal, "none");
        assert_eq!(s0.settings_page, None);
        assert!(s0.notice_visible);
        assert_eq!(s0.notice_title.as_deref(), Some("Notice Title"));
        assert_eq!(s0.corner_items.len(), 3);
        assert!(s0.window.is_some());

        // Open Settings on About, then open Update Notes on top -> active_modal tracks top of ModalStack.
        shell.open_settings_at(&FixedMeasure, Some(Page::About));
        let s1 = shell.debug_state(&FixedMeasure);
        assert_eq!(s1.active_modal, "settings");
        assert_eq!(s1.settings_page.as_deref(), Some("about"));
        assert!(s1.corner_items.is_empty());

        shell.open_update_notes(&FixedMeasure, None);
        let s2 = shell.debug_state(&FixedMeasure);
        assert_eq!(s2.active_modal, "update_notes");
        assert_eq!(s2.settings_page.as_deref(), Some("about"));

        // Close update notes, dirty Settings, trigger discard prompt -> active_modal is discard_prompt.
        assert!(shell.event(&FixedMeasure, input::Event::Escape));
        let (sx, sy) = side_pos(settings_window_of(&shell), Page::Sound);
        assert!(shell.event(&FixedMeasure, input::Event::Down(sx, sy)));
        let (ml_x, ml_y) = text_pos(settings_window_of(&shell), "EU4HARMONY_SETTINGS_MUSIC_LOUDNESS");
        assert!(shell.event(&FixedMeasure, input::Event::Down(ml_x, ml_y)));
        assert!(shell.event(&FixedMeasure, input::Event::Escape));
        let s3 = shell.debug_state(&FixedMeasure);
        assert_eq!(s3.active_modal, "discard_prompt");
        assert_eq!(s3.settings_page.as_deref(), Some("sound"));

        // Dismiss discard prompt, toggle restart-requiring setting, save -> active_modal is restart_prompt.
        assert!(shell.event(&FixedMeasure, input::Event::Escape));
        let (ax, ay) = side_pos(settings_window_of(&shell), Page::Advanced);
        assert!(shell.event(&FixedMeasure, input::Event::Down(ax, ay)));
        let (rc_x, rc_y) = text_pos(settings_window_of(&shell), "EU4HARMONY_SETTINGS_REMOTE_CONTROL");
        assert!(shell.event(&FixedMeasure, input::Event::Down(rc_x, rc_y)));
        let (sv_x, sv_y) = text_pos(settings_window_of(&shell), "EU4HARMONY_SETTINGS_SAVE");
        assert!(shell.event(&FixedMeasure, input::Event::Down(sv_x, sv_y)));
        let s4 = shell.debug_state(&FixedMeasure);
        assert_eq!(s4.active_modal, "restart_prompt");
        assert_eq!(s4.settings_page, None);
    }

    #[test]
    fn peer_loader_prompt_queues_after_update_notes_dismisses_and_switches_with_confirmation() {
        let alpha = eu4_harmony_folders::peer_loaders::PeerLoader {
            product_name: "Alpha".into(),
            id: "alpha".into(),
            file_name: "version.dll.alpha".into(),
            path: std::path::PathBuf::from("version.dll.alpha"),
        };
        let beta = eu4_harmony_folders::peer_loaders::PeerLoader {
            product_name: "Beta".into(),
            id: "beta".into(),
            file_name: "version.dll.beta".into(),
            path: std::path::PathBuf::from("version.dll.beta"),
        };
        let mut host = FakeHost {
            peer_loaders: vec![alpha.clone(), beta.clone()],
            pending_peer_loader_prompt: Some(crate::peer_loaders::PendingPrompt { peers: vec![alpha.clone(), beta.clone()], selected: 1 }),
            pending_update_notes: Some(crate::update_notes::PendingUpdateNotes { previous_seen: None }),
            ..Default::default()
        };
        host.update_notes.insert(
            Language::English,
            vec![crate::update_notes::VersionNotes {
                version: env!("CARGO_PKG_VERSION").into(),
                notes: crate::update_notes::LocalizedNotes {
                    summary: "Summary".into(),
                    highlights: vec![crate::update_notes::Highlight { title: "T".into(), detail: "D".into() }],
                },
            }],
        );
        let mut shell = Shell::new(host);
        shell.sync_frame(1, Some(1), false, (1280.0, 720.0), 1.0);
        shell.tick(&FixedMeasure);
        // Update notes takes precedence so two startup modals never overlap.
        assert_eq!(shell.modals.top_kind(), Some(ModalKind::UpdateNotes));

        // Closing update notes reveals the one-time peer loader prompt on the
        // next tick, pre-selecting index 1 ("Beta").
        assert!(shell.event(&FixedMeasure, input::Event::Escape));
        shell.tick(&FixedMeasure);
        assert_eq!(shell.modals.top_kind(), Some(ModalKind::PeerLoaderPrompt));

        // Clicking Switch opens the confirmation window for Beta without dismissing the prompt.
        let (sx, sy) = text_pos(modal_window(&shell, ModalKind::PeerLoaderPrompt).unwrap(), "EU4HARMONY_PEER_LOADER_SWITCH");
        assert!(shell.event(&FixedMeasure, input::Event::Down(sx, sy)));
        assert_eq!(shell.modals.top_kind(), Some(ModalKind::SwitchLoaderConfirm));
        assert!(shell.host.dismissed_peer_loaders.is_empty());
        let _ = text_pos(modal_window(&shell, ModalKind::SwitchLoaderConfirm).unwrap(), "EU4HARMONY_PEER_LOADER_CONFIRM_ACTION LOADER=Beta");

        // Cancelling confirmation returns to the prompt.
        let (cx, cy) = text_pos(modal_window(&shell, ModalKind::SwitchLoaderConfirm).unwrap(), "EU4HARMONY_PEER_LOADER_CONFIRM_CANCEL");
        assert!(shell.event(&FixedMeasure, input::Event::Down(cx, cy)));
        assert_eq!(shell.modals.top_kind(), Some(ModalKind::PeerLoaderPrompt));

        // Choosing Alpha in the prompt dropdown switches the target to Alpha.
        let (dx, dy) = text_pos(modal_window(&shell, ModalKind::PeerLoaderPrompt).unwrap(), "Beta");
        assert!(shell.event(&FixedMeasure, input::Event::Down(dx, dy)));
        let (ox, oy) = text_pos(modal_window(&shell, ModalKind::PeerLoaderPrompt).unwrap(), "Alpha");
        assert!(shell.event(&FixedMeasure, input::Event::Down(ox, oy)));
        let (sx, sy) = text_pos(modal_window(&shell, ModalKind::PeerLoaderPrompt).unwrap(), "EU4HARMONY_PEER_LOADER_SWITCH");
        assert!(shell.event(&FixedMeasure, input::Event::Down(sx, sy)));
        let _ = text_pos(modal_window(&shell, ModalKind::SwitchLoaderConfirm).unwrap(), "EU4HARMONY_PEER_LOADER_CONFIRM_ACTION LOADER=Alpha");
        assert!(shell.event(&FixedMeasure, input::Event::Escape));
        assert_eq!(shell.modals.top_kind(), Some(ModalKind::PeerLoaderPrompt));

        // Clicking Stay persists dismissal for all detected peer loaders and closes.
        let (stx, sty) = text_pos(modal_window(&shell, ModalKind::PeerLoaderPrompt).unwrap(), "EU4HARMONY_PEER_LOADER_STAY");
        assert!(shell.event(&FixedMeasure, input::Event::Down(stx, sty)));
        assert!(shell.modals.is_empty());
        assert_eq!(shell.host.dismissed_peer_loaders, vec![vec!["alpha".to_string(), "beta".to_string()]]);

        // Opening Settings -> Advanced shows the switcher; choosing Beta does not
        // dirty Settings, and selection survives language preview and Reset page.
        shell.open_settings_at(&FixedMeasure, Some(Page::Advanced));
        let (dx, dy) = text_pos(settings_window_of(&shell), "Alpha");
        assert!(shell.event(&FixedMeasure, input::Event::Down(dx, dy)));
        let (ox, oy) = text_pos(settings_window_of(&shell), "Beta");
        assert!(shell.event(&FixedMeasure, input::Event::Down(ox, oy)));
        assert!(!shell.modals.settings().unwrap().is_dirty());
        assert_eq!(shell.modals.settings().unwrap().selected_peer_loader().map(|p| p.id.as_str()), Some("beta"));

        // Resetting Advanced page keeps the peer-loader selection intact.
        let (rx, ry) = text_pos(settings_window_of(&shell), "EU4HARMONY_SETTINGS_RESET_PAGE");
        assert!(shell.event(&FixedMeasure, input::Event::Down(rx, ry)));
        assert_eq!(shell.modals.settings().unwrap().selected_peer_loader().map(|p| p.id.as_str()), Some("beta"));

        // Switching language preview on LanguageFonts and returning preserves selection and dirty state.
        let (lx, ly) = side_pos(settings_window_of(&shell), Page::LanguageFonts);
        assert!(shell.event(&FixedMeasure, input::Event::Down(lx, ly)));
        let korean = Language::ALL.iter().position(|&l| l == Language::Korean).unwrap();
        shell.settings_chose(&FixedMeasure, "language", korean);
        assert!(shell.modals.settings().unwrap().is_dirty());
        let (adv_x, adv_y) = side_pos(settings_window_of(&shell), Page::Advanced);
        assert!(shell.event(&FixedMeasure, input::Event::Down(adv_x, adv_y)));
        assert_eq!(shell.modals.settings().unwrap().selected_peer_loader().map(|p| p.id.as_str()), Some("beta"));

        // Clicking Switch opens confirmation for Beta; cancelling keeps dirty Settings intact.
        let (asx, asy) = text_pos(settings_window_of(&shell), "korean:EU4HARMONY_PEER_LOADER_SWITCH");
        assert!(shell.event(&FixedMeasure, input::Event::Down(asx, asy)));
        assert_eq!(shell.modals.top_kind(), Some(ModalKind::SwitchLoaderConfirm));
        let (cx, cy) = text_pos(modal_window(&shell, ModalKind::SwitchLoaderConfirm).unwrap(), "korean:EU4HARMONY_PEER_LOADER_CONFIRM_CANCEL");
        assert!(shell.event(&FixedMeasure, input::Event::Down(cx, cy)));
        assert_eq!(shell.modals.top_kind(), Some(ModalKind::Settings));
        assert!(shell.modals.settings().unwrap().is_dirty());

        // Retrying Switch handles failure inline and closes Settings cleanly on success.
        let (asx, asy) = text_pos(settings_window_of(&shell), "korean:EU4HARMONY_PEER_LOADER_SWITCH");
        assert!(shell.event(&FixedMeasure, input::Event::Down(asx, asy)));
        shell.host.switch_peer_error = Some("folder read-only".into());
        let (ax, ay) = text_pos(modal_window(&shell, ModalKind::SwitchLoaderConfirm).unwrap(), "korean:EU4HARMONY_PEER_LOADER_CONFIRM_ACTION LOADER=Beta");
        assert!(shell.event(&FixedMeasure, input::Event::Down(ax, ay)));
        assert_eq!(shell.modals.top_kind(), Some(ModalKind::SwitchLoaderConfirm));
        assert!(modal_window(&shell, ModalKind::SwitchLoaderConfirm)
            .unwrap()
            .body
            .iter()
            .any(|w| matches!(w, Widget::Label(s) if s.contains("folder read-only"))));

        shell.host.switch_peer_error = None;
        let (ax, ay) = text_pos(modal_window(&shell, ModalKind::SwitchLoaderConfirm).unwrap(), "korean:EU4HARMONY_PEER_LOADER_CONFIRM_ACTION LOADER=Beta");
        assert!(shell.event(&FixedMeasure, input::Event::Down(ax, ay)));
        assert!(shell.modals.is_empty());
        assert_eq!(shell.host.switched_peer_loaders, vec!["Beta".to_string()]);
    }

    #[test]
    fn peer_loader_prompt_escape_dismisses_and_leaving_main_menu_evicts_without_dismissing() {
        let alpha = eu4_harmony_folders::peer_loaders::PeerLoader {
            product_name: "Alpha".into(),
            id: "alpha".into(),
            file_name: "version.dll.alpha".into(),
            path: std::path::PathBuf::from("version.dll.alpha"),
        };

        // Pressing Escape on the one-time prompt dismisses it persistently.
        let mut escaped = Shell::new(FakeHost {
            peer_loaders: vec![alpha.clone()],
            pending_peer_loader_prompt: Some(crate::peer_loaders::PendingPrompt { peers: vec![alpha.clone()], selected: 0 }),
            ..Default::default()
        });
        escaped.sync_frame(1, Some(1), false, (1280.0, 720.0), 1.0);
        escaped.tick(&FixedMeasure);
        assert_eq!(escaped.modals.top_kind(), Some(ModalKind::PeerLoaderPrompt));
        assert!(escaped.event(&FixedMeasure, input::Event::Escape));
        assert!(escaped.modals.is_empty());
        assert_eq!(escaped.host.dismissed_peer_loaders, vec![vec!["alpha".to_string()]]);

        // Leaving the main menu evicts both prompt and confirmation without persisting dismissal.
        let mut leaving = Shell::new(FakeHost {
            peer_loaders: vec![alpha.clone()],
            pending_peer_loader_prompt: Some(crate::peer_loaders::PendingPrompt { peers: vec![alpha], selected: 0 }),
            ..Default::default()
        });
        leaving.sync_frame(1, Some(1), false, (1280.0, 720.0), 1.0);
        leaving.tick(&FixedMeasure);
        let (sx, sy) = text_pos(modal_window(&leaving, ModalKind::PeerLoaderPrompt).unwrap(), "EU4HARMONY_PEER_LOADER_SWITCH");
        assert!(leaving.event(&FixedMeasure, input::Event::Down(sx, sy)));
        assert_eq!(leaving.modals.top_kind(), Some(ModalKind::SwitchLoaderConfirm));
        leaving.sync_frame(10, Some(1), false, (1280.0, 720.0), 1.0);
        leaving.tick(&FixedMeasure);
        assert!(leaving.modals.is_empty());
        assert!(leaving.host.dismissed_peer_loaders.is_empty());
    }

    #[test]
    fn advanced_peer_loader_controls_are_hidden_without_peers_and_disabled_in_game() {
        // Without peer loaders, Settings -> Advanced shows no peer-loader widgets.
        let mut no_peers = Shell::new(FakeHost::default());
        no_peers.sync_frame(1, Some(1), false, (1280.0, 720.0), 1.0);
        no_peers.open_settings_at(&FixedMeasure, Some(Page::Advanced));
        let adv_body = &settings_window_of(&no_peers).body;
        assert!(has_action_button(adv_body, OPEN_LOGS));
        assert!(!has_action_button(adv_body, ADV_PEER_LOADER_SWITCH));

        // In-game with peer loaders present, the controls render disabled and clicks do nothing.
        let alpha = eu4_harmony_folders::peer_loaders::PeerLoader {
            product_name: "Alpha".into(),
            id: "alpha".into(),
            file_name: "version.dll.alpha".into(),
            path: std::path::PathBuf::from("version.dll.alpha"),
        };
        let mut in_game = Shell::new(FakeHost { peer_loaders: vec![alpha], ..Default::default() });
        in_game.sync_frame(1, None, true, (1280.0, 720.0), 1.0);
        in_game.open_settings_at(&FixedMeasure, Some(Page::Advanced));
        let (asx, asy) = text_pos(settings_window_of(&in_game), "EU4HARMONY_PEER_LOADER_SWITCH");
        assert!(in_game.event(&FixedMeasure, input::Event::Down(asx, asy)));
        assert_eq!(in_game.modals.top_kind(), Some(ModalKind::Settings));
    }
}
