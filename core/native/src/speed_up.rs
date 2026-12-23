//! Speed-up descriptors, switch validation, point-plan assembly, and answer
//! comparison (`ADR speed-ups-preserve-game-answers`).
//!
//! [`game_path`] uses a single relaxed atomic guard (`HAS_GAME_PATHS`) so both
//! developer `dev.toml` switches and player coexistence exclusions (such as
//! yielding `trigger-switch` to `eu4_perf_accel.dll`) work in every build with
//! negligible hot-path cost. In a player build (`not(feature = "dev")`),
//! [`checked`] compiles to constant `false`.
use super::points::Point;
use eu4_harmony_core_base::Result;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;

/// Monotonic sequence bumped whenever game state observable by UI may have
/// changed (executed commands, game console runs, discrete input, or direct
/// script mutations).
static WORLD_STATE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Records that world or UI-observable state may have changed.
#[inline]
pub fn note_world_state_changed() {
    WORLD_STATE_SEQ.fetch_add(1, Ordering::Release);
}

/// Returns the current world-state change sequence.
#[inline]
pub fn world_state_seq() -> u64 {
    WORLD_STATE_SEQ.load(Ordering::Acquire)
}

/// One speed-up.
pub struct SpeedUp {
    /// Its name in dev.toml and the report.
    pub name: &'static str,
    /// The group it is also named with: `frames`, `loading`, `memory`, `saving`, `ai`.
    pub group: &'static str,
    /// Its points, which are installed unless the game is left its own path.
    pub points: fn() -> Vec<Point>,
    /// Whether what it answers can be checked against the game's answer: its
    /// module then calls [`compared`] for each answer it checks.
    pub checkable: bool,
    /// Optional point transformation applied when checked against the game in
    /// a developer build (also applied when gathering declared points for
    /// offline checks).
    pub compare_points: Option<fn(&mut Vec<Point>)>,
}

impl SpeedUp {
    pub const fn new(name: &'static str, group: &'static str, points: fn() -> Vec<Point>, checkable: bool) -> Self {
        Self { name, group, points, checkable, compare_points: None }
    }

    #[cfg(any(test, feature = "dev"))]
    pub const fn with_compare(mut self, compare_points: fn(&mut Vec<Point>)) -> Self {
        self.compare_points = Some(compare_points);
        self
    }
}

