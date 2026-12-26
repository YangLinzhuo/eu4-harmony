//! `cargo xtask scenario`: plays scenarios (GLOSSARY), courses of play in
//! the real game driven through remote control, and writes one report of
//! them (docs/dev-tools.md#scenarios).
//!
//! The runner does everything but the playing: it finds Steam ready, builds
//! each build the scenarios named need, with the test games' pipes, claims
//! a test game for each scenario, named `<owner>-<scenario>-<six letters
//! and digits>` so that no other run's is it, starts it hidden, hands the
//! scenario the game at its main menu, tells how it ended, and releases the
//! claim, whatever ends the run: an error, a panic or Ctrl-C
//! (docs/dev-tools.md#test-games). Only cargo, for the builds, and the game run as
//! programs of their own.
mod achievements;
mod campaign;
mod cli;
mod concurrency;
mod coverage;
mod crash_dumps;
mod drawing_crossings;
mod extension_actions;
mod extension_perf;
mod extensions;
mod features;
mod font_growth;
mod framework_ui;
mod game;
mod late;
mod leak;
mod logs;
mod mod_compat;
mod on_actions;
mod perf;
mod quarantine;
mod repairs;
mod sessions;
mod snapshot;
mod sweep;
mod text;
mod visual;
mod windows;

pub use game::{days_between, Game, Played, Stop};

use crate::{
    claim::{self, GameEnd},
    files, repo, Result,
};
use eu4_harmony_folders::UserFolder;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};

/// The builds a scenario may need.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Build {
    /// The player build, with the test games' pipes only, which name the
    /// pipe and nothing else.
    Player,
    /// A developer build with all development tools compiled in and configured
    /// per scenario via `dev.toml`.
    Dev,
}

impl Build {
    pub fn name(self) -> &'static str {
        match self {
            Self::Player => "player",
            Self::Dev => "developer",
        }
    }

    /// The core's features that make it: always the test games' pipes, for
    /// a test game is where it plays.
    fn features(self) -> &'static str {
        match self {
            Self::Player => "eu4-harmony-core/dev-test-games",
            Self::Dev => "eu4-harmony-core/dev",
        }
    }
}

/// One of a scenario's parameters: its name, its value in the code, and what
/// it is.
#[derive(Clone, Copy)]
pub struct Parameter {
    pub name: &'static str,
    pub default: &'static str,
    pub about: &'static str,
}

/// A scenario's parameters for a run: each as the code has it, or as the
/// command line gave it.
#[derive(Debug, Default)]
pub struct Parameters(BTreeMap<String, String>);

impl Parameters {
    /// The parameters of `scenario`, with the values `given` for its name;
    /// one it does not have, or a number or flag of another kind, is refused.
    fn of(scenario: &dyn Scenario, given: &[(String, String, String)]) -> Result<Self> {
        let mut values: BTreeMap<String, String> = scenario.parameters().iter().map(|p| (p.name.to_string(), p.default.to_string())).collect();
        for (name, parameter, value) in given.iter().filter(|(name, _, _)| name == scenario.name()) {
            let Some(declared) = scenario.parameters().iter().find(|p| p.name == parameter) else {
                return Err(format!("{name} has no parameter {parameter}; cargo xtask scenario lists them"));
            };
            let kind_holds = if declared.default.parse::<u32>().is_ok() {
                value.parse::<u32>().is_ok()
            } else if matches!(declared.default, "true" | "false") {
                matches!(value.as_str(), "true" | "false")
            } else {
                true
            };
            if !kind_holds {
                return Err(format!("--{name}.{parameter} {value}: of the kind of {}", declared.default));
            }
            values.insert(parameter.clone(), value.clone());
        }
        Ok(Self(values))
    }

    pub fn text(&self, name: &str) -> String {
        self.0.get(name).cloned().unwrap_or_default()
    }

    pub fn number(&self, name: &str) -> Played<u32> {
        self.text(name).parse().map_err(|_| Stop::Failed(format!("the parameter {name} is not a whole number")))
    }

    pub fn flag(&self, name: &str) -> Played<bool> {
        match self.text(name).as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            other => Err(Stop::Failed(format!("the parameter {name} is {other:?}, not true or false"))),
        }
    }

    fn map(&self) -> BTreeMap<String, Value> {
        self.0.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect()
    }
}

/// A course of play in the real game.
pub trait Scenario: Sync {
    fn name(&self) -> &'static str;
    /// What it plays and measures, in a line.
    fn about(&self) -> &'static str;
    /// The build it plays on with these parameters.
    fn build(&self, parameters: &Parameters) -> Build;
    /// About how long it plays with its parameters as the code has them.
    fn minutes(&self) -> u32;
    /// Whether it plays with no other test game running beside it, as one
    /// that measures what the game costs the computer does.
    fn alone(&self) -> bool {
        false
    }
    /// Whether this scenario intentionally triggers a controlled crash and
    /// checks its own crash logs and dumps.
    fn expects_crash(&self) -> bool {
        false
    }
    /// Substrings of framework log lines intentionally produced and validated
    /// by this scenario (ignored by the global zero-tolerance log audit).
    fn expected_log_patterns(&self) -> &'static [&'static str] {
        &[]
    }
    fn parameters(&self) -> &'static [Parameter];
    /// Plays the game, handed at its main menu, keeping in `record` what it
    /// found as it goes: a scenario that ends early keeps what it had.
    fn play(&self, game: &mut Game, parameters: &Parameters, record: &mut Value) -> Played<()>;
    /// The saves of the player's it loads, by their names as `menu.saves`
    /// gives them, copied into its test game before it starts.
    /// The developer tools' options its core starts with, in place of the
    /// checkout's `dev.toml`; defaults to empty so scenarios never inherit
    /// local developer options.
    fn options(&self, _parameters: &Parameters) -> Option<String> {
        Some(String::new())
    }
    fn saves(&self, _parameters: &Parameters) -> Vec<String> {
        Vec::new()
    }
    /// The test mods it puts in its test game's playset: folders of Harmony
    /// mods .
    fn mods(&self, _parameters: &Parameters) -> Vec<PathBuf> {
        Vec::new()
    }
    /// Its sections of the report, from its record; headings from `###`.
    fn report(&self, record: &Value) -> Vec<String>;
}

/// A scenario with a strongly-typed `Record` shared between playing and
/// reporting so key names cannot drift across `report.json` round-trips.
///
/// Partial records populated before an early failure are still serialized into
/// the run's `report.json`, and `report` decodes the exact same type.
pub(crate) trait TypedScenario: Sync {
    type Record: Default + Serialize + DeserializeOwned;

    fn name(&self) -> &'static str;
    fn about(&self) -> &'static str;
    fn build(&self, parameters: &Parameters) -> Build;
    fn minutes(&self) -> u32;
    fn alone(&self) -> bool {
        false
    }
    fn expects_crash(&self) -> bool {
        false
    }
    fn expected_log_patterns(&self) -> &'static [&'static str] {
        &[]
    }
    fn parameters(&self) -> &'static [Parameter];
    fn options(&self, _parameters: &Parameters) -> Option<String> {
        Some(String::new())
    }
    fn saves(&self, _parameters: &Parameters) -> Vec<String> {
        Vec::new()
    }
    fn mods(&self, _parameters: &Parameters) -> Vec<PathBuf> {
        Vec::new()
    }
    fn play_record(&self, game: &mut Game, parameters: &Parameters, record: &mut Self::Record) -> Played<()>;
    fn report_record(&self, record: &Self::Record) -> Vec<String>;
}

impl<T: TypedScenario> Scenario for T {
    fn name(&self) -> &'static str {
        TypedScenario::name(self)
    }

    fn about(&self) -> &'static str {
        TypedScenario::about(self)
    }

    fn build(&self, parameters: &Parameters) -> Build {
        TypedScenario::build(self, parameters)
    }

    fn minutes(&self) -> u32 {
        TypedScenario::minutes(self)
    }

    fn alone(&self) -> bool {
        TypedScenario::alone(self)
    }

    fn expects_crash(&self) -> bool {
        TypedScenario::expects_crash(self)
    }

    fn expected_log_patterns(&self) -> &'static [&'static str] {
        TypedScenario::expected_log_patterns(self)
    }

    fn parameters(&self) -> &'static [Parameter] {
        TypedScenario::parameters(self)
    }

    fn options(&self, parameters: &Parameters) -> Option<String> {
        TypedScenario::options(self, parameters)
    }

    fn saves(&self, parameters: &Parameters) -> Vec<String> {
        TypedScenario::saves(self, parameters)
    }

    fn mods(&self, parameters: &Parameters) -> Vec<PathBuf> {
        TypedScenario::mods(self, parameters)
    }

    fn play(&self, game: &mut Game, parameters: &Parameters, record: &mut Value) -> Played<()> {
        let mut typed = T::Record::default();
        let outcome = TypedScenario::play_record(self, game, parameters, &mut typed);
        if let Ok(value) = serde_json::to_value(&typed) {
            *record = value;
        }
        outcome
    }

    fn report(&self, record: &Value) -> Vec<String> {
        match serde_json::from_value::<T::Record>(record.clone()) {
            Ok(typed) => TypedScenario::report_record(self, &typed),
            Err(e) => vec![format!("Record could not be decoded for {}: {e}", TypedScenario::name(self))],
        }
    }
}

