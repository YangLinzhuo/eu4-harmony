//! Framework settings (GLOSSARY): the player's choices for the framework,
//! kept in `eu4-harmony/settings.txt` under the user directory and written the
//! way the game writes its own `settings.txt`. They are read once at startup.
//! A change to the language or the fonts takes effect at the next start.
//!
//! Every other setting is declared once, in [`SETTINGS`]: its key in the
//! file, its default, the page and widget it shows as in the settings window,
//! when a change to it takes effect, and which part of the framework is told.
//! The file, the settings window and what is applied at startup and on a
//! save all follow from that table, so a new setting is one row of it (and
//! one field of [`Settings`], its default, and its words in the localisation).
//!
//! A font the player has not chosen follows the player language: it is the
//! first installed of the language's [`defaults`], and is not written to the
//! file, so that it changes with the language.
use eu4_harmony_loc::Language;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

/// The weight a font's regular face has.
pub const REGULAR: u16 = 400;

/// Default per-role font size scale, in percent (`100` = 1.0×).
pub const DEFAULT_FONT_SIZE: u16 = 100;
/// Minimum and maximum UI font size scale (body, heading, console), in percent.
pub const FONT_SIZE_MIN: u16 = 75;
pub const FONT_SIZE_MAX: u16 = 135;
/// Minimum and maximum map font size scale, in percent.
pub const MAP_FONT_SIZE_MIN: u16 = 50;
pub const MAP_FONT_SIZE_MAX: u16 = 150;
/// Step size used by the settings UI font-size stepper, in percent.
pub const FONT_SIZE_STEP: u16 = 5;

/// A system font in one weight (GLOSSARY): what text asks to be drawn in.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Face {
    pub family: String,
    /// From 1 to 999; see [`REGULAR`].
    pub weight: u16,
}

/// How text of a role is drawn in the game: the game's own bitmap fonts, or a
/// system font in one weight.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DrawnFont {
    GameOriginal,
    System(Face),
}

impl Face {
    pub fn new(family: impl Into<String>, weight: u16) -> Self {
        Self { family: family.into(), weight }
    }

    pub fn regular(family: impl Into<String>) -> Self {
        Self::new(family, REGULAR)
    }
}

impl std::fmt::Display for Face {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?} {}", self.family, self.weight)
    }
}

/// The valid range of a frame rate limit, in frames a second.
pub const FRAME_RATE_BOUNDS: std::ops::RangeInclusive<u32> = 24..=1000;

/// The preset frame rates offered on the Display page's choice bar.
pub const FRAME_RATE_PRESETS: [u32; 7] = [30, 60, 90, 120, 144, 165, 240];

/// What caps the drawing thread's pace (GLOSSARY).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FrameRateLimit {
    /// The refresh rate of the display showing the game's window.
    #[default]
    Display,
    /// At most this many frames a second, within [`FRAME_RATE_BOUNDS`].
    Hz(u32),
    /// No limit beyond Direct3D's Present.
    Unlimited,
}

/// The frame rate choices offered in the settings window, in ascending
/// order followed by [`FrameRateLimit::Unlimited`], and which index shows
/// `chosen` (`Display` selects `display_hz`): [`FRAME_RATE_PRESETS`] plus
/// `display_hz` and `chosen` when `Hz` is in [`FRAME_RATE_BOUNDS`] and not
/// already among them.
pub fn frame_rate_choices(chosen: FrameRateLimit, display_hz: u32) -> (Vec<FrameRateLimit>, usize) {
    let display = if FRAME_RATE_BOUNDS.contains(&display_hz) { display_hz } else { 60 };
    let mut rates = FRAME_RATE_PRESETS.to_vec();
    if !rates.contains(&display) {
        rates.push(display);
    }
    if let FrameRateLimit::Hz(rate) = chosen {
        if FRAME_RATE_BOUNDS.contains(&rate) && !rates.contains(&rate) {
            rates.push(rate);
        }
    }
    rates.sort_unstable();
    rates.dedup();
    let mut choices: Vec<FrameRateLimit> = rates.into_iter().map(FrameRateLimit::Hz).collect();
    choices.push(FrameRateLimit::Unlimited);
    let selected = match chosen {
        FrameRateLimit::Unlimited => choices.len() - 1,
        FrameRateLimit::Hz(rate) if FRAME_RATE_BOUNDS.contains(&rate) => choices.iter().position(|&c| c == FrameRateLimit::Hz(rate)).unwrap_or(0),
        _ => choices.iter().position(|&c| c == FrameRateLimit::Hz(display)).unwrap_or(0),
    };
    (choices, selected)
}

/// The valid range of map zoom smoothing, in percent (`0` snaps in one frame,
/// `100` is a 200 ms exponential time constant).
pub const ZOOM_SMOOTHING_BOUNDS: std::ops::RangeInclusive<u32> = 0..=100;
/// Default map zoom smoothing (`50%`, 100 ms exponential time constant).
pub const DEFAULT_ZOOM_SMOOTHING: u32 = 50;

/// The valid range of map zoom step in hundredths of the per-notch height
/// ratio (`105` = `1.05×`, `200` = `2.00×`).
pub const ZOOM_STEP_BOUNDS: std::ops::RangeInclusive<u32> = 105..=200;
/// Default map zoom step (`130` = `1.30×` per wheel notch).
pub const DEFAULT_ZOOM_STEP: u32 = 130;

/// What a mouse-wheel map zoom stays centered on while zooming in or out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ZoomCenter {
    /// Keep the hovered map point pinned under the mouse cursor.
    #[default]
    Cursor,
    /// Zoom vertically around the center of the screen.
    Screen,
}

impl ZoomCenter {
    /// Choices offered on the Display page's choice bar, left to right.
    pub const ALL: [Self; 2] = [Self::Cursor, Self::Screen];

    /// Index of `self` in [`Self::ALL`].
    pub const fn choice_index(self) -> usize {
        match self {
            Self::Cursor => 0,
            Self::Screen => 1,
        }
    }

    /// Choice at `index` in [`Self::ALL`].
    pub fn from_choice_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }
}

/// Minimum and maximum finite game speeds accepted from `settings.txt`, in
/// days per second.
pub const GAME_SPEED_MIN_DAYS_PER_SEC: f32 = 0.01;
pub const GAME_SPEED_MAX_DAYS_PER_SEC: f32 = 1000.0;

/// Piecewise-increasing presets offered by each game-speed slider, in days per
/// second; the final slider step (`GAME_SPEED_PRESETS.len()`) is
/// [`GameSpeed::Unlimited`].
pub const GAME_SPEED_PRESETS: [f32; 21] = [0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 2.5, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0, 12.0, 15.0, 20.0, 25.0, 30.0, 40.0, 50.0, 60.0];

/// Vanilla speeds 1..=5 in days per second (`0.5, 1, 2, 5, unlimited`).
pub const DEFAULT_GAME_SPEEDS: [GameSpeed; 5] =
    [GameSpeed::days_per_second(0.5), GameSpeed::days_per_second(1.0), GameSpeed::days_per_second(2.0), GameSpeed::days_per_second(5.0), GameSpeed::Unlimited];

/// Target pace of one game speed level (speeds 1 to 5).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GameSpeed {
    /// Target days per second, stored as canonical positive finite `f32::to_bits()`.
    DaysPerSecond(u32),
    /// No artificial day-interval limit (vanilla speed 5).
    Unlimited,
}

impl std::fmt::Debug for GameSpeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            Self::DaysPerSecond(bits) => write!(f, "DaysPerSecond({})", f32::from_bits(bits)),
            Self::Unlimited => f.write_str("Unlimited"),
        }
    }
}

impl GameSpeed {
    /// Constructs a finite speed from a positive finite rate in days per second.
    pub const fn days_per_second(rate: f32) -> Self {
        Self::DaysPerSecond(rate.to_bits())
    }

    /// Finite days per second, or `None` for [`Self::Unlimited`].
    pub fn rate(self) -> Option<f32> {
        match self {
            Self::DaysPerSecond(bits) => Some(f32::from_bits(bits)),
            Self::Unlimited => None,
        }
    }

    /// Formats a finite rate as a compact decimal string (e.g. `0.25`, `1`, `5`).
    pub fn format_rate(rate: f32) -> String {
        format!("{rate}")
    }

    /// Whether `self` matches one of [`GAME_SPEED_PRESETS`] (or is unlimited).
    pub fn is_preset(self) -> bool {
        match self {
            Self::Unlimited => true,
            Self::DaysPerSecond(bits) => {
                let rate = f32::from_bits(bits);
                GAME_SPEED_PRESETS.iter().any(|&p| (p - rate).abs() <= 1e-6)
            }
        }
    }

    /// Index on the `0..=GAME_SPEED_PRESETS.len()` game-speed slider.
    /// Non-preset finite rates snap to the nearest preset in log-space.
    pub fn slider_index(self) -> u32 {
        match self {
            Self::Unlimited => GAME_SPEED_PRESETS.len() as u32,
            Self::DaysPerSecond(bits) => {
                let rate = f32::from_bits(bits);
                if let Some(exact) = GAME_SPEED_PRESETS.iter().position(|&p| (p - rate).abs() <= 1e-6) {
                    return exact as u32;
                }
                let log_rate = rate.ln();
                GAME_SPEED_PRESETS
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| (a.ln() - log_rate).abs().total_cmp(&(b.ln() - log_rate).abs()))
                    .map_or(0, |(idx, _)| idx as u32)
            }
        }
    }

    /// Speed for slider step `index` (`0..=GAME_SPEED_PRESETS.len()`).
    pub fn from_slider_index(index: u32) -> Self {
        GAME_SPEED_PRESETS.get(index as usize).copied().map_or(Self::Unlimited, Self::days_per_second)
    }
}

fn format_percent(value: u32) -> String {
    format!("{value}%")
}

fn format_ratio(value: u32) -> String {
    format!("{:.2}×", value as f32 / 100.0)
}