/// A validated speed-up plan for one run (or test), with no fixed cap on the
/// number of registered speed-ups.
pub struct SpeedUpPlan {
    list: Box<[&'static SpeedUp]>,
    game_paths: Box<[bool]>,
    checked: Box<[bool]>,
    any_game_path: bool,
    any_checked: bool,
    #[cfg(feature = "dev")]
    counts: Box<[[AtomicU64; 2]]>,
}

impl SpeedUpPlan {
    /// Builds a validated plan from a single speed-up slice.
    pub fn new(list: &[&'static SpeedUp], game_paths: &[String], checked: &[String]) -> Result<Self> {
        Self::from_groups(&[list], game_paths, checked)
    }

    /// Builds a validated plan by composing multiple speed-up slices in order.
    pub fn from_groups(groups: &[&[&'static SpeedUp]], game_paths: &[String], checked: &[String]) -> Result<Self> {
        let list: Vec<&'static SpeedUp> = groups.iter().flat_map(|g| g.iter().copied()).collect();
        let game_paths = resolve_mask(&list, game_paths, "game-paths", |_| true)?;
        let mut checked = resolve_mask(&list, checked, "checked", |s| s.checkable)?;
        for (c, &gp) in checked.iter_mut().zip(&game_paths) {
            if gp {
                *c = false;
            }
        }
        let any_game_path = game_paths.iter().any(|&b| b);
        let any_checked = checked.iter().any(|&b| b);
        #[cfg(feature = "dev")]
        let counts = (0..list.len()).map(|_| [AtomicU64::new(0), AtomicU64::new(0)]).collect::<Vec<_>>().into_boxed_slice();
        Ok(Self {
            list: list.into_boxed_slice(),
            game_paths: game_paths.into_boxed_slice(),
            checked: checked.into_boxed_slice(),
            any_game_path,
            any_checked,
            #[cfg(feature = "dev")]
            counts,
        })
    }

    fn place(&self, speed_up: &SpeedUp) -> Option<usize> {
        self.list.iter().position(|s| std::ptr::eq(*s, speed_up)).or_else(|| self.list.iter().position(|s| s.name == speed_up.name))
    }

    pub fn is_game_path(&self, speed_up: &SpeedUp) -> bool {
        self.any_game_path && self.place(speed_up).is_some_and(|i| self.game_paths[i])
    }

    pub fn is_checked(&self, speed_up: &SpeedUp) -> bool {
        self.any_checked && self.place(speed_up).is_some_and(|i| self.checked[i])
    }

    pub fn game_path_names(&self) -> Vec<&'static str> {
        selected_names(&self.list, &self.game_paths)
    }

    pub fn checked_names(&self) -> Vec<&'static str> {
        selected_names(&self.list, &self.checked)
    }

    /// Every point declared across `groups` (including developer check-mode
    /// replacements), for offline byte verification.
    pub fn declared_points(groups: &[&[&'static SpeedUp]]) -> Vec<Point> {
        #[cfg(feature = "dev")]
        {
            let mut all: Vec<Point> = groups.iter().flat_map(|g| g.iter()).flat_map(|s| (s.points)()).collect();
            for s in groups.iter().flat_map(|g| g.iter()) {
                if let Some(replace) = s.compare_points {
                    replace(&mut all);
                }
            }
            all
        }
        #[cfg(not(feature = "dev"))]
        {
            groups.iter().flat_map(|g| g.iter()).flat_map(|s| (s.points)()).collect()
        }
    }

    /// Points to install for this plan: every speed-up not left to the game,
    /// plus `compare_points` for checked speed-ups.
    pub fn installed_points(&self) -> Vec<Point> {
        let mut all = Vec::new();
        for (i, s) in self.list.iter().enumerate() {
            if !self.game_paths[i] {
                all.extend((s.points)());
                if self.checked[i] {
                    if let Some(replace) = s.compare_points {
                        replace(&mut all);
                    }
                }
            }
        }
        all
    }

    pub fn report_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if self.any_game_path {
            lines.push(format!("speed-ups left to the game: {}", self.game_path_names().join(", ")));
        }
        if self.any_checked {
            lines.push(format!("speed-ups checked against the game: {}", self.checked_names().join(", ")));
        }
        lines
    }
}

fn selected_names(list: &[&'static SpeedUp], mask: &[bool]) -> Vec<&'static str> {
    list.iter().zip(mask).filter(|(_, &on)| on).map(|(s, _)| s.name).collect()
}

static PLAN: OnceLock<SpeedUpPlan> = OnceLock::new();
static HAS_GAME_PATHS: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "dev")]
static HAS_CHECKED: AtomicBool = AtomicBool::new(false);

/// Validates `game_paths` and `checked` against `groups` and installs the
/// active plan once at startup.
pub fn init(groups: &[&[&'static SpeedUp]], game_paths: &[String], checked: &[String]) -> Result<()> {
    let plan = SpeedUpPlan::from_groups(groups, game_paths, checked)?;
    let any_gp = plan.any_game_path;
    #[cfg(feature = "dev")]
    let any_chk = plan.any_checked;
    if PLAN.set(plan).is_ok() {
        HAS_GAME_PATHS.store(any_gp, Ordering::Release);
        #[cfg(feature = "dev")]
        HAS_CHECKED.store(any_chk, Ordering::Release);
    }
    Ok(())
}

/// Every speed-up's declared points (for offline checks and `Memory::at`).
pub fn declared_points(groups: &[&[&'static SpeedUp]]) -> Vec<Point> {
    SpeedUpPlan::declared_points(groups)
}

/// The points startup installs for the initialized plan.
pub fn installed_points(groups: &[&[&'static SpeedUp]]) -> Vec<Point> {
    match PLAN.get() {
        Some(plan) => plan.installed_points(),
        None => groups.iter().flat_map(|g| g.iter()).flat_map(|s| (s.points)()).collect(),
    }
}

/// Resolves `names` (speed-up names, group names, or `"all"`) against `all`
/// into a per-speed-up selection mask; an unknown or ineligible name is refused.
fn resolve_mask(all: &[&SpeedUp], names: &[String], list: &str, taking: impl Fn(&SpeedUp) -> bool) -> Result<Vec<bool>> {
    let mut mask = vec![false; all.len()];
    for name in names {
        let these: Vec<usize> = (0..all.len()).filter(|&i| name == "all" || all[i].name == name || all[i].group == name).collect();
        if these.is_empty() {
            let known: Vec<&str> = all.iter().map(|s| s.name).collect();
            return Err(format!("[test-switches] {list}: {name:?} is no speed-up, group or all; the speed-ups are {}", known.join(", ")));
        }
        let taken: Vec<usize> = these.iter().copied().filter(|&i| taking(all[i])).collect();
        if taken.is_empty() {
            return Err(format!("[test-switches] {list}: {name:?} cannot be checked against the game"));
        }
        for i in taken {
            mask[i] = true;
        }
    }
    Ok(mask)
}

/// Whether the speed-up is left to the game, which its points then are:
/// asked by code of it the game may reach without them.
#[inline]
pub fn game_path(speed_up: &SpeedUp) -> bool {
    if !HAS_GAME_PATHS.load(Ordering::Relaxed) {
        return false;
    }
    PLAN.get().is_some_and(|p| p.is_game_path(speed_up))
}

/// Whether what the speed-up answers is checked against the game's answer.
#[cfg(feature = "dev")]
#[inline]
pub fn checked(speed_up: &SpeedUp) -> bool {
    if !HAS_CHECKED.load(Ordering::Relaxed) {
        return false;
    }
    PLAN.get().is_some_and(|p| p.is_checked(speed_up))
}

#[cfg(not(feature = "dev"))]
#[inline(always)]
pub const fn checked(_speed_up: &SpeedUp) -> bool {
    false
}

/// A speed-up's first differences are each logged; after these, only when
/// their count reaches a power of two.
#[cfg(feature = "dev")]
const LOGGED: u64 = 20;

/// The speed-up's answer was checked against the game's: `same` when they
/// agreed, `what` saying what differed when they did not.
#[cfg(feature = "dev")]
pub fn compared(speed_up: &SpeedUp, same: bool, what: impl FnOnce() -> String) {
    let Some(plan) = PLAN.get() else { return };
    let Some(i) = plan.place(speed_up) else { return };
    let counts = &plan.counts[i];
    let checked = counts[0].fetch_add(1, Ordering::Relaxed) + 1;
    if same {
        return;
    }
    let differed = counts[1].fetch_add(1, Ordering::Relaxed) + 1;
    if differed <= LOGGED || differed.is_power_of_two() {
        log!("speed-up {}: differs from the game's: {} ({differed} of {checked} checked differ)", speed_up.name, what());
    }
}

#[cfg(not(feature = "dev"))]
#[inline(always)]
pub fn compared(_speed_up: &SpeedUp, _same: bool, _what: impl FnOnce() -> String) {}

/// How many of the speed-up's answers were checked, and how many of those
/// differed from the game's.
#[cfg(feature = "dev")]
pub fn differences(speed_up: &SpeedUp) -> (u64, u64) {
    let Some(plan) = PLAN.get() else { return (0, 0) };
    let Some(i) = plan.place(speed_up) else { return (0, 0) };
    let counts = &plan.counts[i];
    (counts[0].load(Ordering::Relaxed), counts[1].load(Ordering::Relaxed))
}

/// The startup report's lines: the speed-ups left to the game and checked;
/// none when every speed-up is on and none is checked.
pub fn report_lines() -> Vec<String> {
    PLAN.get().map_or_else(Vec::new, SpeedUpPlan::report_lines)
}

/// What came of the checks so far, one line a speed-up checked.
#[cfg(feature = "dev")]
pub fn check_lines() -> Vec<String> {
    let Some(plan) = PLAN.get() else { return Vec::new() };
    plan.list
        .iter()
        .enumerate()
        .filter(|(i, _)| plan.checked[*i])
        .map(|(i, s)| {
            let counts = &plan.counts[i];
            let checked = counts[0].load(Ordering::Relaxed);
            let differed = counts[1].load(Ordering::Relaxed);
            format!("{}: {checked} answer(s) checked, {differed} differing from the game's", s.name)
        })
        .collect()
}

#[cfg(not(feature = "dev"))]
pub fn check_lines() -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p_main() -> Vec<Point> {
        vec![Point::keep(0x1000usize, "90", "main")]
    }
    fn replace_cmp(points: &mut Vec<Point>) {
        points.push(Point::keep(0x3000usize, "90", "compare"));
    }

    static S_A: SpeedUp = SpeedUp::new("alpha", "saving", p_main, true).with_compare(replace_cmp);
    static S_B: SpeedUp = SpeedUp::new("beta", "saving", p_main, false);
    static S_C: SpeedUp = SpeedUp::new("gamma", "frames", p_main, true);

    #[test]
    fn plan_assembles_installed_and_compare_points_across_groups() {
        let g1 = [&S_A, &S_B];
        let g2 = [&S_C];
        // Alpha checked, beta enabled, gamma left to game.
        let plan = SpeedUpPlan::from_groups(&[&g1, &g2], &["gamma".into()], &["all".into()]).unwrap();
        assert!(!plan.is_game_path(&S_A) && plan.is_checked(&S_A));
        assert!(!plan.is_game_path(&S_B) && !plan.is_checked(&S_B));
        assert!(plan.is_game_path(&S_C) && !plan.is_checked(&S_C));
        assert_eq!(plan.game_path_names(), ["gamma"]);
        assert_eq!(plan.checked_names(), ["alpha"]);
        let whats: Vec<_> = plan.installed_points().into_iter().map(|p| p.what).collect();
        assert_eq!(whats, ["main", "compare", "main"]);
        assert_eq!(plan.report_lines(), ["speed-ups left to the game: gamma", "speed-ups checked against the game: alpha"]);

        // Both saving items left to game -> only gamma's points installed.
        let left = SpeedUpPlan::from_groups(&[&g1, &g2], &["saving".into()], &[]).unwrap();
        assert!(left.is_game_path(&S_A) && left.is_game_path(&S_B) && !left.is_game_path(&S_C));
        assert_eq!(left.installed_points().len(), 1);
    }

    #[test]
    fn plan_scales_past_128_speed_ups() {
        static ITEMS: [SpeedUp; 130] = [const { SpeedUp::new("item", "loading", p_main, true) }; 130];
        let refs: Vec<&'static SpeedUp> = ITEMS.iter().collect();
        let plan = SpeedUpPlan::new(&refs, &[], &["all".into()]).unwrap();
        assert_eq!(plan.checked_names().len(), 130);
        assert!(plan.is_checked(&ITEMS[129]));
        assert!(!plan.is_game_path(&ITEMS[129]));
    }
}