fn all() -> Vec<&'static dyn Scenario> {
    vec![
        &sweep::Sweep,
        &sessions::Sessions,
        &campaign::Campaign,
        &on_actions::OnActions,
        &features::Features,
        &text::Text,
        &mod_compat::ModCompat,
        &concurrency::Concurrency,
        &drawing_crossings::DrawingCrossings,
        &framework_ui::FrameworkUi,
        &achievements::Achievements,
        &extension_actions::ExtensionActions,
        &extension_perf::ExtensionPerf,
        &extensions::Extensions,
        &windows::Windows,
        &repairs::Repairs,
        &quarantine::Quarantine,
        &font_growth::FontGrowth,
        &crash_dumps::CrashDumps,
        &cli::Cli,
        &late::LONG_1800,
        &late::CHECKED,
        &perf::PERF_EARLY,
        &perf::PERF_LATE,
        &leak::GROWTH,
        &leak::LEAK,
    ]
}

fn find(name: &str) -> Option<&'static dyn Scenario> {
    all().into_iter().find(|s| s.name() == name)
}

/// Renderer for `report.md`, including historical `perf` records from before
/// `perf` became a set of `perf-early` and `perf-late`.
fn find_reporter(name: &str) -> Option<&'static dyn Scenario> {
    find(name).or_else(|| (name == "perf").then_some(&perf::PERF_EARLY as &dyn Scenario))
}

/// A name for several scenarios played together, as if named one by one.
pub struct Set {
    pub name: &'static str,
    pub about: &'static str,
    pub scenarios: &'static [&'static str],
    /// How many of them play at once unless `--jobs` says.
    pub jobs: usize,
}

/// The sets, in `cargo xtask scenario`'s list after the scenarios.
const SETS: &[Set] = &[
    Set {
        name: "release",
        about: "the release gate: end-to-end framework regression checks across the real game",
        scenarios: &[
            "sweep",
            "sessions",
            "campaign",
            "on-actions",
            "features",
            "text",
            "mod-compat",
            "concurrency",
            "drawing-crossings",
            "framework-ui",
            "achievements",
            "extension-actions",
            "extensions",
            "windows",
            "repairs",
            "quarantine",
            "font-growth",
            "crash-dumps",
            "cli",
            "long-1800",
            "checked",
        ],
        jobs: claim::AT_ONCE,
    },
    Set {
        name: "smoke",
        about: "fast daily real-game check: player campaign actions plus live extension actions and signals",
        scenarios: &["campaign", "extension-actions"],
        jobs: claim::AT_ONCE,
    },
    Set {
        name: "perf",
        about: "the standard performance suite: early (1444, Ming) and late (1780, rank-1 great power) in observe mode",
        scenarios: &["perf-early", "perf-late"],
        jobs: 1,
    },
];

/// Expands set-level parameters (`--<set>.<param> <value>`) onto every member
/// scenario in that set that declares `<param>`, preserving explicit
/// per-scenario parameters in command-line order.
fn expand_parameters(asked_names: &[String], played_names: &[String], raw: &[(String, String, String)]) -> Result<Vec<(String, String, String)>> {
    let mut out = Vec::new();
    for (target, parameter, value) in raw {
        if let Some(set) = SETS.iter().find(|s| s.name == target) {
            if !asked_names.iter().any(|n| n == target) {
                return Err(format!("--{target}.{parameter} is for a scenario set this run does not play"));
            }
            let members = expanded(&[set.name.to_string()]);
            let mut matched = 0usize;
            for member in &members {
                if let Some(scenario) = find(member) {
                    if scenario.parameters().iter().any(|p| p.name == parameter) {
                        out.push((member.clone(), parameter.clone(), value.clone()));
                        matched += 1;
                    }
                }
            }
            if matched == 0 {
                return Err(format!("{target} has no parameter {parameter}; cargo xtask scenario lists them"));
            }
        } else {
            if !played_names.iter().any(|n| n == target) {
                return Err(format!("--{target}.{parameter} is for a scenario this run does not play"));
            }
            out.push((target.clone(), parameter.clone(), value.clone()));
        }
    }
    Ok(out)
}

/// The names asked for, each set's in its place by the scenarios it names,
/// a set it names by its own.
fn expanded(names: &[String]) -> Vec<String> {
    names
        .iter()
        .flat_map(|name| match SETS.iter().find(|set| set.name == name) {
            Some(set) => expanded(&set.scenarios.iter().map(|s| s.to_string()).collect::<Vec<_>>()),
            None => vec![name.clone()],
        })
        .collect()
}

fn missing_saves(playing: &[(&dyn Scenario, Parameters)], saves_dir: &Path) -> Vec<String> {
    let mut missing = Vec::new();
    for (scenario, parameters) in playing {
        for save in scenario.saves(parameters) {
            if let Err(err) = crate::saves::resolve_save(&save, saves_dir) {
                missing.push(format!("{}: {err}", scenario.name()));
            }
        }
    }
    missing
}

/// How long a crash dump may take to read before the report goes without it.
pub(crate) const READING_A_DUMP: Duration = Duration::from_secs(180);
/// How long a test game that crashed may take to end on its own, its crash
/// handler writing its dump, before it is ended.
pub(crate) const CRASH_HANDLER: Duration = Duration::from_secs(60);

const USAGE: &str =
    "cargo xtask scenario [<name>... --owner <name> [--out <dir>] [--jobs <n>] [--exclusive] [--game-dir <dir>] [--<name>.<parameter> <value>]...] | --from-report <dir>";

/// What the command line asked for.
#[derive(Debug, Default, PartialEq)]
struct Asked {
    names: Vec<String>,
    out: Option<PathBuf>,
    owner: Option<String>,
    /// How many scenarios play at once, each in a test game of its own.
    jobs: Option<usize>,
    /// Run all requested scenarios sequentially under one exclusive hold.
    exclusive: bool,
    game_dir: Option<PathBuf>,
    from_report: Option<PathBuf>,
    /// Scenario, parameter and value.
    parameters: Vec<(String, String, String)>,
}

fn parse(raw: &[String]) -> Result<Asked> {
    let mut asked = Asked::default();
    let mut words = raw.iter();
    while let Some(word) = words.next() {
        let mut value = |key: &str| words.next().cloned().ok_or_else(|| format!("--{key} needs a value"));
        match word.strip_prefix("--") {
            Some("out") => asked.out = Some(value("out")?.into()),
            Some("owner") => asked.owner = Some(value("owner")?),
            Some("jobs") => {
                let n = value("jobs")?;
                asked.jobs = Some(n.parse().ok().filter(|&n| n > 0).ok_or_else(|| format!("--jobs {n}: a whole number above 0"))?);
            }
            Some("exclusive") => asked.exclusive = true,
            Some("game-dir") => asked.game_dir = Some(value("game-dir")?.into()),
            Some("from-report") => asked.from_report = Some(value("from-report")?.into()),
            Some(key) => match key.split_once('.') {
                Some((name, parameter)) => asked.parameters.push((name.into(), parameter.into(), value(key)?)),
                None => return Err(format!("unknown option --{key}; {USAGE}")),
            },
            None => asked.names.push(word.clone()),
        }
    }
    Ok(asked)
}