/// The framework settings. Each field after the fonts is kept by a row of
/// [`SETTINGS`], which the file, the settings window and what is applied
/// follow; its default is [`Settings::default`]'s.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// The player language (GLOSSARY); None in a file from before it was
    /// chosen, which [`load`] fills in.
    pub language: Option<Language>,
    /// The system font and weight chosen for body text (GLOSSARY), which the
    /// framework UI draws with too; None to follow the language.
    pub body_font: Option<Face>,
    /// The system font and weight chosen for headings (GLOSSARY).
    pub heading_font: Option<Face>,
    /// The system font and weight chosen for names on the map.
    pub map_font: Option<Face>,
    /// The system font and weight chosen for the game console (GLOSSARY).
    pub console_font: Option<Face>,
    /// Per-role system font size scales, in percent (`Role::size_bounds`,
    /// `DEFAULT_FONT_SIZE` = 100%).
    pub body_size: u16,
    pub heading_size: u16,
    pub map_size: u16,
    pub console_size: u16,
    /// Whether system glyphs on the map get the outline the map font's own
    /// glyphs have.
    pub map_outline: bool,
    /// Whether returning to the main menu is an in-process return (GLOSSARY)
    /// rather than a restart (ADR return-to-the-main-menu-in-process).
    pub return_without_restart: bool,
    /// Whether an in-game load in ironman writes the ironman exit save first;
    /// without it, loading the same save again is an undo
    /// (ADR in-game-load-in-ironman).
    pub save_ironman_before_load: bool,
    /// Target pace of game speeds 1 to 5, in days per second or unlimited.
    pub game_speed_1: GameSpeed,
    pub game_speed_2: GameSpeed,
    pub game_speed_3: GameSpeed,
    pub game_speed_4: GameSpeed,
    pub game_speed_5: GameSpeed,
    /// Whether a game that is not ironman can earn achievements
    /// (ADR achievement-rules-can-be-relaxed).
    pub achievements_outside_ironman: bool,
    /// Whether achievements can be earned with a game checksum (GLOSSARY)
    /// that is not vanilla's (ADR achievement-rules-can-be-relaxed).
    pub achievements_with_changed_checksum: bool,
    /// The frame rate limit for the drawing thread (GLOSSARY): the display's
    /// refresh rate, a chosen cap in frames a second, or unlimited.
    pub frame_rate_limit: FrameRateLimit,
    /// Whether Direct3D presentation synchronizes with vertical blank (VSync).
    /// Stored in the game's own `pdx_settings.txt` / `settings.txt`
    /// ([`Storage::Game`]); hydrated from the game at startup and saved back
    /// through the game when changed in the main menu. Takes effect at the
    /// next start.
    pub vsync: bool,
    /// How smooth the camera glide is during mouse-wheel map zoom (`0..=100`).
    pub zoom_smoothing: u32,
    /// How much one mouse-wheel notch scales the camera's height above the map,
    /// in hundredths of the ratio (`105..=200` for `1.05×..=2.00×`).
    pub zoom_step: u32,
    /// What zooming in with the mouse wheel stays centered on (`cursor` or `screen`).
    pub zoom_in_center: ZoomCenter,
    /// What zooming out with the mouse wheel stays centered on (`cursor` or `screen`).
    pub zoom_out_center: ZoomCenter,
    /// Whether tall panels and cramped trade columns adapt to the live logical
    /// screen height at startup.
    pub responsive_ui: bool,
    /// Whether top-level pop-up windows are clamped inside the live logical
    /// viewport and below the top bar when shown.
    pub clamp_popups: bool,
    /// Whether external HD UI texture packs replace 1× UI textures at `gui_scale > 1.0`.
    pub hd_ui_textures: bool,
    /// Whether every track is brought to the same loudness (GLOSSARY:
    /// Loudness normalization; docs/game/program/loading.md).
    pub music_loudness: bool,
    /// Whether quiet and loud passages of the music are brought closer
    /// (GLOSSARY: Music leveling).
    pub music_leveling: bool,
    /// Whether the remote-control named pipe opens at startup
    /// (ADR remote-control-is-opt-in).
    pub remote_control: bool,
}

/// A framework setting the settings window shows as a toggle or a choice
/// bar, declared once; [`SETTINGS`] holds them all.
pub struct Setting {
    /// Its key in the settings file, which is also its widget's id in the
    /// settings window.
    pub key: &'static str,
    /// The settings window's page it shows on.
    pub page: Page,
    /// How it shows there, and the field of [`Settings`] that keeps it.
    pub shows: Shows,
    /// When a change to it takes effect.
    pub effect: Effect,
    /// Where this setting is persisted on disk.
    pub storage: Storage,
}

/// Where a [`Setting`] is persisted on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Storage {
    /// Stored in Harmony's own `eu4-harmony/settings.txt`.
    Harmony,
    /// Stored in the game's own settings (`pdx_settings.txt` and
    /// `settings.txt`): hydrated from the game at startup, omitted from
    /// `eu4-harmony/settings.txt`, and saved back through the game when
    /// changed in the main menu.
    Game,
}

/// A field of [`Settings`], read and written.
#[derive(Clone, Copy)]
pub struct Field<T> {
    pub get: fn(&Settings) -> T,
    pub set: fn(&mut Settings, T),
}

/// The [`Field`] of [`Settings`] named `$name`.
macro_rules! field {
    ($name:ident) => {
        Field { get: |s| s.$name, set: |s, v| s.$name = v }
    };
}

/// How a [`Setting`] shows in the settings window, and how the file keeps it.
#[derive(Clone, Copy)]
pub enum Shows {
    /// A toggle (GLOSSARY) with the words of `label`; `yes` or `no` in the
    /// file.
    Toggle { label: &'static str, field: Field<bool> },
    /// The frame rate limit's choice bar (GLOSSARY), with the words of
    /// `label` above it and `unlimited_tooltip` on its final choice; its
    /// number or `unlimited` in the file when chosen, omitted when following
    /// the display's refresh rate.
    FrameRate { label: &'static str, unlimited_tooltip: &'static str, field: Field<FrameRateLimit> },
    /// A slider on `min..=max` with `label` above it and `format(value)` on
    /// its right; in the file, `scale == 1` writes the integer (`50`) and
    /// `scale == 100` writes hundredths (`1.30`).
    Slider { label: &'static str, min: u32, max: u32, scale: u32, format: fn(u32) -> String, field: Field<u32> },
    /// A choice bar picking between [`ZoomCenter::Cursor`] and [`ZoomCenter::Screen`]
    /// (`cursor` or `screen` in the file).
    ZoomCenter { label: &'static str, field: Field<ZoomCenter> },
    /// A piecewise-preset slider for one game speed level (days per second or
    /// `unlimited` in the file).
    GameSpeed { label: &'static str, field: Field<GameSpeed> },
}

/// When a change to a [`Setting`] made in the settings window takes effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// At the next start: this session keeps what it started with. Editable
    /// only from the main menu.
    NextStart,
    /// For the next session started or loaded: applied when saved from the
    /// main menu, and disabled during a session so live session state stays
    /// consistent.
    NextSession { tells: Option<Listener> },
    /// Immediately when saved, both in the main menu and during a session:
    /// [`current`] has it from then on, and `tells` is told then, and at
    /// startup. A setting no part is told of is read from [`current`] where
    /// it is used.
    WhenSaved { tells: Option<Listener> },
}

/// A part of the framework that is told the settings it runs with, at startup
/// and whenever settings are saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listener {
    /// The game speed pacing and speed-linked animation/frame-check thresholds.
    GameSpeed,
    /// The achievement rules.
    Achievements,
    /// The music's loudness.
    Sound,
    /// The drawing thread.
    Drawing,
    /// The map camera's wheel zoom.
    CameraZoom,
    /// Responsive UI runtime popup viewport clamping.
    ResponsiveUi,
}

static LISTENER_HOOK: OnceLock<fn(Listener, &Settings)> = OnceLock::new();
static GAME_SETTINGS_SAVER: OnceLock<fn(&Settings) -> crate::Result<()>> = OnceLock::new();

pub fn set_listener(hook: fn(Listener, &Settings)) {
    let _ = LISTENER_HOOK.set(hook);
}

/// Registers the hook that persists [`Storage::Game`] settings back into the
/// game's own settings when saved from the main menu.
pub fn set_game_settings_saver(hook: fn(&Settings) -> crate::Result<()>) {
    let _ = GAME_SETTINGS_SAVER.set(hook);
}

impl Listener {
    fn tell(self, settings: &Settings) {
        if let Some(hook) = LISTENER_HOOK.get() {
            hook(self, settings);
        }
    }
}

/// The settings window's pages, in the order its side list shows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    LanguageFonts,
    Sessions,
    GameSpeed,
    Achievements,
    Display,
    Sound,
    Advanced,
    /// The framework's version, where to report a problem, and the
    /// troubleshooting files; no settings.
    About,
}

impl Page {
    pub const ALL: [Page; 8] =
        [Page::LanguageFonts, Page::Sessions, Page::GameSpeed, Page::Achievements, Page::Display, Page::Sound, Page::Advanced, Page::About];

    /// Whether the player can use or change this page during a session.
    ///
    /// An editable page may still contain individual main-menu-only settings
    /// (for example `vsync` on [`Page::Display`]); check
    /// [`Setting::editable_in_game`] per row.
    pub fn editable_in_game(self) -> bool {
        !matches!(self, Page::LanguageFonts | Page::Achievements | Page::Advanced)
    }

    /// The key of its name in the side list.
    pub fn title(self) -> &'static str {
        match self {
            Page::LanguageFonts => "EU4HARMONY_SETTINGS_PAGE_LANGUAGE_FONTS",
            Page::Sessions => "EU4HARMONY_SETTINGS_PAGE_SESSIONS",
            Page::GameSpeed => "EU4HARMONY_SETTINGS_PAGE_GAME_SPEED",
            Page::Achievements => "EU4HARMONY_SETTINGS_PAGE_ACHIEVEMENTS",
            Page::Display => "EU4HARMONY_SETTINGS_PAGE_DISPLAY",
            Page::Sound => "EU4HARMONY_SETTINGS_PAGE_SOUND",
            Page::Advanced => "EU4HARMONY_SETTINGS_PAGE_ADVANCED",
            Page::About => "EU4HARMONY_SETTINGS_PAGE_ABOUT",
        }
    }
}

/// Every [`Setting`], in the order the file writes them and each page of
/// the settings window shows them; those on the language and fonts page show
/// after the map's font. Their defaults are [`Settings::default`]'s.
pub static SETTINGS: [Setting; 22] = [
    Setting {
        key: "map_outline",
        page: Page::LanguageFonts,
        shows: Shows::Toggle { label: "EU4HARMONY_SETTINGS_MAP_OUTLINE", field: field!(map_outline) },
        effect: Effect::NextStart,
        storage: Storage::Harmony,
    },
    Setting {
        key: "return_without_restart",
        page: Page::Sessions,
        shows: Shows::Toggle { label: "EU4HARMONY_SETTINGS_RETURN_WITHOUT_RESTART", field: field!(return_without_restart) },
        effect: Effect::WhenSaved { tells: None },
        storage: Storage::Harmony,
    },
    Setting {
        key: "save_ironman_before_load",
        page: Page::Sessions,
        shows: Shows::Toggle { label: "EU4HARMONY_SETTINGS_SAVE_IRONMAN_BEFORE_LOAD", field: field!(save_ironman_before_load) },
        effect: Effect::WhenSaved { tells: None },
        storage: Storage::Harmony,
    },
    Setting {
        key: "game_speed_1",
        page: Page::GameSpeed,
        shows: Shows::GameSpeed { label: "EU4HARMONY_SETTINGS_GAME_SPEED_1", field: field!(game_speed_1) },
        effect: Effect::WhenSaved { tells: Some(Listener::GameSpeed) },
        storage: Storage::Harmony,
    },
    Setting {
        key: "game_speed_2",
        page: Page::GameSpeed,
        shows: Shows::GameSpeed { label: "EU4HARMONY_SETTINGS_GAME_SPEED_2", field: field!(game_speed_2) },
        effect: Effect::WhenSaved { tells: Some(Listener::GameSpeed) },
        storage: Storage::Harmony,
    },
    Setting {
        key: "game_speed_3",
        page: Page::GameSpeed,
        shows: Shows::GameSpeed { label: "EU4HARMONY_SETTINGS_GAME_SPEED_3", field: field!(game_speed_3) },
        effect: Effect::WhenSaved { tells: Some(Listener::GameSpeed) },
        storage: Storage::Harmony,
    },
    Setting {
        key: "game_speed_4",
        page: Page::GameSpeed,
        shows: Shows::GameSpeed { label: "EU4HARMONY_SETTINGS_GAME_SPEED_4", field: field!(game_speed_4) },
        effect: Effect::WhenSaved { tells: Some(Listener::GameSpeed) },
        storage: Storage::Harmony,
    },
    Setting {
        key: "game_speed_5",
        page: Page::GameSpeed,
        shows: Shows::GameSpeed { label: "EU4HARMONY_SETTINGS_GAME_SPEED_5", field: field!(game_speed_5) },
        effect: Effect::WhenSaved { tells: Some(Listener::GameSpeed) },
        storage: Storage::Harmony,
    },
    Setting {
        key: "achievements_outside_ironman",
        page: Page::Achievements,
        shows: Shows::Toggle { label: "EU4HARMONY_SETTINGS_ACHIEVEMENTS_OUTSIDE_IRONMAN", field: field!(achievements_outside_ironman) },
        effect: Effect::NextSession { tells: Some(Listener::Achievements) },
        storage: Storage::Harmony,
    },
    Setting {
        key: "achievements_with_changed_checksum",
        page: Page::Achievements,
        shows: Shows::Toggle { label: "EU4HARMONY_SETTINGS_ACHIEVEMENTS_CHANGED_CHECKSUM", field: field!(achievements_with_changed_checksum) },
        effect: Effect::NextSession { tells: Some(Listener::Achievements) },
        storage: Storage::Harmony,
    },
    Setting {
        key: "frame_rate_limit",
        page: Page::Display,
        shows: Shows::FrameRate {
            label: "EU4HARMONY_SETTINGS_FRAME_RATE_LIMIT",
            unlimited_tooltip: "EU4HARMONY_SETTINGS_FRAME_RATE_UNLIMITED_TOOLTIP",
            field: field!(frame_rate_limit),
        },
        effect: Effect::WhenSaved { tells: Some(Listener::Drawing) },
        storage: Storage::Harmony,
    },
    Setting {
        key: "vsync",
        page: Page::Display,
        shows: Shows::Toggle { label: "EU4HARMONY_SETTINGS_VSYNC", field: field!(vsync) },
        effect: Effect::NextStart,
        storage: Storage::Game,
    },
    Setting {
        key: "zoom_smoothing",
        page: Page::Display,
        shows: Shows::Slider {
            label: "EU4HARMONY_SETTINGS_ZOOM_SMOOTHING",
            min: *ZOOM_SMOOTHING_BOUNDS.start(),
            max: *ZOOM_SMOOTHING_BOUNDS.end(),
            scale: 1,
            format: format_percent,
            field: field!(zoom_smoothing),
        },
        effect: Effect::WhenSaved { tells: Some(Listener::CameraZoom) },
        storage: Storage::Harmony,
    },
    Setting {
        key: "zoom_step",
        page: Page::Display,
        shows: Shows::Slider {
            label: "EU4HARMONY_SETTINGS_ZOOM_STEP",
            min: *ZOOM_STEP_BOUNDS.start(),
            max: *ZOOM_STEP_BOUNDS.end(),
            scale: 100,
            format: format_ratio,
            field: field!(zoom_step),
        },
        effect: Effect::WhenSaved { tells: Some(Listener::CameraZoom) },
        storage: Storage::Harmony,
    },
    Setting {
        key: "zoom_in_center",
        page: Page::Display,
        shows: Shows::ZoomCenter { label: "EU4HARMONY_SETTINGS_ZOOM_IN_CENTER", field: field!(zoom_in_center) },
        effect: Effect::WhenSaved { tells: Some(Listener::CameraZoom) },
        storage: Storage::Harmony,
    },
    Setting {
        key: "zoom_out_center",
        page: Page::Display,
        shows: Shows::ZoomCenter { label: "EU4HARMONY_SETTINGS_ZOOM_OUT_CENTER", field: field!(zoom_out_center) },
        effect: Effect::WhenSaved { tells: Some(Listener::CameraZoom) },
        storage: Storage::Harmony,
    },
    Setting {
        key: "responsive_ui",
        page: Page::Display,
        shows: Shows::Toggle { label: "EU4HARMONY_SETTINGS_RESPONSIVE_UI", field: field!(responsive_ui) },
        effect: Effect::NextStart,
        storage: Storage::Harmony,
    },
    Setting {
        key: "clamp_popups",
        page: Page::Display,
        shows: Shows::Toggle { label: "EU4HARMONY_SETTINGS_CLAMP_POPUPS", field: field!(clamp_popups) },
        effect: Effect::WhenSaved { tells: Some(Listener::ResponsiveUi) },
        storage: Storage::Harmony,
    },
    Setting {
        key: "hd_ui_textures",
        page: Page::Display,
        shows: Shows::Toggle { label: "EU4HARMONY_SETTINGS_HD_UI_TEXTURES", field: field!(hd_ui_textures) },
        effect: Effect::NextStart,
        storage: Storage::Harmony,
    },
    Setting {
        key: "music_loudness",
        page: Page::Sound,
        shows: Shows::Toggle { label: "EU4HARMONY_SETTINGS_MUSIC_LOUDNESS", field: field!(music_loudness) },
        effect: Effect::WhenSaved { tells: Some(Listener::Sound) },
        storage: Storage::Harmony,
    },
    Setting {
        key: "music_leveling",
        page: Page::Sound,
        shows: Shows::Toggle { label: "EU4HARMONY_SETTINGS_MUSIC_LEVELING", field: field!(music_leveling) },
        effect: Effect::WhenSaved { tells: Some(Listener::Sound) },
        storage: Storage::Harmony,
    },
    Setting {
        key: "remote_control",
        page: Page::Advanced,
        shows: Shows::Toggle { label: "EU4HARMONY_SETTINGS_REMOTE_CONTROL", field: field!(remote_control) },
        effect: Effect::NextStart,
        storage: Storage::Harmony,
    },
];

impl Setting {
    /// Whether this setting can be changed from the in-game menu.
    pub fn editable_in_game(&self) -> bool {
        matches!(self.effect, Effect::WhenSaved { .. })
    }

    /// Whether saving this setting updates [`current`] now.
    pub fn applies_when_saved(&self, in_game: bool) -> bool {
        match self.effect {
            Effect::WhenSaved { .. } => true,
            Effect::NextSession { .. } => !in_game,
            Effect::NextStart => false,
        }
    }

    /// Its value in `settings` as Harmony's settings file keeps it, when present.
    /// Settings stored in the game's own files ([`Storage::Game`]) are omitted.
    fn render(&self, settings: &Settings) -> Option<String> {
        if self.storage == Storage::Game {
            return None;
        }
        match self.shows {
            Shows::Toggle { field, .. } => Some(if (field.get)(settings) { "yes" } else { "no" }.to_string()),
            Shows::FrameRate { field, .. } => match (field.get)(settings) {
                FrameRateLimit::Display => None,
                FrameRateLimit::Hz(r) if FRAME_RATE_BOUNDS.contains(&r) => Some(r.to_string()),
                FrameRateLimit::Hz(_) => None,
                FrameRateLimit::Unlimited => Some("unlimited".to_string()),
            },
            Shows::Slider { min, max, scale, field, .. } => {
                let value = (field.get)(settings).clamp(min, max);
                Some(if scale == 1 { value.to_string() } else { format!("{:.2}", value as f64 / scale as f64) })
            }
            Shows::ZoomCenter { field, .. } => Some(
                match (field.get)(settings) {
                    ZoomCenter::Cursor => "cursor",
                    ZoomCenter::Screen => "screen",
                }
                .to_string(),
            ),
            Shows::GameSpeed { field, .. } => Some(match (field.get)(settings) {
                GameSpeed::Unlimited => "unlimited".to_string(),
                GameSpeed::DaysPerSecond(bits) => GameSpeed::format_rate(f32::from_bits(bits)),
            }),
        }
    }

    /// Takes `value`, as the file keeps it without quotes, into `settings`;
    /// returns whether `value` was understood.
    fn parse(&self, settings: &mut Settings, value: &str) -> bool {
        match self.shows {
            Shows::Toggle { field, .. } => match yes(value) {
                Some(on) => {
                    (field.set)(settings, on);
                    true
                }
                None => false,
            },
            Shows::FrameRate { field, .. } => match frame_rate(value) {
                Some(limit) => {
                    (field.set)(settings, limit);
                    true
                }
                None => false,
            },
            Shows::Slider { min, max, scale, field, .. } => match slider_value(value, min, max, scale) {
                Some(parsed) => {
                    (field.set)(settings, parsed);
                    true
                }
                None => false,
            },
            Shows::ZoomCenter { field, .. } => match zoom_center(value) {
                Some(center) => {
                    (field.set)(settings, center);
                    true
                }
                None => false,
            },
            Shows::GameSpeed { field, .. } => match game_speed(value) {
                Some(speed) => {
                    (field.set)(settings, speed);
                    true
                }
                None => false,
            },
        }
    }

    /// Copies its value from `from` into `to`.
    pub fn copy(&self, from: &Settings, to: &mut Settings) {
        match self.shows {
            Shows::Toggle { field, .. } => (field.set)(to, (field.get)(from)),
            Shows::FrameRate { field, .. } => (field.set)(to, (field.get)(from)),
            Shows::Slider { field, .. } => (field.set)(to, (field.get)(from)),
            Shows::ZoomCenter { field, .. } => (field.set)(to, (field.get)(from)),
            Shows::GameSpeed { field, .. } => (field.set)(to, (field.get)(from)),
        }
    }