/// Resolves effective concurrency for a scenario run, rejecting explicit
/// `--jobs > 1` when running with `--exclusive` or inside an enclosing
/// `EU4_HARMONY_EXCLUSIVE` scope.
fn resolve_jobs(asked_jobs: Option<usize>, asked_names: &[String], exclusive_flag: bool, in_exclusive_scope: bool) -> Result<usize> {
    if exclusive_flag {
        if let Some(n) = asked_jobs.filter(|&n| n > 1) {
            return Err(format!("--exclusive cannot be combined with --jobs {n}: exclusive mode runs one test game at a time"));
        }
        return Ok(1);
    }
    if in_exclusive_scope {
        if let Some(n) = asked_jobs.filter(|&n| n > 1) {
            return Err(format!("--jobs {n} cannot be used inside an active exclusive scope: exclusive mode runs one test game at a time"));
        }
        return Ok(1);
    }
    let jobs = asked_jobs.unwrap_or_else(|| SETS.iter().filter(|set| asked_names.contains(&set.name.to_string())).map(|set| set.jobs).max().unwrap_or(1));
    // More would only wait at their starts for one of the test games that
    // run at once on the computer.
    if jobs > claim::AT_ONCE {
        println!("--jobs {jobs}: {} at a time, as at most {} test games run at once", claim::AT_ONCE, claim::AT_ONCE);
    }
    Ok(jobs.min(claim::AT_ONCE))
}

pub fn run(raw: &[String]) -> Result<()> {
    let asked = parse(raw)?;
    if let Some(dir) = &asked.from_report {
        let path = dir.join("report.json");
        let text = std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let report: ScenarioReport = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("{}: {e}", path.display()))?;
        write(&dir.join("report.md"), &markdown(&report))?;
        println!("report: {}", dir.join("report.md").display());
        return Ok(());
    }
    if asked.names.is_empty() {
        list();
        return Ok(());
    }
    let names = expanded(&asked.names);
    let expanded_params = expand_parameters(&asked.names, &names, &asked.parameters)?;
    let mut playing = Vec::new();
    for name in &names {
        let scenario = find(name).ok_or_else(|| format!("no scenario {name}; cargo xtask scenario lists them"))?;
        playing.push((scenario, Parameters::of(scenario, &expanded_params)?));
    }
    let missing = missing_saves(&playing, &crate::saves::saves_dir()?);
    if !missing.is_empty() {
        return Err(format!(
            "missing required test saves:\n  {}\nrun `cargo xtask saves fetch` or override the save parameters with explicit file paths",
            missing.join("\n  ")
        ));
    }
    let owner = claim::named_owner(asked.owner.as_deref())?;
    let inherited_exclusive = claim::inherited_exclusive();
    if let Some(tok) = inherited_exclusive.as_deref() {
        claim::verify_active_exclusive(tok)?;
    }
    let exclusive_run = asked.exclusive || inherited_exclusive.is_some();
    let jobs = resolve_jobs(asked.jobs, &asked.names, asked.exclusive, inherited_exclusive.is_some())?;
    let game_dir = match &asked.game_dir {
        Some(dir) => dir.clone(),
        None => crate::game::dir()?,
    };
    crate::game::steam_ready()?;

    let out = asked.out.clone().unwrap_or_else(|| repo().join("target").join("scenarios").join(stamp().1));
    std::fs::create_dir_all(&out).map_err(|e| format!("cannot make {}: {e}", out.display()))?;
    println!("report folder: {}", out.display());
    let interrupts = Interrupts::catch();
    let ended = play_at_once(&playing, &owner, jobs, exclusive_run, inherited_exclusive.as_deref(), &game_dir, &out);
    drop(interrupts);
    ended
}

/// Set by Ctrl-C or Ctrl-Break while scenarios play: the scenario playing
/// ends with the game, the others are not played, and the runner gives the
/// game back.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// The run was interrupted.
pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

/// Catches Ctrl-C and Ctrl-Break while it lives: the first sets
/// [`INTERRUPTED`]; another ends the runner at once, as without it, leaving
/// the claim to run out.
pub(crate) struct Interrupts;

impl Interrupts {
    pub(crate) fn catch() -> Self {
        INTERRUPTED.store(false, Ordering::SeqCst);
        unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(on_ctrl), 1) };
        Self
    }
}

impl Drop for Interrupts {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(on_ctrl), 0) };
    }
}

/// Windows calls it, on a thread of its own, for a console's Ctrl-C or
/// Ctrl-Break; it says whether it took the event.
unsafe extern "system" fn on_ctrl(kind: u32) -> windows_sys::core::BOOL {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT};
    if (kind == CTRL_C_EVENT || kind == CTRL_BREAK_EVENT) && !INTERRUPTED.swap(true, Ordering::SeqCst) {
        println!("interrupted: ending the game and giving it back; again to end at once, leaving the claim");
        return 1;
    }
    0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Passed,
    Failed,
    Crashed,
    Hung,
    Unfinished,
    #[serde(rename = "not played")]
    NotPlayed,
}