    /// Changes its value in `settings` to another: for tests that want every
    /// setting away from its default.
    #[cfg(any(test, feature = "testing"))]
    pub fn change(&self, settings: &mut Settings) {
        match self.shows {
            Shows::Toggle { field, .. } => (field.set)(settings, !(field.get)(settings)),
            Shows::FrameRate { field, .. } => (field.set)(
                settings,
                match (field.get)(settings) {
                    FrameRateLimit::Hz(60) => FrameRateLimit::Hz(120),
                    _ => FrameRateLimit::Hz(60),
                },
            ),
            Shows::Slider { min, max, field, .. } => {
                let next = if (field.get)(settings) == max { min } else { max };
                (field.set)(settings, next);
            }
            Shows::ZoomCenter { field, .. } => (field.set)(
                settings,
                match (field.get)(settings) {
                    ZoomCenter::Cursor => ZoomCenter::Screen,
                    ZoomCenter::Screen => ZoomCenter::Cursor,
                },
            ),
            Shows::GameSpeed { field, .. } => {
                let next = match (field.get)(settings) {
                    GameSpeed::Unlimited => GameSpeed::days_per_second(15.0),
                    _ => GameSpeed::Unlimited,
                };
                (field.set)(settings, next);
            }
        }
    }
}

/// The parts told of the settings that take effect when saved, each once, in
/// the order of [`SETTINGS`]. While `in_game`, only listeners for settings
/// editable in a session are notified.
fn listeners(in_game: bool) -> Vec<Listener> {
    let mut out = Vec::new();
    for setting in &SETTINGS {
        let tells = match setting.effect {
            Effect::WhenSaved { tells } => tells,
            Effect::NextSession { tells } if !in_game => tells,
            Effect::NextSession { .. } | Effect::NextStart => None,
        };
        if let Some(listener) = tells {
            if !out.contains(&listener) {
                out.push(listener);
            }
        }
    }
    out
}

/// Tells every [`Listener`] that applies the settings this session runs with.
fn tell_listeners(current: &Settings, in_game: bool) {
    for listener in listeners(in_game) {
        listener.tell(current);
    }
}

/// What a system font is chosen for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    Body,
    Heading,
    Map,
    Console,
}

impl Role {
    pub const ALL: [Role; 4] = [Role::Body, Role::Heading, Role::Map, Role::Console];

    /// Its name in the settings file: `body` for `body_font`, `body_weight`
    /// and `body_size`.
    fn key(self) -> &'static str {
        match self {
            Role::Body => "body",
            Role::Heading => "heading",
            Role::Map => "map",
            Role::Console => "console",
        }
    }

    /// Minimum and maximum user-configurable font size scale for this role, in
    /// percent.
    pub const fn size_bounds(self) -> (u16, u16) {
        match self {
            Role::Map => (MAP_FONT_SIZE_MIN, MAP_FONT_SIZE_MAX),
            Role::Body | Role::Heading | Role::Console => (FONT_SIZE_MIN, FONT_SIZE_MAX),
        }
    }
}

/// The bundled default Chinese font family for `role`: body text, headings and
/// the map each have one, shown in Simplified Chinese as a "Default" choice at
/// the top of its font list rather than under its real family name.
pub fn bundled_default_family(role: Role) -> Option<&'static str> {
    match role {
        Role::Body => Some("FZPingXianYaSongS-R-GB"),
        Role::Heading => Some("FZYaSongS-B-GB"),
        Role::Map => Some("FZShengShiKaiShuS-EB-GB"),
        Role::Console => None,
    }
}

/// Whether `family` is one of the bundled default Chinese fonts whose real
/// names stay hidden from the settings window's font lists.
pub fn is_bundled_default_family(family: &str) -> bool {
    Role::ALL.into_iter().filter_map(bundled_default_family).any(|f| f == family)
}

/// Whether `role` in `language` offers and defaults to the game's own bitmap
/// fonts: body text, headings and the map in the four vanilla languages, whose
/// characters the game's `.fnt` files already carry.
pub fn has_game_original(language: Language, role: Role) -> bool {
    matches!(language, Language::English | Language::French | Language::German | Language::Spanish) && matches!(role, Role::Body | Role::Heading | Role::Map)
}

/// The system font family that draws when none of a role's [`defaults`] is
/// installed: one Windows has in every language.
pub const LAST_RESORT: &str = "Segoe UI";

/// The fonts that draw `role` in `language` when the player chose none, most
/// wanted first: the first installed draws. Each language has its own, so
/// that Chinese, Japanese and Korean characters, which share code points,
/// are drawn in the shapes their readers write them in.
pub fn defaults(language: Language, role: Role) -> &'static [(&'static str, u16)] {
    use Language::*;
    match (role, language) {
        (Role::Console, _) => &[("Consolas", REGULAR)],
        (Role::Body, SimpChinese) => &[("FZPingXianYaSongS-R-GB", REGULAR), ("Microsoft YaHei", REGULAR)],
        (Role::Heading, SimpChinese) => &[("FZYaSongS-B-GB", REGULAR), ("Microsoft YaHei", REGULAR)],
        (Role::Map, SimpChinese) => &[("FZShengShiKaiShuS-EB-GB", REGULAR), ("KaiTi", REGULAR)],
        (Role::Body | Role::Heading, TradChinese) => &[("Microsoft JhengHei", REGULAR)],
        (Role::Map, TradChinese) => &[("DFKai-SB", REGULAR)],
        (Role::Body, Japanese) => &[("Source Han Serif JP", REGULAR), ("Yu Gothic UI", REGULAR)],
        (Role::Heading, Japanese) => &[("Source Han Serif JP", 600), ("Yu Gothic UI", REGULAR)],
        (Role::Map, Japanese) => &[("Source Han Serif JP", 600), ("Yu Mincho", REGULAR)],
        (Role::Body, Korean) => &[("Godo M", REGULAR), ("Malgun Gothic", REGULAR)],
        (Role::Heading, Korean) => &[("Godo B", REGULAR), ("Malgun Gothic", REGULAR)],
        (Role::Map, Korean) => &[("Godo B", REGULAR), ("Batang", REGULAR)],
        (Role::Body, _) => &[("Segoe UI", REGULAR)],
        (Role::Heading, _) => &[("Segoe UI", 600)],
        (Role::Map, _) => &[("Georgia", REGULAR)],
    }
}

/// The system face `role` is drawn in for `language` when the player chose
/// none and a system font draws it: the first of its [`defaults`] that is
/// installed, else [`LAST_RESORT`].
pub fn default_face(language: Language, role: Role, installed: impl Fn(&str) -> bool) -> Face {
    defaults(language, role).iter().find(|(family, _)| installed(family)).map_or(Face::regular(LAST_RESORT), |&(family, weight)| Face::new(family, weight))
}

/// How `role` is drawn in `language` when the player chose none: the game's
/// own bitmap fonts where [`has_game_original`] holds, else [`default_face`].
pub fn default_font(language: Language, role: Role, installed: impl Fn(&str) -> bool) -> DrawnFont {
    if has_game_original(language, role) {
        DrawnFont::GameOriginal
    } else {
        DrawnFont::System(default_face(language, role, installed))
    }
}

/// The fonts a file from before the language could be chosen held when the
/// player had chosen none: they follow the language from then on.
const OLD_DEFAULTS: [(Role, &str); 4] =
    [(Role::Body, "Microsoft YaHei"), (Role::Heading, "Microsoft YaHei"), (Role::Map, "KaiTi"), (Role::Console, "Consolas")];

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: None,
            body_font: None,
            heading_font: None,
            map_font: None,
            console_font: None,
            body_size: DEFAULT_FONT_SIZE,
            heading_size: DEFAULT_FONT_SIZE,
            map_size: DEFAULT_FONT_SIZE,
            console_size: DEFAULT_FONT_SIZE,
            map_outline: true,
            return_without_restart: true,
            save_ironman_before_load: true,
            game_speed_1: DEFAULT_GAME_SPEEDS[0],
            game_speed_2: DEFAULT_GAME_SPEEDS[1],
            game_speed_3: DEFAULT_GAME_SPEEDS[2],
            game_speed_4: DEFAULT_GAME_SPEEDS[3],
            game_speed_5: DEFAULT_GAME_SPEEDS[4],
            achievements_outside_ironman: false,
            achievements_with_changed_checksum: false,
            frame_rate_limit: FrameRateLimit::Display,
            vsync: true,
            zoom_smoothing: DEFAULT_ZOOM_SMOOTHING,
            zoom_step: DEFAULT_ZOOM_STEP,
            zoom_in_center: ZoomCenter::Cursor,
            zoom_out_center: ZoomCenter::Cursor,
            responsive_ui: true,
            clamp_popups: true,
            hd_ui_textures: true,
            music_loudness: true,
            music_leveling: false,
            remote_control: false,
        }
    }
}

impl Settings {
    /// Returns the framework's default settings with `language` set, used by
    /// isolated test games so their baseline stays in sync with every setting.
    pub fn default_for(language: Language) -> Self {
        Self { language: Some(language), ..Self::default() }
    }

    /// Configured pace of game speeds 1 to 5, indexed `0..=4`.
    pub fn game_speeds(&self) -> [GameSpeed; 5] {
        [self.game_speed_1, self.game_speed_2, self.game_speed_3, self.game_speed_4, self.game_speed_5]
    }

    /// The font chosen for `role`, if one is.
    pub fn chosen(&self, role: Role) -> Option<&Face> {
        match role {
            Role::Body => self.body_font.as_ref(),
            Role::Heading => self.heading_font.as_ref(),
            Role::Map => self.map_font.as_ref(),
            Role::Console => self.console_font.as_ref(),
        }
    }

    pub fn chosen_mut(&mut self, role: Role) -> &mut Option<Face> {
        match role {
            Role::Body => &mut self.body_font,
            Role::Heading => &mut self.heading_font,
            Role::Map => &mut self.map_font,
            Role::Console => &mut self.console_font,
        }
    }

    /// The font size scale configured for `role`, in percent.
    pub fn font_size(&self, role: Role) -> u16 {
        match role {
            Role::Body => self.body_size,
            Role::Heading => self.heading_size,
            Role::Map => self.map_size,
            Role::Console => self.console_size,
        }
    }

    /// Sets the font size scale for `role`, clamped to [`Role::size_bounds`].
    pub fn set_font_size(&mut self, role: Role, percent: u16) {
        let (min, max) = role.size_bounds();
        let clamped = percent.clamp(min, max);
        match role {
            Role::Body => self.body_size = clamped,
            Role::Heading => self.heading_size = clamped,
            Role::Map => self.map_size = clamped,
            Role::Console => self.console_size = clamped,
        }
    }

    /// The font size scale multiplier for `role` (`1.0` at `100%`).
    pub fn font_scale(&self, role: Role) -> f32 {
        let (min, max) = role.size_bounds();
        self.font_size(role).clamp(min, max) as f32 / 100.0
    }

    /// The language these settings show texts in: the one chosen, else English.
    pub fn language(&self) -> Language {
        self.language.unwrap_or(Language::English)
    }

    /// How `role` is drawn in the game: the system font chosen when it is
    /// installed, else the language's default ([`default_font`]).
    pub fn font(&self, role: Role, installed: impl Fn(&str) -> bool) -> DrawnFont {
        match self.chosen(role) {
            Some(face) if installed(&face.family) => DrawnFont::System(face.clone()),
            _ => default_font(self.language(), role, installed),
        }
    }

    /// The system font the framework UI draws with: the body text font when it
    /// is a system font, else [`LAST_RESORT`].
    pub fn ui_face(&self, installed: impl Fn(&str) -> bool) -> Face {
        match self.font(Role::Body, installed) {
            DrawnFont::System(face) => face,
            DrawnFont::GameOriginal => Face::regular(LAST_RESORT),
        }
    }

    /// The font families chosen that `installed` does not have, each once,
    /// with the role each was first chosen for; text that asks for one is
    /// drawn in the role's default instead, and the player is told once
    /// (ADR framework-succeeds-or-fails-as-a-whole).
    pub fn missing_fonts(&self, installed: impl Fn(&str) -> bool) -> Vec<(&str, Role)> {
        let mut missing: Vec<(&str, Role)> = Vec::new();
        for role in Role::ALL {
            let Some(face) = self.chosen(role) else { continue };
            if !installed(&face.family) && !missing.iter().any(|(f, _)| *f == face.family) {
                missing.push((&face.family, role));
            }
        }
        missing
    }
}

impl Settings {
    /// Reads `key="value"` lines; anything unknown or malformed keeps its default.
    #[cfg(test)]
    pub fn parse(text: &str) -> Self {
        Self::parse_with_warnings(text).0
    }

    fn parse_with_warnings(text: &str) -> (Self, Vec<String>) {
        let mut settings = Self::default();
        let mut warnings = Vec::new();
        // A weight may come before its font.
        let mut families: [Option<String>; 4] = Default::default();
        let mut weights: [Option<u16>; 4] = Default::default();
        for (key, value) in eu4_harmony_manifest::line_entries(text) {
            if let Some(i) = Role::ALL.iter().position(|r| key.strip_prefix(r.key()) == Some("_font")) {
                if !value.is_empty() {
                    families[i] = Some(value.to_string());
                } else {
                    warnings.push(format!("ignoring empty value for {key:?}"));
                }
                continue;
            }
            if let Some(i) = Role::ALL.iter().position(|r| key.strip_prefix(r.key()) == Some("_weight")) {
                match weight(value) {
                    Some(w) => weights[i] = Some(w),
                    None => warnings.push(format!("ignoring invalid weight {value:?} for {key:?}")),
                }
                continue;
            }
            if let Some(&role) = Role::ALL.iter().find(|r| key.strip_prefix(r.key()) == Some("_size")) {
                match font_size_percent(value, role) {
                    Some(size) => settings.set_font_size(role, size),
                    None => warnings.push(format!("ignoring invalid font size {value:?} for {key:?}")),
                }
                continue;
            }
            if key == "language" {
                match Language::from_id(value) {
                    Some(lang) => settings.language = Some(lang),
                    None => warnings.push(format!("ignoring unknown language {value:?}")),
                }
            } else if let Some(setting) = SETTINGS.iter().find(|s| s.key == key && s.storage == Storage::Harmony) {
                if !setting.parse(&mut settings, value) {
                    warnings.push(format!("ignoring invalid value {value:?} for {key:?}"));
                }
            } else {
                warnings.push(format!("ignoring unknown setting {key:?}"));
            }
        }
        for (i, role) in Role::ALL.into_iter().enumerate() {
            let Some(family) = families[i].take() else { continue };
            let face = Face::new(family, weights[i].unwrap_or(REGULAR));
            let old_default = OLD_DEFAULTS.iter().any(|&(r, f)| r == role && face == Face::regular(f));
            if settings.language.is_some() || !old_default {
                *settings.chosen_mut(role) = Some(face);
            }
        }
        (settings, warnings)
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        if let Some(language) = self.language {
            out.push_str(&format!("language=\"{}\"\n", language.id()));
        }
        for role in Role::ALL {
            if let Some(face) = self.chosen(role) {
                out.push_str(&format!("{0}_font=\"{1}\"\n{0}_weight={2}\n", role.key(), face.family, face.weight));
            }
            if self.font_size(role) != DEFAULT_FONT_SIZE {
                let (min, max) = role.size_bounds();
                out.push_str(&format!("{}_size={}\n", role.key(), self.font_size(role).clamp(min, max)));
            }
        }
        for setting in &SETTINGS {
            if let Some(value) = setting.render(self) {
                out.push_str(&format!("{}={value}\n", setting.key));
            }
        }
        out
    }

    /// Takes from `chosen` the settings that take effect when saved
    /// ([`Effect::WhenSaved`], plus [`Effect::NextSession`] when saved from
    /// the main menu).
    pub fn take_immediate(&mut self, chosen: &Settings, in_game: bool) {
        for setting in SETTINGS.iter().filter(|s| s.applies_when_saved(in_game)) {
            setting.copy(chosen, self);
        }
    }

    /// Whether `chosen`, saved, would differ from these settings, which a
    /// session runs with, in what takes effect only at the next start: the
    /// language, the fonts, and each [`Effect::NextStart`] setting.
    pub fn waits_for_restart(&self, chosen: &Settings) -> bool {
        let mut saved = self.clone();
        saved.take_immediate(chosen, false);
        saved != *chosen
    }
}

/// A yes-or-no value as the file keeps it.
fn yes(value: &str) -> Option<bool> {
    match value {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

/// A map zoom center as the file keeps it: `cursor` or `screen`.
fn zoom_center(value: &str) -> Option<ZoomCenter> {
    match value {
        "cursor" => Some(ZoomCenter::Cursor),
        "screen" => Some(ZoomCenter::Screen),
        _ => None,
    }
}

/// A weight as the file keeps it: its number, from 1 to 999.
fn weight(value: &str) -> Option<u16> {
    value.parse().ok().filter(|w| (1..=999).contains(w))
}

/// A per-role font size scale as the file keeps it, in percent.
fn font_size_percent(value: &str, role: Role) -> Option<u16> {
    let (min, max) = role.size_bounds();
    value.parse().ok().filter(|s| (min..=max).contains(s))
}

/// A frame rate limit as the file keeps it: its number within
/// [`FRAME_RATE_BOUNDS`], or `unlimited`.
fn frame_rate(value: &str) -> Option<FrameRateLimit> {
    match value {
        "unlimited" => Some(FrameRateLimit::Unlimited),
        other => other.parse().ok().filter(|r| FRAME_RATE_BOUNDS.contains(r)).map(FrameRateLimit::Hz),
    }
}

/// A game speed as the file keeps it: positive days per second within
/// `GAME_SPEED_MIN_DAYS_PER_SEC..=GAME_SPEED_MAX_DAYS_PER_SEC`, or `unlimited`.
fn game_speed(value: &str) -> Option<GameSpeed> {
    if value == "unlimited" {
        return Some(GameSpeed::Unlimited);
    }
    let parsed = value.parse::<f32>().ok()?;
    if !parsed.is_finite() || !(GAME_SPEED_MIN_DAYS_PER_SEC..=GAME_SPEED_MAX_DAYS_PER_SEC).contains(&parsed) {
        return None;
    }
    Some(GameSpeed::days_per_second(parsed))
}

/// A slider value as the file keeps it, within `min..=max` (scaled by `scale`).
fn slider_value(value: &str, min: u32, max: u32, scale: u32) -> Option<u32> {
    if scale == 1 {
        value.parse::<u32>().ok().filter(|v| (min..=max).contains(v))
    } else {
        let parsed = value.parse::<f64>().ok().filter(|f| f.is_finite() && *f >= 0.0)?;
        let low = min as f64 / scale as f64 - 1e-6;
        let high = max as f64 / scale as f64 + 1e-6;
        if !(low..=high).contains(&parsed) {
            return None;
        }
        Some(((parsed * scale as f64).round() as u32).clamp(min, max))
    }
}

struct Store {
    path: PathBuf,
    /// What this session runs with.
    current: Settings,
    /// What the next session will run with, after changes in the settings window.
    next: Settings,
}

static STORE: OnceLock<Mutex<Store>> = OnceLock::new();

fn store() -> Option<std::sync::MutexGuard<'static, Store>> {
    STORE.get().map(|s| s.lock().unwrap_or_else(|e| e.into_inner()))
}

fn path(user_dir: &Path) -> PathBuf {
    user_dir.join("eu4-harmony").join("settings.txt")
}

/// What the settings file holds, as far as it can be read.
enum Stored {
    /// There is no file.
    Missing,
    /// The file's settings; `exact` is false when it is not UTF-8.
    Read { settings: Box<Settings>, exact: bool, warnings: Vec<String> },
    /// The file is there, but could not be read.
    Unreadable(String),
}

fn stored(path: &Path) -> Stored {
    match std::fs::read(path) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => {
                let (settings, warnings) = Settings::parse_with_warnings(&text);
                Stored::Read { settings: Box::new(settings), exact: true, warnings }
            }
            // A file the player saved in the code page of Windows: the keys
            // and most values are ASCII, so the rest of the settings are
            // read past the bytes UTF-8 cannot; a font named in other
            // characters is then not installed, and drawn in its default.
            Err(e) => {
                let (settings, warnings) = Settings::parse_with_warnings(&String::from_utf8_lossy(e.as_bytes()));
                Stored::Read { settings: Box::new(settings), exact: false, warnings }
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Stored::Missing,
        Err(e) => Stored::Unreadable(format!("{}: {e}", path.display())),
    }
}

/// Reads the settings in the user directory without keeping them, for a
/// startup that failed: what can be read of them, else defaults.
pub fn read(user_dir: &Path) -> Settings {
    let file = path(user_dir);
    match stored(&file) {
        Stored::Read { settings, exact, warnings } => {
            if !exact {
                log!("settings: {} is not UTF-8; read lossily", file.display());
            }
            for warning in warnings {
                log!("settings: {warning}");
            }
            *settings
        }
        Stored::Missing => Settings::default(),
        Stored::Unreadable(e) => {
            log!("settings: not read, using defaults: {e}");
            Settings::default()
        }
    }
}

/// Lock-free mirror of [`current`]'s `game_speed_1..=5` (`0` encodes
/// [`GameSpeed::Unlimited`]; nonzero encodes `f32::to_bits()` for finite rates)
/// so hot main-loop frame pacing reads game speeds without locking [`STORE`] or
/// cloning [`Settings`].
static GAME_SPEEDS_BITS: [AtomicU32; 5] =
    [AtomicU32::new(0.5f32.to_bits()), AtomicU32::new(1.0f32.to_bits()), AtomicU32::new(2.0f32.to_bits()), AtomicU32::new(5.0f32.to_bits()), AtomicU32::new(0)];

fn store_game_speeds(speeds: [GameSpeed; 5]) {
    for (slot, speed) in GAME_SPEEDS_BITS.iter().zip(speeds) {
        let bits = match speed {
            GameSpeed::DaysPerSecond(b) => b,
            GameSpeed::Unlimited => 0,
        };
        slot.store(bits, Ordering::Relaxed);
    }
}

/// Current session's configured game speeds 1–5, read lock-free with zero heap
/// allocation.
pub fn current_game_speeds() -> [GameSpeed; 5] {
    std::array::from_fn(|i| match GAME_SPEEDS_BITS[i].load(Ordering::Relaxed) {
        0 => GameSpeed::Unlimited,
        bits => GameSpeed::DaysPerSecond(bits),
    })
}

/// Reads the settings for this session from the user directory. The first
/// time, when they name no language, the language Windows displays is
/// chosen and written to the file. Every [`Listener`] is told them.
pub fn load(user_dir: &Path) -> Settings {
    let path = path(user_dir);
    let current = read_for_session(&path, crate::lang::from_windows);
    store_game_speeds(current.game_speeds());
    let _ = STORE.set(Mutex::new(Store { path, current: current.clone(), next: current.clone() }));
    tell_listeners(&current, false);
    current
}

/// The settings for a session from the file at `path`, with the language
/// `windows` answers when they name none. The language is written only
/// where writing loses nothing: to no file, or to one read as it was
/// written. A file that could not be read, or was not UTF-8, is left as the
/// player has it, which a write of what was read of it would not be.
fn read_for_session(path: &Path, windows: impl FnOnce() -> Language) -> Settings {
    let (mut current, kept) = match stored(path) {
        Stored::Missing => (Settings::default(), None),
        Stored::Read { settings, exact: true, warnings } => {
            for warning in warnings {
                log!("settings: {warning}");
            }
            (*settings, None)
        }
        Stored::Read { settings, exact: false, warnings } => {
            log!("settings: {} is not UTF-8; read lossily and left untouched on disk", path.display());
            for warning in warnings {
                log!("settings: {warning}");
            }
            (*settings, Some(format!("{} is not UTF-8", path.display())))
        }
        Stored::Unreadable(e) => {
            log!("settings: not read, defaults this session: {e}");
            (Settings::default(), Some(e))
        }
    };
    if current.language.is_none() {
        current.language = Some(windows());
        let language = current.language().id();
        let written = match kept {
            None => write(path, &current),
            Some(why) => Err(why),
        };
        match written {
            Ok(()) => log!("settings: the language is {language}, as Windows displays it"),
            Err(e) => log!("settings: the language is {language}, as Windows displays it, not written: {e}"),
        }
    }
    current
}

/// Writes the file whole or not at all: into a file beside it, which then
/// takes its place, so that the game ending between the two leaves the
/// player's settings as they were rather than an empty file.
fn write(path: &Path, settings: &Settings) -> crate::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let new = path.with_extension("txt.new");
    let written = std::fs::write(&new, settings.render()).map_err(|e| format!("{}: {e}", new.display()));
    let replaced = written.and_then(|()| std::fs::rename(&new, path).map_err(|e| format!("{}: {e}", path.display())));
    if replaced.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    replaced
}