impl Outcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Crashed => "crashed",
            Self::Hung => "hung",
            Self::Unfinished => "unfinished",
            Self::NotPlayed => "not played",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct CrashEnded {
    exit_code: String,
    said: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct CrashSummary {
    folder: Option<String>,
    ended: Option<CrashEnded>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    exception: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    stack: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    log: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    framework_log: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct RunEntry {
    name: String,
    about: String,
    build: String,
    #[serde(default)]
    parameters: BTreeMap<String, Value>,
    outcome: Outcome,
    ended: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    minutes: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    games_beside: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    alone: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    framework_troubles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    game_error_log_issues: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unexpected_crashes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    crash: Option<CrashSummary>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    record: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ScenarioReport {
    date: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    owner: String,
    #[serde(default)]
    scenarios: Vec<RunEntry>,
    #[serde(default)]
    to_come: Vec<String>,
}

/// Internal seam for external runner side effects (`claim::user_dir` and
/// `cdb.exe` dump stack reading) so [`play_with`]'s release-gate verdict
/// pipeline is unit-tested in-process over temp folders.
trait RunnerEnv {
    fn user_dir(&self, owner: &str) -> Result<PathBuf>;
    fn read_dump_stack(&self, dump: &Path, log: &Path, build: &Path) -> Vec<String>;
}

struct RealEnv;

impl RunnerEnv for RealEnv {
    fn user_dir(&self, owner: &str) -> Result<PathBuf> {
        claim::user_dir(owner)
    }

    fn read_dump_stack(&self, dump: &Path, log: &Path, build: &Path) -> Vec<String> {
        crate::crash_dump::read_tail(dump, log, &[build.to_path_buf()], &[".ecxr", "kn 20"], READING_A_DUMP, 24)
    }
}

/// Writes the report of the scenarios `played`; fails when one did not pass.
fn reported(owner: &str, played: &[RunEntry], out: &Path) -> Result<()> {
    write_report(owner, played, &[], out)?;
    println!("report: {}", out.join("report.md").display());
    let failed = played.iter().filter(|p| p.outcome != Outcome::Passed).count();
    if failed > 0 {
        return Err(format!("{failed} of {} scenarios did not pass", played.len()));
    }
    Ok(())
}

/// Writes the report of the scenarios `played` so far, and of those still
/// `to_come`, which a run in progress has.
fn write_report(owner: &str, played: &[RunEntry], to_come: &[&str], out: &Path) -> Result<()> {
    let report =
        ScenarioReport { date: stamp().0, owner: owner.to_string(), scenarios: played.to_vec(), to_come: to_come.iter().map(|s| (*s).to_string()).collect() };
    write(&out.join("report.json"), &serde_json::to_string_pretty(&report).expect("JSON"))?;
    write(&out.join("report.md"), &markdown(&report))
}

/// Plays the scenarios `jobs` at a time, each in a test game of its own
/// claimed as `<owner>-<scenario>-<suffix>`, the longest first, and those that
/// play alone after the rest under one continuous exclusive hold (or all
/// scenarios sequentially under one exclusive hold when `exclusive_run` is
/// set); and writes the report, in the order they were named. Each build they
/// need is made first and copied aside, into the report's folder, before any
/// exclusive hold is requested, so compiling never blocks test games.
fn play_at_once(
    playing: &[(&dyn Scenario, Parameters)],
    owner: &str,
    jobs: usize,
    exclusive_run: bool,
    inherited_exclusive: Option<&str>,
    game_dir: &Path,
    out: &Path,
) -> Result<()> {
    let mut made: Vec<(Build, std::result::Result<PathBuf, String>)> = Vec::new();
    for build in builds(playing) {
        let copy = match interrupted() {
            true => Err("the run was interrupted".to_string()),
            false => {
                println!("building the {} build", build.name());
                files::build(Some(build.features())).and_then(|()| set_aside(build, out))
            }
        };
        made.push((build, copy));
    }
    let build_of = |i: usize| {
        let (s, p) = &playing[i];
        made.iter().find(|(b, _)| *b == s.build(p)).map(|(_, copy)| copy.clone()).expect("every build was made")
    };
    let played: Mutex<Vec<Option<RunEntry>>> = Mutex::new(vec![None; playing.len()]);
    let record_entry = |i: usize, entry: RunEntry| {
        let mut played = played.lock().unwrap_or_else(|e| e.into_inner());
        played[i] = Some(entry);
        // The report so far, after each scenario: what a long run has come
        // to while it goes on.
        let so_far: Vec<RunEntry> = played.iter().flatten().cloned().collect();
        let to_come: Vec<&str> = (0..playing.len()).filter(|&j| played[j].is_none()).map(|j| playing[j].0.name()).collect();
        if let Err(e) = write_report(owner, &so_far, &to_come, out) {
            println!("the report so far: {e}");
        }
    };
    let play_one = |i: usize, exclusive_token: Option<&str>| {
        let (scenario, parameters) = &playing[i];
        let entry = play_claimed(*scenario, parameters, &format!("{owner}-{}-{}", scenario.name(), suffix()), &build_of(i), exclusive_token, game_dir, out);
        record_entry(i, entry);
    };
    let exclusive_release_err: Mutex<Option<String>> = Mutex::new(None);
    let run_exclusive_batch = |indices: &[usize]| {
        if indices.is_empty() {
            return;
        }
        if interrupted() {
            for &i in indices {
                let (scenario, parameters) = &playing[i];
                record_entry(i, not_played(*scenario, parameters, "the run was interrupted"));
            }
            return;
        }
        // Skip acquiring the exclusive queue when every scenario in the batch
        // already failed to build, so a failed build never drains other runs.
        if !indices.iter().any(|&i| build_of(i).is_ok()) {
            for &i in indices {
                let (scenario, parameters) = &playing[i];
                let reason = build_of(i).unwrap_err();
                record_entry(i, not_played(*scenario, parameters, &reason));
            }
            return;
        }
        let names: Vec<&str> = indices.iter().map(|&i| playing[i].0.name()).collect();
        let purpose = format!("scenario {}", names.join(", "));
        if let Err(e) = claim::within_exclusive_scope(owner, &purpose, inherited_exclusive, &interrupted, |scope| {
            for &i in indices {
                play_one(i, Some(&scope.token));
            }
            Ok(())
        }) {
            let reason = if interrupted() { "the run was interrupted".to_string() } else { format!("exclusive hold failed: {e}") };
            let mut recorded_unplayed = false;
            for &i in indices {
                let is_done = played.lock().unwrap_or_else(|e| e.into_inner())[i].is_some();
                if !is_done {
                    let (scenario, parameters) = &playing[i];
                    record_entry(i, not_played(*scenario, parameters, &reason));
                    recorded_unplayed = true;
                }
            }
            if !recorded_unplayed {
                println!("releasing the exclusive hold failed: {e}");
                let mut slot = exclusive_release_err.lock().unwrap_or_else(|e| e.into_inner());
                if slot.is_none() {
                    *slot = Some(format!("releasing the exclusive hold: {e}"));
                }
            }
        }
    };

    if exclusive_run {
        let all_indices: Vec<usize> = (0..playing.len()).collect();
        run_exclusive_batch(&all_indices);
    } else {
        let mut together: Vec<usize> = (0..playing.len()).filter(|&i| !playing[i].0.alone()).collect();
        together.sort_by_key(|&i| std::cmp::Reverse(playing[i].0.minutes()));
        let queue = Mutex::new(VecDeque::from(together));
        std::thread::scope(|s| {
            for _ in 0..jobs {
                s.spawn(|| loop {
                    // Taken off the queue first, so that the lock is not held
                    // while the scenario plays.
                    let next = queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
                    match next {
                        Some(i) => play_one(i, None),
                        None => break,
                    }
                });
            }
        });
        let alone_indices: Vec<usize> = (0..playing.len()).filter(|&i| playing[i].0.alone()).collect();
        run_exclusive_batch(&alone_indices);
    }
    let played: Vec<RunEntry> = played.into_inner().unwrap_or_else(|e| e.into_inner()).into_iter().flatten().collect();
    let report_res = reported(owner, &played, out);
    let release_err = exclusive_release_err.into_inner().unwrap_or_else(|e| e.into_inner());
    match (report_res, release_err) {
        (Err(e), Some(rel)) => Err(format!("{e}; {rel}")),
        (Err(e), None) => Err(e),
        (Ok(()), Some(rel)) => Err(rel),
        (Ok(()), None) => Ok(()),
    }
}

/// Six lowercase letters and digits, new at each call: what makes a
/// scenario's test game's name its own.
fn suffix() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut n = std::collections::hash_map::RandomState::new().build_hasher().finish();
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    n ^= hasher.finish();
    (0..6)
        .map(|_| {
            let digit = (n % 36) as u8;
            n /= 36;
            char::from(if digit < 10 { b'0' + digit } else { b'a' + digit - 10 })
        })
        .collect()
}

/// Copies the core just built, and its symbols, into the report's folder:
/// where its scenarios start it from, and where their crash dumps are read
/// with.
fn set_aside(build: Build, out: &Path) -> Result<PathBuf> {
    let to = out.join("builds").join(build.name().replace(' ', "-"));
    std::fs::create_dir_all(&to).map_err(|e| format!("cannot make {}: {e}", to.display()))?;
    for file in ["eu4_harmony_core.dll", "eu4_harmony_core.pdb"] {
        let from = crate::built().join(file);
        std::fs::copy(&from, to.join(file)).map_err(|e| format!("cannot copy {} to {}: {e}", from.display(), to.display()))?;
    }
    Ok(to)
}

/// Plays one scenario in a test game of its own, claimed as `owner` for it
/// and released after, with the core of `build`.
fn play_claimed(
    scenario: &dyn Scenario,
    parameters: &Parameters,
    owner: &str,
    build: &std::result::Result<PathBuf, String>,
    exclusive_token: Option<&str>,
    game_dir: &Path,
    out: &Path,
) -> RunEntry {
    let build = match (build, interrupted()) {
        (Err(e), _) => return not_played(scenario, parameters, e),
        (Ok(_), true) => return not_played(scenario, parameters, "the run was interrupted"),
        (Ok(build), false) => build,
    };
    let run = match claim::claim_for_run_in_exclusive(owner, &format!("scenario {}", scenario.name()), game_dir, exclusive_token) {
        Ok(run) => run,
        Err(e) => return not_played(scenario, parameters, &format!("no test game for it: {e}")),
    };
    let played = claim::play_within(&run, &interrupted, || {
        let mut game = Game::new(owner, game_dir)?;
        game.build(build.clone());
        Ok(play(scenario, parameters, &mut game, owner, build, out))
    });
    played.unwrap_or_else(|e| not_played(scenario, parameters, &e))
}

/// Lists the scenarios.
fn list() {
    println!("{USAGE}\n\nscenarios:");
    for s in all() {
        let defaults = Parameters::of(s, &[]).unwrap_or_default();
        println!("  {} ({} build, about {} min): {}", s.name(), s.build(&defaults).name(), s.minutes(), s.about());
        for p in s.parameters() {
            println!("      --{}.{} {}: {}", s.name(), p.name, p.default, p.about);
        }
    }
    if !SETS.is_empty() {
        println!(
            "
sets:"
        );
    }
    for set in SETS {
        let scenarios = expanded(&[set.name.to_string()]);
        let minutes: u32 = scenarios.iter().filter_map(|n| find(n)).map(|s| s.minutes()).sum();
        println!("  {} (about {} min one after another, {} at a time): {}; plays {}", set.name, minutes, set.jobs, set.about, set.scenarios.join(", "));
    }
}

/// The builds the scenarios need, in the order they are first named.
fn builds(playing: &[(&dyn Scenario, Parameters)]) -> Vec<Build> {
    let mut builds = Vec::new();
    for (s, p) in playing {
        if !builds.contains(&s.build(p)) {
            builds.push(s.build(p));
        }
    }
    builds
}

/// Plays one scenario; its entry in the report.
fn play(scenario: &dyn Scenario, parameters: &Parameters, game: &mut Game, owner: &str, build: &Path, out: &Path) -> RunEntry {
    play_with(scenario, parameters, game, owner, build, out, &RealEnv)
}

fn play_with(scenario: &dyn Scenario, parameters: &Parameters, game: &mut Game, owner: &str, build: &Path, out: &Path, env: &dyn RunnerEnv) -> RunEntry {
    println!("playing {}", scenario.name());
    let began = Instant::now();
    let user = env.user_dir(owner).map(UserFolder::new);
    let crashes = user.as_ref().ok().and_then(|user| user.crash_folders().ok()).unwrap_or_default();
    let logs_before = user.as_ref().ok().map(logs::Mark::of);
    let mut record = json!({});
    game.loads(scenario.saves(parameters));
    game.options(scenario.options(parameters));
    game.mods(scenario.mods(parameters));
    game.next_scenario();
    // Purely observational count of any other `eu4.exe` (such as the player's
    // own game) running beside this scenario; claim coordination for `alone()`
    // scenarios is enforced by the enclosing exclusive hold.
    let beside = game.others_running();
    // A game that runs is brought to its main menu; one that does not is
    // started by the scenario's first step, which a scenario that times the
    // start takes itself.
    let at_main_menu = if game.runs() { game.at_main_menu() } else { Ok(()) };
    let mut ended = at_main_menu.and_then(|()| scenario.play(game, parameters, &mut record));
    let mut crash_summary = None;
    match &ended {
        Err(Stop::Crashed(_)) => {
            // A game in its crash handler ends on its own once its dump is
            // written, with the exit code that says how it crashed.
            game.wait_gone(CRASH_HANDLER);
            crash_summary = Some(crash(user.as_ref().ok(), &crashes, game.ended(), build, &out.join(format!("{}-crash.log", scenario.name())), env));
            game.end();
        }
        Err(Stop::Hung(_)) => game.end(),
        _ => {}
    }
    let loaded_mods: Vec<String> = scenario.mods(parameters).into_iter().filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(String::from)).collect();
    let mut expected_patterns: Vec<&str> = scenario.expected_log_patterns().to_vec();
    if scenario.expects_crash() {
        expected_patterns.push("crash:");
    }
    let audit = match (&user, &logs_before) {
        (Ok(user), Some(mark)) => mark.audit(user, &expected_patterns, &loaded_mods),
        _ => logs::HealthAudit::default(),
    };
    let troubles = audit.framework_issues;
    let game_error_issues = audit.game_error_issues;
    let unexpected_crashes = if !scenario.expects_crash() { user.as_ref().ok().map(|u| u.new_crash_folders(&crashes)).unwrap_or_default() } else { Vec::new() };
    if ended.is_ok() {
        if let Some(folder) = unexpected_crashes.first() {
            ended = Err(Stop::Failed(format!("unexpected crash folder created: {}", folder.display())));
        } else if let Some(line) = troubles.first() {
            ended = Err(Stop::Failed(format!("the framework logged: {line}")));
        } else if let Some(line) = game_error_issues.first() {
            ended = Err(Stop::Failed(format!("EU4 error.log reported: {line}")));
        }
    }
    let (outcome, why) = match &ended {
        Ok(()) => (Outcome::Passed, None),
        Err(Stop::Failed(why)) => (Outcome::Failed, Some(why.clone())),
        Err(Stop::Crashed(why)) => (Outcome::Crashed, Some(why.clone())),
        Err(Stop::Hung(why)) => (Outcome::Hung, Some(why.clone())),
        Err(Stop::Interrupted) => (Outcome::Unfinished, Some("the run was interrupted".into())),
    };
    let mut entry = entry(scenario, parameters, outcome, why.as_deref());
    entry.minutes = Some((began.elapsed().as_secs_f64() / 6.0).round() / 10.0);
    entry.games_beside = Some(beside.max(game.beside()));
    entry.alone = Some(scenario.alone());
    entry.framework_troubles = troubles.clone();
    entry.game_error_log_issues = game_error_issues;
    entry.unexpected_crashes = unexpected_crashes.iter().map(|p| p.display().to_string()).collect();
    if let Some(mut crash_entry) = crash_summary {
        crash_entry.framework_log = troubles;
        entry.crash = Some(crash_entry);
    }
    entry.record = record;
    println!("{}: {}{}", scenario.name(), outcome.as_str(), why.map_or(String::new(), |w| format!(": {w}")));
    entry
}

fn entry(scenario: &dyn Scenario, parameters: &Parameters, outcome: Outcome, why: Option<&str>) -> RunEntry {
    RunEntry {
        name: scenario.name().to_string(),
        about: scenario.about().to_string(),
        build: scenario.build(parameters).name().to_string(),
        parameters: parameters.map(),
        outcome,
        ended: why.map(str::to_string),
        minutes: None,
        games_beside: None,
        alone: None,
        framework_troubles: Vec::new(),
        game_error_log_issues: Vec::new(),
        unexpected_crashes: Vec::new(),
        crash: None,
        record: Value::Null,
    }
}

fn not_played(scenario: &dyn Scenario, parameters: &Parameters, why: &str) -> RunEntry {
    entry(scenario, parameters, Outcome::NotPlayed, Some(why))
}

/// How the test game ended, as the claim followed it, and what its newest
/// crash folder in `user`, of those not `known` when the scenario began, says:
/// its exception, and the stack its dump gives, written to `log` too.
fn crash(user: Option<&UserFolder>, known: &[String], ended: Option<GameEnd>, build: &Path, log: &Path, env: &dyn RunnerEnv) -> CrashSummary {
    let ended = ended.map(|end| CrashEnded { exit_code: format!("0x{:x}", end.code), said: end.describe() });
    let Some(user) = user else {
        return CrashSummary { folder: None, ended, ..CrashSummary::default() };
    };
    let Some(folder) = user.new_crash_folders(known).pop() else {
        return CrashSummary { folder: None, ended, ..CrashSummary::default() };
    };
    let exception: Vec<String> = std::fs::read_to_string(folder.join("exception.txt")).unwrap_or_default().lines().take(12).map(String::from).collect();
    let dump = folder.join("minidump.dmp");
    let stack = env.read_dump_stack(&dump, log, build);
    CrashSummary { folder: Some(folder.display().to_string()), ended, exception, stack, log: Some(log.display().to_string()), framework_log: Vec::new() }
}

/// The report: a table of the scenarios, then each one's sections.
fn markdown(report: &ScenarioReport) -> String {
    let mut md = vec![
        format!("# Scenarios, {}", report.date),
        String::new(),
        "| Scenario | Build | Outcome | Ended at | Minutes |".to_string(),
        "| --- | --- | --- | --- | --- |".into(),
    ];
    for s in &report.scenarios {
        let ended = s.ended.as_deref().unwrap_or("");
        let minutes = s.minutes.map_or(String::new(), |m| format!("{m:.1}"));
        md.push(format!("| {} | {} | {} | {ended} | {minutes} |", s.name, s.build, s.outcome.as_str()));
    }
    if !report.to_come.is_empty() {
        md.extend([String::new(), format!("Still playing or to play: {}.", report.to_come.join(", "))]);
    }
    for s in &report.scenarios {
        md.extend([String::new(), format!("## {}", s.name), String::new(), format!("{}.", capitalized(&s.about))]);
        if !s.parameters.is_empty() {
            let written: Vec<String> = s.parameters.iter().map(|(k, v)| format!("{k} {}", text(v))).collect();
            md.push(format!("Parameters: {}.", written.join(", ")));
        }
        if s.alone == Some(true) {
            if let Some(beside) = s.games_beside.filter(|&n| n > 0) {
                md.push(format!("Other eu4.exe process(es) ({beside}) ran beside this exclusive scenario: check machine load before comparing numbers."));
            }
        }
        if let Some(beside) = s.games_beside {
            md.push(format!("Other games running beside it as it began: {beside}."));
        }
        if let Some(crash) = &s.crash {
            md.extend([String::new(), "### The crash".into(), String::new()]);
            match crash.ended.as_ref().map(|e| e.said.as_str()) {
                Some(said) => md.push(format!("The claim followed the game to its end: {said}.")),
                None => md.push("The claim saw no end of the game's.".into()),
            }
            md.push(String::new());
            match &crash.folder {
                None => md.push("No crash folder came of it.".into()),
                Some(folder) => {
                    md.push(format!("The game's crash folder: `{folder}`."));
                    for (title, lines) in [("Its exception", &crash.exception), ("The stack its dump gives", &crash.stack)] {
                        if !lines.is_empty() {
                            md.extend([String::new(), format!("{title}:"), String::new(), "```text".into()]);
                            md.extend(lines.iter().cloned());
                            md.push("```".into());
                        }
                    }
                    if crash.stack.is_empty() {
                        md.extend([String::new(), "Its dump was not read in time.".into()]);
                    }
                }
            }
            if !crash.framework_log.is_empty() {
                md.extend([String::new(), "Framework log records:".into(), String::new(), "```text".into()]);
                md.extend(crash.framework_log.iter().cloned());
                md.push("```".into());
            }
        } else if !s.framework_troubles.is_empty() {
            md.extend([String::new(), "### Framework log records".into(), String::new(), "```text".into()]);
            md.extend(s.framework_troubles.iter().cloned());
            md.push("```".into());
        }
        if !s.game_error_log_issues.is_empty() {
            md.extend([String::new(), "### EU4 error.log records".into(), String::new(), "```text".into()]);
            md.extend(s.game_error_log_issues.iter().cloned());
            md.push("```".into());
        }
        if let Some(scenario) = find_reporter(&s.name) {
            if s.record.as_object().is_some_and(|r| !r.is_empty()) {
                md.push(String::new());
                md.extend(scenario.report(&s.record));
            }
        }
    }
    md.iter().map(|l| format!("{l}\n")).collect()
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or(String::new(), |first| first.to_uppercase().chain(chars).collect())
}

/// A string as itself, null as nothing, anything else as JSON.
pub fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// The local date and time: `yyyy-MM-dd HH:mm`, and `yyyyMMdd-HHmmss` for a
/// folder's name.
fn stamp() -> (String, String) {
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let t = unsafe {
        let mut t = std::mem::zeroed();
        GetLocalTime(&mut t);
        t
    };
    (
        format!("{:04}-{:02}-{:02} {:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute),
        format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond),
    )
}

fn write(path: &Path, text: &str) -> Result<()> {
    std::fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn the_command_line_names_scenarios_and_their_parameters() {
        let asked = parse(&words("perf leak --leak.rounds 1 --out D:\\r")).unwrap();
        assert_eq!(asked.names, ["perf", "leak"]);
        assert!(asked.out == Some(PathBuf::from("D:\\r")));
        assert_eq!(asked.parameters, [("leak".to_string(), "rounds".to_string(), "1".to_string())]);
        assert!(parse(&words("--rounds 1")).unwrap_err().contains("unknown option --rounds"));
        assert!(parse(&words("perf --out")).unwrap_err().contains("--out needs a value"));
        assert_eq!(parse(&words("release --jobs 3")).unwrap().jobs, Some(3));
        assert!(parse(&words("release --jobs 0")).unwrap_err().contains("a whole number above 0"));
    }

    /// A run names its owner, and each scenario's test game has a name of
    /// its own after it.
    #[test]
    fn a_run_names_its_owner_and_each_test_game_its_own() {
        assert!(claim::named_owner(None).unwrap_err().contains("--owner <name> is needed"));
        assert!(claim::named_owner(Some("a b")).is_err());
        assert!(claim::named_owner(Some("")).is_err());
        assert_eq!(claim::named_owner(Some("lucid-1.a_b")).unwrap(), "lucid-1.a_b");
        let (a, b) = (suffix(), suffix());
        assert!(a.len() == 6 && a.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()), "{a}");
        assert_ne!(a, b);
    }

    #[test]
    fn release_is_the_single_gate_set_and_excludes_diagnostics() {
        let set_names: Vec<&str> = SETS.iter().map(|set| set.name).collect();
        assert_eq!(set_names, ["release", "smoke", "perf"]);
        assert_eq!(SETS[0].jobs, claim::AT_ONCE);
        assert_eq!(SETS[1].jobs, claim::AT_ONCE);
        assert_eq!(SETS[2].jobs, 1);
        let alone: Vec<&str> = all().iter().filter(|s| s.alone()).map(|s| s.name()).collect();
        assert_eq!(alone, ["extension-perf", "perf-early", "perf-late"]);
        let release = expanded(&words("release"));
        assert!(release.iter().all(|s| find(s).is_some()), "{release:?}");
        for required in
            ["sweep", "sessions", "achievements", "extension-actions", "extensions", "windows", "repairs", "font-growth", "crash-dumps", "long-1800", "checked"]
        {
            assert!(release.iter().any(|s| s == required), "{required} missing from release: {release:?}");
        }
        let smoke = expanded(&words("smoke"));
        assert_eq!(smoke, ["campaign", "extension-actions"]);
        let perf = expanded(&words("perf"));
        assert_eq!(perf, ["perf-early", "perf-late"]);
        for diagnostic in ["extension-perf", "perf-early", "perf-late", "growth", "leak"] {
            assert!(!release.iter().any(|s| s == diagnostic), "release must not include diagnostic {diagnostic}: {release:?}");
            assert!(find(diagnostic).is_some(), "diagnostic {diagnostic} must stay registered");
        }
        for removed in ["late", "long", "long-1444", "long-1600", "long-1700", "long-1760", "long-1780", "long-1820", "window-ordering"] {
            assert!(find(removed).is_none(), "removed scenario {removed} still registered");
        }
    }

    #[test]
    fn set_parameters_propagate_to_matching_members_and_allow_member_overrides() {
        let names = expanded(&words("perf"));
        let raw = vec![
            ("perf".to_string(), "running_seconds".to_string(), "60".to_string()),
            ("perf-late".to_string(), "running_seconds".to_string(), "90".to_string()),
            ("perf".to_string(), "save".to_string(), "observer-1800.7.1".to_string()),
        ];
        let expanded_params = expand_parameters(&words("perf"), &names, &raw).unwrap();
        let early = Parameters::of(&perf::PERF_EARLY, &expanded_params).unwrap();
        let late = Parameters::of(&perf::PERF_LATE, &expanded_params).unwrap();
        assert_eq!(early.text("running_seconds"), "60");
        assert_eq!(late.text("running_seconds"), "90");
        assert_eq!(late.text("save"), "observer-1800.7.1");

        let unknown = vec![("perf".to_string(), "rounds".to_string(), "1".to_string())];
        assert!(expand_parameters(&words("perf"), &names, &unknown).unwrap_err().contains("perf has no parameter rounds"));
    }

    #[test]
    fn exclusive_flag_and_scope_enforce_single_job_and_reject_higher_jobs() {
        assert!(parse(&words("perf --exclusive")).unwrap().exclusive);
        assert_eq!(resolve_jobs(None, &words("release"), true, false), Ok(1));
        assert_eq!(resolve_jobs(Some(1), &words("release"), true, false), Ok(1));
        assert!(resolve_jobs(Some(2), &words("release"), true, false).unwrap_err().contains("--exclusive cannot be combined with --jobs 2"));

        assert_eq!(resolve_jobs(None, &words("release"), false, true), Ok(1));
        assert_eq!(resolve_jobs(Some(1), &words("release"), false, true), Ok(1));
        assert!(resolve_jobs(Some(2), &words("release"), false, true).unwrap_err().contains("inside an active exclusive scope"));

        assert_eq!(resolve_jobs(None, &words("release"), false, false), Ok(claim::AT_ONCE));
        assert_eq!(resolve_jobs(Some(2), &words("release"), false, false), Ok(2));
    }

    #[test]
    fn a_parameter_keeps_its_value_unless_given_one_of_its_kind() {
        let given = |v: &str| vec![("perf-early".to_string(), "menu_only".to_string(), v.to_string())];
        let p = Parameters::of(&perf::PERF_EARLY, &[]).unwrap();
        assert_eq!((p.text("running_seconds"), p.flag("menu_only")), ("120".to_string(), Ok(false)));
        assert_eq!(Parameters::of(&perf::PERF_EARLY, &given("true")).unwrap().flag("menu_only"), Ok(true));
        assert!(Parameters::of(&perf::PERF_EARLY, &given("yes")).unwrap_err().contains("of the kind of false"));
        let unknown = vec![("perf-early".to_string(), "rounds".to_string(), "1".to_string())];
        assert!(Parameters::of(&perf::PERF_EARLY, &unknown).unwrap_err().contains("perf-early has no parameter rounds"));
    }

    #[test]
    fn the_report_says_how_each_scenario_ended_and_what_it_found() {
        let report: ScenarioReport = serde_json::from_value(json!({ "date": "2026-11-05 12:00", "scenarios": [
            { "name": "perf", "about": "what one run costs", "build": "player", "outcome": "passed", "ended": null, "minutes": 4.5,
              "parameters": { "country": "MNG" }, "record": { "menu_seconds": 50.0 } },
            { "name": "perf", "about": "what one run costs", "build": "player", "outcome": "crashed", "ended": "the game ended", "minutes": 1.0,
              "parameters": {}, "record": {}, "crash": { "folder": "C:\\crashes\\eu4_1", "ended": { "exit_code": "0xc0000005", "said": "eu4.exe 7 had ended by 03:00:00: an access violation (exit code 0xc0000005)" }, "exception": ["EXCEPTION_ACCESS_VIOLATION"], "stack": [] } },
        ] }))
        .unwrap();
        let md = markdown(&report);
        assert!(md.starts_with("# Scenarios, 2026-11-05 12:00\n\n| Scenario | Build | Outcome | Ended at | Minutes |\n"), "{md}");
        assert!(md.contains("| perf | player | passed |  | 4.5 |\n| perf | player | crashed | the game ended | 1.0 |"), "{md}");
        assert!(md.contains("## perf\n\nWhat one run costs.\nParameters: country MNG.\n\n| Figure | Value |"), "{md}");
        assert!(
            md.contains("### The crash\n\nThe claim followed the game to its end: eu4.exe 7 had ended by 03:00:00: an access violation (exit code 0xc0000005).\n\nThe game's crash folder: `C:\\crashes\\eu4_1`.\n\nIts exception:\n\n```text\nEXCEPTION_ACCESS_VIOLATION\n```"),
            "{md}"
        );
        assert!(md.contains("Its dump was not read in time."), "{md}");

        let beside_report: ScenarioReport = serde_json::from_value(json!({ "date": "2026-12-25 12:00", "scenarios": [
            { "name": "perf-early", "about": "early perf", "build": "dev", "outcome": "passed", "ended": null, "minutes": 3.0,
              "games_beside": 1, "alone": true, "parameters": {}, "record": {} }
        ] }))
        .unwrap();
        let beside_md = markdown(&beside_report);
        assert!(
            beside_md.contains("Other eu4.exe process(es) (1) ran beside this exclusive scenario: check machine load before comparing numbers."),
            "{beside_md}"
        );
    }

    struct StubRunGame {
        ends: std::sync::Arc<Mutex<Vec<GameEnd>>>,
    }

    impl StubRunGame {
        fn empty() -> Self {
            Self { ends: std::sync::Arc::new(Mutex::new(Vec::new())) }
        }
    }

    impl crate::claim::RunGame for StubRunGame {
        fn game(&self) -> Option<u32> {
            None
        }
        fn start(&self, _starting: &crate::claim::Starting, _wait: Duration) -> Result<f64> {
            Ok(0.0)
        }
        fn stop(&self) -> Result<()> {
            Ok(())
        }
        fn ends(&self) -> Vec<GameEnd> {
            self.ends.lock().unwrap().clone()
        }
        fn wait(&self, _time: Duration) {}
        fn others_running(&self) -> usize {
            0
        }
    }

    struct StubTransport;

    impl game::Transport for StubTransport {
        fn ask_line(&mut self, _request: &str, _deadline: Instant) -> std::result::Result<String, eu4_harmony_client::pipe::Failure> {
            Ok("{\"ok\": true, \"result\": {}}\n".into())
        }
        fn wait_main_menu(
            &mut self,
            _deadline: Instant,
            _going_on: &mut dyn FnMut() -> Played<()>,
        ) -> std::result::Result<(), eu4_harmony_client::pipe::NoMainMenu<Stop>> {
            Ok(())
        }
        fn disconnect(&mut self) {}
    }

    struct FakeRunnerEnv {
        user_dir: PathBuf,
        stack: Vec<String>,
    }

    impl RunnerEnv for FakeRunnerEnv {
        fn user_dir(&self, _owner: &str) -> Result<PathBuf> {
            Ok(self.user_dir.clone())
        }
        fn read_dump_stack(&self, _dump: &Path, _log: &Path, _build: &Path) -> Vec<String> {
            self.stack.clone()
        }
    }

    struct FakeScenario<F> {
        name: &'static str,
        expects_crash: bool,
        expected_patterns: &'static [&'static str],
        body: F,
    }

    impl<F: Fn() -> Played<()> + Sync> Scenario for FakeScenario<F> {
        fn name(&self) -> &'static str {
            self.name
        }
        fn about(&self) -> &'static str {
            "synthetic test scenario"
        }
        fn build(&self, _: &Parameters) -> Build {
            Build::Player
        }
        fn minutes(&self) -> u32 {
            1
        }
        fn expects_crash(&self) -> bool {
            self.expects_crash
        }
        fn expected_log_patterns(&self) -> &'static [&'static str] {
            self.expected_patterns
        }
        fn parameters(&self) -> &'static [Parameter] {
            &[]
        }
        fn play(&self, _game: &mut Game, _: &Parameters, _record: &mut Value) -> Played<()> {
            (self.body)()
        }
        fn report(&self, _: &Value) -> Vec<String> {
            Vec::new()
        }
    }

    fn fresh_user_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("eu4h-runner-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::create_dir_all(dir.join("crashes")).unwrap();
        std::fs::create_dir_all(dir.join("eu4-harmony").join("logs")).unwrap();
        dir
    }

    #[test]
    fn play_with_enforces_zero_tolerance_release_gate_and_honors_expected_crashes() {
        let params = Parameters::default();
        let build = Path::new("build");
        let out = Path::new("out");

        // 1. Clean run passes.
        let dir = fresh_user_dir("clean");
        let env = FakeRunnerEnv { user_dir: dir.clone(), stack: Vec::new() };
        let mut game = Game::with_transport(Box::new(StubRunGame::empty()), Box::new(StubTransport));
        let clean = FakeScenario { name: "clean", expects_crash: false, expected_patterns: &[], body: || Ok(()) };
        let res = play_with(&clean, &params, &mut game, "owner", build, out, &env);
        assert_eq!(res.outcome, Outcome::Passed);
        let _ = std::fs::remove_dir_all(&dir);

        // 2. Unexpected crash folder overrides Ok(()) to Failed.
        let dir = fresh_user_dir("unexpected-crash");
        let env = FakeRunnerEnv { user_dir: dir.clone(), stack: Vec::new() };
        let mut game = Game::with_transport(Box::new(StubRunGame::empty()), Box::new(StubTransport));
        let dir_c = dir.clone();
        let sc = FakeScenario {
            name: "crash-leak",
            expects_crash: false,
            expected_patterns: &[],
            body: move || {
                std::fs::create_dir_all(dir_c.join("crashes").join("eu4_20261208")).unwrap();
                Ok(())
            },
        };
        let res = play_with(&sc, &params, &mut game, "owner", build, out, &env);
        assert_eq!(res.outcome, Outcome::Failed);
        assert!(res.ended.as_deref().unwrap_or("").contains("unexpected crash folder created"));
        assert_eq!(res.unexpected_crashes.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);

        // 3. Framework degradation line overrides Ok(()) to Failed.
        let dir = fresh_user_dir("framework-trouble");
        let env = FakeRunnerEnv { user_dir: dir.clone(), stack: Vec::new() };
        let mut game = Game::with_transport(Box::new(StubRunGame::empty()), Box::new(StubTransport));
        let dir_c = dir.clone();
        let sc = FakeScenario {
            name: "degrade",
            expects_crash: false,
            expected_patterns: &[],
            body: move || {
                std::fs::write(dir_c.join("eu4-harmony").join("logs").join("core.log"), "[00:00:01] [ERROR] fill: the page keeps its size: device lost\n")
                    .unwrap();
                Ok(())
            },
        };
        let res = play_with(&sc, &params, &mut game, "owner", build, out, &env);
        assert_eq!(res.outcome, Outcome::Failed);
        assert!(res.ended.as_deref().unwrap_or("").contains("the framework logged:"));
        assert_eq!(res.framework_troubles.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);

        // 4. EU4 error.log record implicating Harmony overrides Ok(()) to Failed.
        let dir = fresh_user_dir("game-error-log");
        let env = FakeRunnerEnv { user_dir: dir.clone(), stack: Vec::new() };
        let mut game = Game::with_transport(Box::new(StubRunGame::empty()), Box::new(StubTransport));
        let dir_c = dir.clone();
        let sc = FakeScenario {
            name: "error-log",
            expects_crash: false,
            expected_patterns: &[],
            body: move || {
                std::fs::write(dir_c.join("logs").join("error.log"), "[localisation.cpp:123]: Missing key EU4HARMONY_TEST in localisation\n").unwrap();
                Ok(())
            },
        };
        let res = play_with(&sc, &params, &mut game, "owner", build, out, &env);
        assert_eq!(res.outcome, Outcome::Failed);
        assert!(res.ended.as_deref().unwrap_or("").contains("EU4 error.log reported:"));
        assert_eq!(res.game_error_log_issues.len(), 1);
        let md = markdown(&ScenarioReport { date: "2026-12-09 15:00".into(), owner: "test".into(), scenarios: vec![res], to_come: Vec::new() });
        assert!(md.contains("### EU4 error.log records"), "{md}");
        let _ = std::fs::remove_dir_all(&dir);

        // 5. Scenario with expects_crash + expected_log_patterns suppresses both expected artifacts.
        let dir = fresh_user_dir("expected-crash");
        let env = FakeRunnerEnv { user_dir: dir.clone(), stack: Vec::new() };
        let mut game = Game::with_transport(Box::new(StubRunGame::empty()), Box::new(StubTransport));
        let dir_c = dir.clone();
        let sc = FakeScenario {
            name: "expected",
            expects_crash: true,
            expected_patterns: &["intentional test fault"],
            body: move || {
                std::fs::create_dir_all(dir_c.join("crashes").join("eu4_expected")).unwrap();
                std::fs::write(
                    dir_c.join("eu4-harmony").join("logs").join("core.log"),
                    "2026 run=1 pid=1 tid=1 up_ms=1 source=core crash: intentional test fault\n10:03 fatal error, ending the game: intentional test fault\n",
                )
                .unwrap();
                Ok(())
            },
        };
        let res = play_with(&sc, &params, &mut game, "owner", build, out, &env);
        assert_eq!(res.outcome, Outcome::Passed);
        assert!(res.unexpected_crashes.is_empty());
        assert!(res.framework_troubles.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn play_with_attaches_crash_summary_and_renders_typed_markdown() {
        let dir = fresh_user_dir("crashed");
        let env = FakeRunnerEnv { user_dir: dir.clone(), stack: vec!["eu4_harmony_core!boom+0x10".into()] };
        let ends = std::sync::Arc::new(Mutex::new(Vec::new()));
        let mut game = Game::with_transport(Box::new(StubRunGame { ends: ends.clone() }), Box::new(StubTransport));
        let dir_c = dir.clone();
        let sc = FakeScenario {
            name: "crash-test",
            expects_crash: false,
            expected_patterns: &[],
            body: move || {
                let folder = dir_c.join("crashes").join("eu4_20261208_1200");
                std::fs::create_dir_all(&folder).unwrap();
                std::fs::write(folder.join("exception.txt"), "EXCEPTION_ACCESS_VIOLATION\n").unwrap();
                std::fs::write(folder.join("minidump.dmp"), b"MDMP").unwrap();
                std::fs::write(dir_c.join("eu4-harmony").join("logs").join("core.log"), "2026 run=1 pid=1 tid=1 up_ms=1 source=core crash: 0xc0000005\n")
                    .unwrap();
                ends.lock().unwrap().push(GameEnd { game: claim::Process { id: 42, started: 1 }, code: 0xc000_0005, seen: "12:00:00".into() });
                Err(Stop::Crashed("the game ended".into()))
            },
        };
        let entry = play_with(&sc, &Parameters::default(), &mut game, "owner", Path::new("build"), Path::new("out"), &env);
        assert_eq!(entry.outcome, Outcome::Crashed);
        let crash = entry.crash.as_ref().expect("crash report attached");
        assert_eq!(crash.ended.as_ref().map(|e| e.exit_code.as_str()), Some("0xc0000005"));
        assert_eq!(crash.exception, ["EXCEPTION_ACCESS_VIOLATION"]);
        assert_eq!(crash.stack, ["eu4_harmony_core!boom+0x10"]);
        assert_eq!(crash.framework_log.len(), 1);

        let report = ScenarioReport { date: "2026-12-08 21:00".into(), owner: "test".into(), scenarios: vec![entry], to_come: Vec::new() };
        let md = markdown(&report);
        assert!(md.contains("eu4_harmony_core!boom+0x10"), "{md}");
        assert!(md.contains("EXCEPTION_ACCESS_VIOLATION"), "{md}");
        assert!(md.contains("Framework log records:"), "{md}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scenario_report_json_round_trips_all_outcomes_and_optional_crash_folder() {
        let make = |name: &str, outcome: Outcome, crash: Option<CrashSummary>| RunEntry {
            name: name.into(),
            about: format!("about {name}"),
            build: "1.2.0".into(),
            parameters: BTreeMap::new(),
            outcome,
            ended: (outcome != Outcome::Passed).then(|| format!("ended {name}")),
            minutes: Some(0.5),
            games_beside: Some(0),
            alone: Some(false),
            framework_troubles: Vec::new(),
            game_error_log_issues: Vec::new(),
            unexpected_crashes: Vec::new(),
            crash,
            record: json!({}),
        };
        let report = ScenarioReport {
            date: "2026-12-09 15:00".into(),
            owner: "tester".into(),
            scenarios: vec![
                make("s-pass", Outcome::Passed, None),
                make("s-fail", Outcome::Failed, None),
                make(
                    "s-crash-nofolder",
                    Outcome::Crashed,
                    Some(CrashSummary {
                        folder: None,
                        ended: Some(CrashEnded { exit_code: "0xc0000005".into(), said: "access violation".into() }),
                        exception: Vec::new(),
                        stack: Vec::new(),
                        log: None,
                        framework_log: Vec::new(),
                    }),
                ),
                make("s-hung", Outcome::Hung, None),
                make("s-unfinished", Outcome::Unfinished, None),
                make("s-skipped", Outcome::NotPlayed, None),
            ],
            to_come: vec!["later".into()],
        };
        let raw = serde_json::to_string(&report).expect("serialize ScenarioReport");
        assert!(raw.contains("\"not played\""), "Outcome::NotPlayed must serialize as \"not played\": {raw}");
        let decoded: ScenarioReport = serde_json::from_str(&raw).expect("deserialize ScenarioReport");
        assert_eq!(decoded, report);
        assert_eq!(decoded.scenarios[2].crash.as_ref().and_then(|c| c.folder.as_deref()), None);
    }

    #[test]
    fn upfront_save_check_flags_missing_saves_and_accepts_resolved_ones() {
        let dir = std::env::temp_dir().join(format!("eu4h-scenario-saves-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let no_saves = [(find("sweep").unwrap(), Parameters::of(find("sweep").unwrap(), &[]).unwrap())];
        assert!(missing_saves(&no_saves, &dir).is_empty());

        let sess = find("sessions").unwrap();
        let sess_params = Parameters::of(sess, &[]).unwrap();
        let missing = missing_saves(&[(sess, sess_params)], &dir);
        assert_eq!(missing.len(), 4);
        assert!(missing.iter().all(|m| m.starts_with("sessions:") && m.contains("cargo xtask saves fetch")));

        let custom = dir.join("custom.eu4");
        std::fs::write(&custom, b"custom").unwrap();
        std::fs::write(dir.join("test-中文-1444.eu4"), b"utf8").unwrap();
        std::fs::write(dir.join("test-ironman-1444.eu4"), b"ironman").unwrap();
        std::fs::write(dir.join("observer-1800.7.1.eu4"), b"late").unwrap();
        let overridden = Parameters::of(sess, &[("sessions".into(), "first_save".into(), custom.display().to_string())]).unwrap();
        assert!(missing_saves(&[(sess, overridden)], &dir).is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn typed_scenario_preserves_partial_records_on_failure_and_decodes_for_report() {
        #[derive(Default, Serialize, Deserialize)]
        struct SampleRecord {
            #[serde(default)]
            completed_steps: u32,
            #[serde(default)]
            note: Option<String>,
        }

        struct PartialTyped;
        impl TypedScenario for PartialTyped {
            type Record = SampleRecord;
            fn name(&self) -> &'static str {
                "partial-typed"
            }
            fn about(&self) -> &'static str {
                "typed record test"
            }
            fn build(&self, _: &Parameters) -> Build {
                Build::Player
            }
            fn minutes(&self) -> u32 {
                1
            }
            fn parameters(&self) -> &'static [Parameter] {
                &[]
            }
            fn play_record(&self, _: &mut Game, _: &Parameters, record: &mut SampleRecord) -> Played<()> {
                record.completed_steps = 2;
                record.note = Some("before failure".into());
                Err(Stop::Failed("stopped early".into()))
            }
            fn report_record(&self, record: &SampleRecord) -> Vec<String> {
                vec![format!("steps={} note={}", record.completed_steps, record.note.as_deref().unwrap_or(""))]
            }
        }

        let dir = fresh_user_dir("typed-partial");
        let env = FakeRunnerEnv { user_dir: dir.clone(), stack: Vec::new() };
        let mut game = Game::with_transport(Box::new(StubRunGame::empty()), Box::new(StubTransport));
        let entry = play_with(&PartialTyped, &Parameters::default(), &mut game, "owner", Path::new("build"), Path::new("out"), &env);
        assert_eq!(entry.outcome, Outcome::Failed);
        assert_eq!(entry.record["completed_steps"], 2);
        assert_eq!(entry.record["note"], "before failure");
        assert_eq!(Scenario::report(&PartialTyped, &entry.record), vec!["steps=2 note=before failure"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