/// The settings this session runs with; defaults before [`load`].
pub fn current() -> Settings {
    store().map(|s| s.current.clone()).unwrap_or_default()
}

/// The settings the next session will run with.
pub fn next() -> Settings {
    store().map(|s| s.next.clone()).unwrap_or_default()
}

/// Populates [`Storage::Game`] fields in both [`current`] and [`next`] from
/// the game's live settings once the game has loaded `settings.txt` and
/// `pdx_settings.txt` at startup. Does not write `eu4-harmony/settings.txt`.
pub fn hydrate_game_settings(hydrate: impl FnOnce(&mut Settings)) {
    if let Some(mut store) = store() {
        let mut hydrated = store.current.clone();
        hydrate(&mut hydrated);
        for setting in SETTINGS.iter().filter(|s| s.storage == Storage::Game) {
            setting.copy(&hydrated, &mut store.current);
            setting.copy(&hydrated, &mut store.next);
        }
    }
}

/// Whether `a` and `b` differ on any [`Storage::Game`] setting.
fn game_settings_differ(a: &Settings, b: &Settings) -> bool {
    let mut probe = a.clone();
    for setting in SETTINGS.iter().filter(|s| s.storage == Storage::Game) {
        setting.copy(b, &mut probe);
    }
    probe != *a
}

/// Saves settings: those that take effect when saved ([`Effect`]) do now,
/// and every applicable [`Listener`] is told. When `in_game` is true, only
/// settings editable in a session are merged and saved; main-menu-only and
/// next-start choices already queued in [`next`] are preserved unchanged.
/// Changes to [`Storage::Game`] settings are persisted via the registered
/// game-settings saver rather than `eu4-harmony/settings.txt`.
pub fn save(settings: Settings, in_game: bool) -> crate::Result<()> {
    let (current, saved_language) = {
        let mut store = store().ok_or("settings not loaded")?;
        let to_write = merge_for_save(&store.next, &settings, in_game);
        let game_changed = !in_game && game_settings_differ(&store.next, &to_write);
        if !game_changed || to_write.render() != store.next.render() {
            write(&store.path, &to_write)?;
        }
        if game_changed {
            if let Some(saver) = GAME_SETTINGS_SAVER.get() {
                saver(&to_write)?;
            }
        }
        store.current.take_immediate(&to_write, in_game);
        store_game_speeds(store.current.game_speeds());
        let saved_language = (!in_game).then_some(to_write.language).flatten();
        store.next = to_write;
        (store.current.clone(), saved_language)
    };
    if let Some(language) = saved_language {
        crate::lang::set_ui(language);
    }
    tell_listeners(&current, in_game);
    Ok(())
}

/// The settings written to disk on save: all of `chosen` from the main menu,
/// or `existing` updated only with in-game-modifiable settings during a game.
fn merge_for_save(existing: &Settings, chosen: &Settings, in_game: bool) -> Settings {
    if !in_game {
        return chosen.clone();
    }
    let mut merged = existing.clone();
    merged.take_immediate(chosen, true);
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chosen_font_not_installed_is_missing() {
        let chosen = Settings {
            body_font: Some(Face::new("Gone", 700)),
            heading_font: Some(Face::regular("Also gone")),
            map_font: Some(Face::regular("Gone")),
            console_font: Some(Face::regular("Console gone")),
            ..Settings::default()
        };
        assert_eq!(chosen.missing_fonts(|f| !f.contains("one")), [("Gone", Role::Body), ("Also gone", Role::Heading), ("Console gone", Role::Console)]);
        assert!(Settings::default().missing_fonts(|_| false).is_empty());
    }

    #[test]
    fn a_font_not_chosen_follows_the_language() {
        let installed = |f: &str| ["Microsoft YaHei", "KaiTi", "Segoe UI", "Georgia", "Consolas", "Yu Gothic UI"].contains(&f);
        let chinese = Settings { language: Some(Language::SimpChinese), ..Settings::default() };
        assert_eq!(chinese.font(Role::Body, installed), DrawnFont::System(Face::regular("Microsoft YaHei")));
        assert_eq!(chinese.font(Role::Body, |_| true), DrawnFont::System(Face::regular("FZPingXianYaSongS-R-GB")));
        assert_eq!(chinese.font(Role::Map, installed), DrawnFont::System(Face::regular("KaiTi")));
        assert_eq!(chinese.ui_face(installed), Face::regular("Microsoft YaHei"));
        // Vanilla languages keep the game's original bitmap fonts for body,
        // headings and the map; the game console stays Consolas and the
        // framework UI falls back to Segoe UI.
        for language in [Language::English, Language::French, Language::German, Language::Spanish] {
            let vanilla = Settings { language: Some(language), ..Settings::default() };
            assert_eq!(vanilla.font(Role::Body, installed), DrawnFont::GameOriginal);
            assert_eq!(vanilla.font(Role::Heading, installed), DrawnFont::GameOriginal);
            assert_eq!(vanilla.font(Role::Map, installed), DrawnFont::GameOriginal);
            assert_eq!(vanilla.font(Role::Console, installed), DrawnFont::System(Face::regular("Consolas")));
            assert_eq!(vanilla.ui_face(installed), Face::regular(LAST_RESORT));
        }
        // Non-vanilla Latin/Cyrillic languages still default to system fonts.
        let polish = Settings { language: Some(Language::Polish), ..Settings::default() };
        assert_eq!(polish.font(Role::Body, installed), DrawnFont::System(Face::regular("Segoe UI")));
        assert_eq!(polish.font(Role::Heading, installed), DrawnFont::System(Face::new("Segoe UI", 600)));
        assert_eq!(polish.font(Role::Map, installed), DrawnFont::System(Face::regular("Georgia")));
        assert_eq!(polish.font(Role::Console, installed), DrawnFont::System(Face::regular("Consolas")));
        // Japanese without its map font installed.
        let japanese = Settings { language: Some(Language::Japanese), ..Settings::default() };
        assert_eq!(japanese.font(Role::Body, installed), DrawnFont::System(Face::regular("Yu Gothic UI")));
        assert_eq!(japanese.font(Role::Map, installed), DrawnFont::System(Face::regular(LAST_RESORT)));
        // One chosen draws while it is installed; when missing, a vanilla
        // language falls back to the game's original font.
        let english = Settings { language: Some(Language::English), ..Settings::default() };
        let chosen = Settings { body_font: Some(Face::new("SimSun", 700)), map_font: Some(Face::new("SimSun", 700)), ..english };
        assert_eq!(chosen.font(Role::Map, |f| f == "SimSun"), DrawnFont::System(Face::new("SimSun", 700)));
        assert_eq!(chosen.ui_face(|f| f == "SimSun"), Face::new("SimSun", 700));
        assert_eq!(chosen.font(Role::Map, installed), DrawnFont::GameOriginal);
        assert_eq!(chosen.ui_face(installed), Face::regular(LAST_RESORT));
    }

    #[test]
    fn round_trips_and_keeps_defaults_for_the_rest() {
        let custom = Settings {
            language: Some(Language::BrazPor),
            body_font: Some(Face::new("SimSun", 700)),
            heading_font: Some(Face::new("Microsoft YaHei", 700)),
            map_font: Some(Face::new("KaiTi", 290)),
            console_font: Some(Face::new("Cascadia Mono", 600)),
            body_size: 115,
            heading_size: 90,
            map_size: 80,
            console_size: 110,
            map_outline: false,
            return_without_restart: false,
            save_ironman_before_load: false,
            game_speed_1: GameSpeed::days_per_second(0.25),
            game_speed_2: GameSpeed::days_per_second(1.5),
            game_speed_3: GameSpeed::days_per_second(7.5),
            game_speed_4: GameSpeed::Unlimited,
            game_speed_5: GameSpeed::days_per_second(20.0),
            achievements_outside_ironman: true,
            achievements_with_changed_checksum: true,
            frame_rate_limit: FrameRateLimit::Hz(120),
            vsync: true,
            zoom_smoothing: 75,
            zoom_step: 145,
            zoom_in_center: ZoomCenter::Screen,
            zoom_out_center: ZoomCenter::Screen,
            responsive_ui: false,
            clamp_popups: false,
            hd_ui_textures: false,
            music_loudness: false,
            music_leveling: true,
            remote_control: true,
        };
        assert_eq!(Settings::parse(&custom.render()), custom);
        assert!(custom.render().starts_with("language=\"braz_por\"\nbody_font=\"SimSun\"\nbody_weight=700\nbody_size=115\n"));
        assert!(custom.render().ends_with(
            "\nachievements_with_changed_checksum=yes\nframe_rate_limit=120\nzoom_smoothing=75\nzoom_step=1.45\nzoom_in_center=screen\nzoom_out_center=screen\nresponsive_ui=no\nclamp_popups=no\nhd_ui_textures=no\nmusic_loudness=no\nmusic_leveling=yes\nremote_control=yes\n"
        ));
        assert!(!custom.render().contains("vsync="));
        assert!(custom.render().contains("\nheading_font=\"Microsoft YaHei\"\nheading_weight=700\nheading_size=90\n"));
        assert!(custom.render().contains("\nmap_font=\"KaiTi\"\nmap_weight=290\nmap_size=80\n"));
        assert!(custom
            .render()
            .contains("\nconsole_font=\"Cascadia Mono\"\nconsole_weight=600\nconsole_size=110\nmap_outline=no\nreturn_without_restart=no\n"));
        let unlimited = Settings { frame_rate_limit: FrameRateLimit::Unlimited, ..Settings::default() };
        assert!(unlimited.render().contains("frame_rate_limit=unlimited\n"));
        assert_eq!(Settings::parse(&unlimited.render()), unlimited);
        assert_eq!(Settings::parse("frame_rate_limit=\"unlimited\"\n").frame_rate_limit, FrameRateLimit::Unlimited);
        // Fonts and frame rate limit not chosen are not written.
        let following = Settings { language: Some(Language::English), ..Settings::default() };
        assert_eq!(following.render().lines().next(), Some("language=\"english\""));
        assert_eq!(
            following.render(),
            "language=\"english\"\nmap_outline=yes\nreturn_without_restart=yes\nsave_ironman_before_load=yes\ngame_speed_1=0.5\ngame_speed_2=1\ngame_speed_3=2\ngame_speed_4=5\ngame_speed_5=unlimited\nachievements_outside_ironman=no\nachievements_with_changed_checksum=no\nzoom_smoothing=50\nzoom_step=1.30\nzoom_in_center=cursor\nzoom_out_center=cursor\nresponsive_ui=yes\nclamp_popups=yes\nhd_ui_textures=yes\nmusic_loudness=yes\nmusic_leveling=no\nremote_control=no\n"
        );
        assert!(!following.render().contains("vsync"));
        assert!(!following.render().contains("_font"));
        assert!(!following.render().contains("_size"));
        assert!(!following.render().contains("frame_rate_limit"));
        assert_eq!(Settings::parse(&following.render()), following);
        // Font size scales work independently of choosing a custom family, and
        // reject out-of-range values for each role.
        let sized_default = Settings::parse("language=\"simp_chinese\"\nbody_size=120\nheading_size=\"85\"\nmap_size=65\nconsole_size=105\n");
        assert_eq!(
            (sized_default.body_font.as_ref(), sized_default.body_size, sized_default.heading_size, sized_default.map_size, sized_default.console_size),
            (None, 120, 85, 65, 105)
        );
        assert_eq!(Settings::parse(&sized_default.render()), sized_default);
        assert_eq!(Settings::parse("body_size=74\nheading_size=136\nmap_size=49\nconsole_size=big\n"), Settings::default());
        assert_eq!(Settings::parse("map_size=151\n"), Settings::default());
        assert_eq!(Settings::parse("map_size=50\n").map_size, 50);
        assert_eq!(Settings::parse("map_size=150\n").map_size, 150);
        // A removed drawing_unlimited line is ignored and falls back to following the display's refresh rate.
        assert_eq!(Settings::parse("drawing_unlimited=yes\n"), Settings::default());
        assert_eq!(Settings::parse("frame_rate_limit=23\n").frame_rate_limit, FrameRateLimit::Display);
        assert_eq!(Settings::parse("frame_rate_limit=1001\n").frame_rate_limit, FrameRateLimit::Display);
        assert_eq!(Settings::parse("frame_rate_limit=\"144\"\n").frame_rate_limit, FrameRateLimit::Hz(144));
        // A weight without its font follows the language with the font.
        assert_eq!(Settings::parse("language=english\nconsole_weight=700\n").console_font, None);
        assert_eq!(Settings::parse("language=\"klingon\"").language, None);
        // A file from before the language was chosen: the fonts it holds that
        // were the defaults then follow the language; others stay chosen.
        let old = "body_font=\"Microsoft YaHei\"\nbody_weight=400\nheading_font=\"Microsoft YaHei\"\nheading_weight=700\nmap_font=\"KaiTi\"\nmap_weight=400\nconsole_font=\"Consolas\"\nconsole_weight=400\n";
        let old = Settings::parse(old);
        assert_eq!((old.language, old.body_font, old.map_font, old.console_font), (None, None, None, None));
        assert_eq!(old.heading_font, Some(Face::new("Microsoft YaHei", 700)));
        // A file from when text could keep the fonts' own glyphs.
        let partial = Settings::parse("# comment\ntext_appearance=\"bitmap\"\nbody_font=\"DengXian\"\nmap_outline=maybe\nmap_weight=1000\nunknown=1\n");
        assert_eq!(partial, Settings { body_font: Some(Face::regular("DengXian")), ..Settings::default() });
        assert!(!Settings::parse("map_outline=\"no\"").map_outline);
        // A weight before its font, in quotes, keeps to its font.
        assert_eq!(Settings::parse("body_weight=\"300\"\nbody_font=\"DengXian\"").body_font, Some(Face::new("DengXian", 300)));
        assert_eq!(Settings::parse("body_weight=bold\nbody_font=\"DengXian\"").body_font, Some(Face::regular("DengXian")));
        assert_eq!(Settings::parse(""), Settings::default());
        assert!(Settings::parse("return_without_restart=maybe").return_without_restart);
        assert!(!Settings::parse("save_ironman_before_load=\"no\"").save_ironman_before_load);
        // Achievements follow vanilla's rules unless the file says otherwise.
        assert!(!Settings::parse("achievements_outside_ironman=maybe").achievements_outside_ironman);
        assert!(Settings::parse("achievements_with_changed_checksum=yes").achievements_with_changed_checksum);
        // A file from when remote control's view was a setting reads as one
        // without it (ADR requests-act-as-the-player-or-as-the-game).
        assert_eq!(Settings::parse("remote_full_view=yes\n"), Settings::default());
        // The music is brought to one loudness and not leveled unless the file says otherwise.
        assert!(Settings::parse("music_loudness=maybe").music_loudness);
        assert!(!Settings::parse("music_leveling=maybe").music_leveling);
    }

    /// A directory of its own for a test, empty.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("eu4h-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_byte_order_mark_does_not_hide_the_first_line() {
        let read = Settings::parse("\u{feff}language=\"english\"\nbody_font=\"Microsoft YaHei\"\nbody_weight=400\n");
        assert_eq!(read.language, Some(Language::English));
        assert_eq!(read.body_font, Some(Face::regular("Microsoft YaHei")));
    }

    #[test]
    fn the_language_is_written_only_to_a_file_read_as_it_was_written() {
        let dir = scratch("language");
        let file = dir.join("settings.txt");
        // No file: the language Windows displays is chosen and written.
        let read = read_for_session(&file, || Language::German);
        assert_eq!(read.language, Some(Language::German));
        assert_eq!(Settings::parse(&std::fs::read_to_string(&file).unwrap()), read);
        // A file without the language gets it, and keeps the rest.
        std::fs::write(&file, "map_outline=no\n").unwrap();
        let read = read_for_session(&file, || Language::French);
        assert_eq!((read.language, read.map_outline), (Some(Language::French), false));
        assert_eq!(Settings::parse(&std::fs::read_to_string(&file).unwrap()), read);
        // A file saved with a byte order mark keeps its language and fonts.
        let marked = "\u{feff}language=\"english\"\nbody_font=\"Microsoft YaHei\"\nbody_weight=400\n";
        std::fs::write(&file, marked).unwrap();
        let read = read_for_session(&file, || Language::German);
        assert_eq!((read.language, read.body_font), (Some(Language::English), Some(Face::regular("Microsoft YaHei"))));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), marked);
        // A file saved in the code page of Windows, not in UTF-8: what can be
        // read of it is, and the file is left as the player saved it.
        let ansi = b"map_outline=no\nbody_font=\"\xce\xa2\xc8\xed\xd1\xc5\xba\xda\"\n".to_vec();
        std::fs::write(&file, &ansi).unwrap();
        let read = read_for_session(&file, || Language::German);
        assert_eq!((read.language, read.map_outline), (Some(Language::German), false));
        assert_eq!(std::fs::read(&file).unwrap(), ansi);
        // A file another program holds open: nothing is read, nothing written.
        std::fs::write(&file, "map_outline=no\n").unwrap();
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&file).unwrap();
            let read = read_for_session(&file, || Language::German);
            assert_eq!(read, Settings { language: Some(Language::German), ..Settings::default() });
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "map_outline=no\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_write_replaces_the_file_whole_and_leaves_nothing_beside_it() {
        let dir = scratch("write");
        let file = dir.join("eu4-harmony").join("settings.txt");
        let english = Settings { language: Some(Language::English), ..Settings::default() };
        write(&file, &english).unwrap();
        let german = Settings { language: Some(Language::German), map_outline: false, ..Settings::default() };
        write(&file, &german).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), german.render());
        let beside: Vec<_> = std::fs::read_dir(file.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(beside, ["settings.txt"]);
        // A file that cannot be replaced is left as it was, and nothing beside it.
        std::fs::write(&file, "map_outline=no\n").unwrap();
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&file).unwrap();
            assert!(write(&file, &english).is_err());
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "map_outline=no\n");
        assert_eq!(std::fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_settings_that_take_effect_when_saved_do_and_reach_their_listeners() {
        for setting in &SETTINGS {
            let mut chosen = Settings { language: Some(Language::German), body_font: Some(Face::regular("SimSun")), ..Settings::default() };
            setting.change(&mut chosen);
            let mut from_main_menu = Settings::default();
            from_main_menu.take_immediate(&chosen, false);
            let mut from_in_game = Settings::default();
            from_in_game.take_immediate(&chosen, true);
            match setting.effect {
                Effect::NextStart => {
                    assert_eq!(from_main_menu, Settings::default(), "{}", setting.key);
                    assert_eq!(from_in_game, Settings::default(), "{}", setting.key);
                    assert!(!setting.editable_in_game(), "{}", setting.key);
                }
                Effect::NextSession { tells } => {
                    let mut expected = Settings::default();
                    setting.change(&mut expected);
                    assert_eq!(from_main_menu, expected, "{}", setting.key);
                    assert_eq!(from_in_game, Settings::default(), "{}", setting.key);
                    assert!(!setting.editable_in_game(), "{}", setting.key);
                    if let Some(listener) = tells {
                        assert!(listeners(false).contains(&listener), "{}", setting.key);
                        assert!(!listeners(true).contains(&listener), "{}", setting.key);
                    }
                }
                Effect::WhenSaved { tells } => {
                    let mut expected = Settings::default();
                    setting.change(&mut expected);
                    assert_eq!(from_main_menu, expected, "{}", setting.key);
                    assert_eq!(from_in_game, expected, "{}", setting.key);
                    assert!(setting.editable_in_game(), "{}", setting.key);
                    if let Some(listener) = tells {
                        assert!(listeners(false).contains(&listener), "{}", setting.key);
                        assert!(listeners(true).contains(&listener), "{}", setting.key);
                    }
                }
            }
            if setting.editable_in_game() {
                assert!(setting.page.editable_in_game(), "{}", setting.key);
            }
        }
        // Every settings page is editable in-game iff at least one setting on it is.
        for page in Page::ALL.into_iter().filter(|&p| p != Page::About) {
            assert_eq!(page.editable_in_game(), SETTINGS.iter().any(|s| s.page == page && s.editable_in_game()), "{page:?}");
        }
        // The language and the fonts wait for the next start.
        let mut current = Settings::default();
        current.take_immediate(&Settings { language: Some(Language::German), body_font: Some(Face::regular("SimSun")), ..Settings::default() }, false);
        assert_eq!(current, Settings::default());
        // Each part is told once; in-game saves never re-notify Achievements.
        assert_eq!(
            listeners(false),
            [Listener::GameSpeed, Listener::Achievements, Listener::Drawing, Listener::CameraZoom, Listener::ResponsiveUi, Listener::Sound]
        );
        assert_eq!(listeners(true), [Listener::GameSpeed, Listener::Drawing, Listener::CameraZoom, Listener::ResponsiveUi, Listener::Sound]);

        // Saving in-game preserves pending next-start and main-menu-only choices.
        let existing = Settings {
            language: Some(Language::Japanese),
            body_font: Some(Face::regular("Yu Gothic UI")),
            map_outline: false,
            achievements_outside_ironman: true,
            ..Settings::default()
        };
        let attempted = Settings {
            language: Some(Language::German),
            map_outline: true,
            achievements_outside_ironman: false,
            music_leveling: true,
            frame_rate_limit: FrameRateLimit::Hz(120),
            vsync: false,
            zoom_smoothing: 20,
            ..Settings::default()
        };
        assert_eq!(
            merge_for_save(&existing, &attempted, true),
            Settings { music_leveling: true, frame_rate_limit: FrameRateLimit::Hz(120), zoom_smoothing: 20, ..existing }
        );
    }

    #[test]
    fn every_setting_round_trips_through_the_file() {
        for setting in &SETTINGS {
            let base = Settings { language: Some(Language::English), ..Settings::default() };
            let mut changed = base.clone();
            setting.change(&mut changed);
            assert_ne!(changed, base, "{}", setting.key);
            match setting.storage {
                Storage::Harmony => {
                    assert_eq!(Settings::parse(&changed.render()), changed, "{}", setting.key);
                }
                Storage::Game => {
                    // Game-stored settings are omitted from Harmony's file and
                    // ignored if manually added there.
                    assert_eq!(changed.render(), base.render(), "{}", setting.key);
                    assert_eq!(Settings::parse(&format!("{}=no\n", setting.key)), Settings::default(), "{}", setting.key);
                }
            }
        }
        let mut every_harmony = Settings::default();
        for setting in SETTINGS.iter().filter(|s| s.storage == Storage::Harmony) {
            setting.change(&mut every_harmony);
        }
        assert_eq!(Settings::parse(&every_harmony.render()), every_harmony);
        // `game_settings_differ` detects changes exclusively on `Storage::Game` fields.
        assert!(!game_settings_differ(&Settings::default(), &every_harmony));
        assert!(game_settings_differ(&Settings::default(), &Settings { vsync: false, ..Settings::default() }));
    }

    #[test]
    fn an_unknown_or_unreadable_value_keeps_the_default() {
        for setting in SETTINGS.iter().filter(|s| s.storage == Storage::Harmony) {
            for value in ["maybe", "\"maybe\"", "", "-1", "1001", "YES"] {
                assert_eq!(Settings::parse(&format!("{}={value}\n", setting.key)), Settings::default(), "{}={value}", setting.key);
            }
            if !matches!(setting.shows, Shows::Slider { min, max, scale: 1, .. } if (min..=max).contains(&1))
                && !matches!(setting.shows, Shows::GameSpeed { .. })
            {
                assert_eq!(Settings::parse(&format!("{}=1\n", setting.key)), Settings::default(), "{}=1", setting.key);
            }
            // Away from the default, a line it cannot read keeps the one before.
            let mut changed = Settings::default();
            setting.change(&mut changed);
            assert_eq!(Settings::parse(&format!("{}{}=maybe\n", changed.render(), setting.key)), changed, "{}", setting.key);
        }
        assert_eq!(Settings::parse("zoom_smoothing=101\nzoom_step=1.04\nzoom_step=2.01\n"), Settings::default());
        assert_eq!(Settings::parse("zoom_step=1.2\n").zoom_step, 120);
        assert_eq!(Settings::parse("zoom_in_center=\"screen\"\nzoom_out_center=cursor\n").zoom_in_center, ZoomCenter::Screen);
        assert_eq!(Settings::parse("zoom_in_center=CURSOR\nzoom_out_center=center\n"), Settings::default());
        assert_eq!(Settings::parse("game_speed_1=0\ngame_speed_2=0.009\ngame_speed_3=1001\ngame_speed_4=NaN\ngame_speed_5=inf\n"), Settings::default());
        assert_eq!(Settings::parse("game_speed_3=7.5\ngame_speed_5=\"unlimited\"\n").game_speed_3, GameSpeed::days_per_second(7.5));
        assert_eq!(Settings::parse("unknown=yes\nmap_outlines=no\n"), Settings::default());
    }

    #[test]
    fn game_speed_presets_snap_and_round_trip() {
        for (idx, &rate) in GAME_SPEED_PRESETS.iter().enumerate() {
            let speed = GameSpeed::days_per_second(rate);
            assert!(speed.is_preset());
            assert_eq!(speed.slider_index(), idx as u32);
            assert_eq!(GameSpeed::from_slider_index(idx as u32), speed);
        }
        let unlimited_idx = GAME_SPEED_PRESETS.len() as u32;
        assert!(GameSpeed::Unlimited.is_preset());
        assert_eq!(GameSpeed::Unlimited.slider_index(), unlimited_idx);
        assert_eq!(GameSpeed::from_slider_index(unlimited_idx), GameSpeed::Unlimited);
        // Vanilla defaults align with exact presets.
        assert_eq!(DEFAULT_GAME_SPEEDS.map(GameSpeed::is_preset), [true; 5]);
        // Non-preset manual values snap to the nearest preset in log-space.
        let custom = GameSpeed::days_per_second(7.5);
        assert!(!custom.is_preset());
        assert_eq!(GameSpeed::from_slider_index(custom.slider_index()), GameSpeed::days_per_second(8.0));
        let very_fast = GameSpeed::days_per_second(100.0);
        assert!(!very_fast.is_preset());
        assert_eq!(GameSpeed::from_slider_index(very_fast.slider_index()), GameSpeed::days_per_second(60.0));
    }

    #[test]
    fn frame_rate_choices_include_display_and_chosen_rates_in_order() {
        use FrameRateLimit::*;
        let presets = vec![Hz(30), Hz(60), Hz(90), Hz(120), Hz(144), Hz(165), Hz(240), Unlimited];
        assert_eq!(frame_rate_choices(Display, 60), (presets.clone(), 1));
        assert_eq!(frame_rate_choices(Display, 144), (presets.clone(), 4));
        assert_eq!(frame_rate_choices(Unlimited, 60), (presets.clone(), 7));
        // A non-preset display refresh rate merges in order and starts selected.
        let with_180 = vec![Hz(30), Hz(60), Hz(90), Hz(120), Hz(144), Hz(165), Hz(180), Hz(240), Unlimited];
        assert_eq!(frame_rate_choices(Display, 180), (with_180.clone(), 6));
        assert_eq!(frame_rate_choices(Unlimited, 180), (with_180, 8));
        // Both a non-preset display rate and a non-preset configured limit stay visible.
        assert_eq!(frame_rate_choices(Hz(75), 180), (vec![Hz(30), Hz(60), Hz(75), Hz(90), Hz(120), Hz(144), Hz(165), Hz(180), Hz(240), Unlimited], 2));
        // Invalid or out-of-bounds display rates fall back to 60 Hz.
        assert_eq!(frame_rate_choices(Display, 0), (presets.clone(), 1));
        assert_eq!(frame_rate_choices(Hz(120), 0), (presets, 3));
    }

    #[test]
    fn every_setting_has_a_key_of_its_own() {
        let mut keys: Vec<&str> = vec!["language"];
        keys.extend(Role::ALL.iter().flat_map(|r| [format!("{}_font", r.key()), format!("{}_weight", r.key())]).map(|k| &*k.leak()));
        for setting in &SETTINGS {
            assert!(!keys.contains(&setting.key), "{} is taken", setting.key);
            keys.push(setting.key);
        }
    }
}
