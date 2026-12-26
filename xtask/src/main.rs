//! `cargo xtask`: the repository's development commands, for development
//! machines only. They need the repository: its builds in `target\`, its
//! `dev.toml`, its sources. None of them is among the player's files, which
//! `release` packs; what is useful without the repository is a command of
//! the command line tool, `cli/`.
mod addresses;
mod claim;
mod crash_dump;
mod decompile;
mod disasm;
mod files;
mod game;
#[cfg(test)]
mod hygiene_tests;
mod profile;
mod release;
mod saves;
mod scenario;
mod workshop;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, String>;

const USAGE: &str = "\
cargo xtask: the repository's development commands

usage:
  cargo xtask game-dir
      Prints the game folder: EU4_GAME_DIR when it is set, or else the Steam
      library that holds Europa Universalis IV. Every command that needs the
      game finds it so; game, install and scenario take --game-dir for
      another.
  cargo xtask game start --owner <name> [--purpose <text>] [--exclusive] [--save <name>]... [--mod <folder>]... [--visible] [--sound] [--player | --player-settings | --player-framework-settings | --player-playset] [--seed <n>] [--timeout <seconds>] [--game-dir <dir>]
  cargo xtask game stop --owner <name>
  cargo xtask game exclusive --owner <name> [--purpose <text>] -- <program> [args...]
  cargo xtask game status
      Isolated test games started from the game folder with a pure synthetic
      user folder, a core and a pipe of their own (docs/dev-tools.md#test-games).
      Each test game's claim follows the game's lifetime: start creates the
      claim folder with a clean synthetic user folder (1920x1080 borderless
      English settings, empty playset, clean framework defaults), copies this
      checkout's built core (which needs --features eu4-harmony-core/dev-test-games),
      dev.toml and each --save (an explicit .eu4 file path, or a save name in
      %LOCALAPPDATA%\\eu4-harmony-dev\\saves\\), then starts the game hidden and
      without sound and waits for its main menu, releasing automatically if
      the start fails; --exclusive queues a writer-preference exclusive hold
      bound to that test game's lifetime (draining running test games, blocking
      new shared starts until the game exits or is stopped, including across
      vanilla restarts); --visible shows its window from startup, --sound keeps
      its sound, --player copies the player's current game settings, framework
      settings and active playset (relocated descriptors, without copying mod
      trees) into the test game's user folder (--player-settings,
      --player-framework-settings and --player-playset select them
      individually), --seed passes the game its own -seed=<n>, and each --mod
      <folder> enables a test mod. Its pipe is the owner's:
      eu4-harmony game --test-game <owner>, or EU4_HARMONY_TEST_GAME. When the
      game ends (on quit, crash, or via stop), its claim is released
      automatically, keeping logs and crash folders in kept\\ for 7 days and
      removing the rest. exclusive acquires a process-bound exclusive scope
      (draining running test games in FIFO order), propagates its token via
      EU4_HARMONY_EXCLUSIVE so child game start/stop/scenario calls run
      reentrantly (at most one test game at a time inside the scope), cleans up
      any leftover scope test games on exit, and forwards the child's exit code.
      status lists active test games, any active or queued exclusive holds, and
      any eu4.exe that belongs to no test game, cleaning up any ended claims or
      exclusive holds left behind. --owner names the test game (or exclusive
      hold) and its pipe; it has no default, so that no two runs share a test
      game.
  cargo xtask install [--uninstall] [--game-dir <dir>]
      With no game running, copies the files the game loads as last built, a
      player build or a developer build, into the game folder: version.dll in
      its root, the core in eu4-harmony\\. The command line tool is not among
      them: run the one in target\\. A version.dll there that is not ours
      is moved to eu4-harmony\\backup\\ and never loaded; the repository's
      dev.toml goes into eu4-harmony\\ too, and one installed before is
      removed when the repository has none. --uninstall removes them all and
      puts a moved version.dll back.
  cargo xtask release-check [--tag vX.Y.Z] [--branch <name>] [--out <dir>]
      Checks clean source merged into its release branch (origin/release/X.Y.x
      when present, or origin/master for retired lines / preparation; --branch
      fixes master or release/X.Y.x explicitly), matching workspace and lockfile
      versions, and the version's change note. --tag also requires that local
      and remote tag to name HEAD. Writes release.json under <dir>
      (target\\dist by default); without --tag checks before tag creation.
  cargo xtask release [--out <dir>] [--no-workshop] [--channel public|beta]
      Builds the optimized player build and packs two versioned Windows x64
      ZIPs under <dir> (target\\dist by default): the framework's proxy and
      core, and the separate command line tool. Checks each archive's files
      against the build. Packs Harmony's Workshop item too (public by default,
      or --channel beta for the beta item), unless --no-workshop is given.
      GitHub publication uses --no-workshop and needs neither the game nor
      Steam.
  cargo xtask workshop-pack-release [--archive <zip>] [--repo <owner/name>]
      Packs target\\workshop\\harmony\\ directly from the published GitHub Release
      framework ZIP for the checked-out vX.Y.Z tag (or from a local --archive
      ZIP), verifying the exact commit, file set and PE invariants so Steam
      Workshop and GitHub Release ship byte-identical binaries.
  cargo xtask workshop-upload [--channel public|beta] [--create] [--sync-page] [--visibility public|friends|private|unlisted] [--note <text>] [--allow-branch] [--allow-local-build] [--game-dir <dir>]
      Uploads target\\workshop\\harmony\\ (or harmony-beta\\ for --channel beta)
      to Harmony's Workshop item through the game folder's steam_api64.dll and
      the signed-in desktop Steam client, without displacing its session. By
      default updates leave localized page titles, descriptions, showcase
      slides, tags and visibility untouched; pass --sync-page to sync page
      metadata alongside the upload, or --visibility to change visibility.
      Public updates need clean source merged into origin/release/X.Y.x (or
      origin/master for retired lines), the existing local and remote vX.Y.Z
      tag at HEAD, a CHANGELOG.md section and a public item packed from the
      matching GitHub Release ZIP (`cargo xtask workshop-pack-release`; pass
      --allow-local-build only to override). Beta updates accept any clean
      commit merged into origin/master (or any clean branch with --allow-branch)
      without requiring a version tag, using --note or the commit subject as
      the change note. --create makes the channel's item (private unless
      --visibility is given) and records its id in workshop\\item.toml
      (docs/dev-tools.md).
  cargo xtask workshop-sync-page [--channel public|beta] [--visibility public|friends|private|unlisted] [--game-dir <dir>]
      Syncs the 5 localized titles (workshop\\item.toml [titles]), BBCode
      descriptions (workshop\\description.<lang>.bbcode), tags
      (workshop\\descriptor.mod), cover image and 5 showcase slides
      (target\\workshop-media\\) to the channel's Workshop item without
      uploading new mod files. Visibility is left untouched unless --visibility
      is passed.
  cargo xtask workshop-status [--channel public|beta] [--game-dir <dir>]
      Queries the signed-in Steam account and live Workshop item metadata
      (owner, titles, visibility, tags, required items, timestamps, previews).
  cargo xtask disasm [--module <file>] [--game-dir <dir>] [--no-stack] <arg>...
      Reads the installed game's code (xtask/src/disasm.rs, whose arguments
      docs/dev-tools.md describes), without building the core or changing its
      build artifacts. Finds the game through EU4_GAME_DIR or Steam. --no-stack
      skips [rsp/rbp + offset] stack-slot accesses in refs:.
  cargo xtask decompile --init [--rebuild] [--module <file>] [--game-dir <dir>]
  cargo xtask decompile --status | --stop [--module <file>]
  cargo xtask decompile [--module <file>] [--game-dir <dir>] [--timeout <seconds>] [--oneshot] [--addrs] [--context <n> | --lines <start..end>] [--no-types] [--type <param_n=type>...] [--sig <signature>] <rva>...
      Decompiles functions to C pseudocode using a persistent local Ghidra
      project under %LOCALAPPDATA%\\eu4-harmony-dev\\ghidra\\ (docs/dev-tools.md).
      Run --init once per binary to import and auto-analyze it, then query any
      RVA (including `eu4+0x...` / `eu4.exe+0x...` prefixes) via the
      auto-started warm server (or --oneshot). Interior RVAs highlight their
      matching C line(s); --addrs prints per-line RVAs, --context <n> slices
      around matched interior lines, and --lines <start..end> slices by line
      number. For eu4.exe, verified layouts, globals, and signatures in
      docs/game/types.toml are applied in memory (--no-types disables them);
      --type and --sig apply temporary single-query overrides that roll back
      immediately. Rewrites Ghidra default VA symbols and VA literals to RVAs
      for every module, and annotates eu4.exe addresses named in
      docs/game/addresses.toml.
  cargo xtask addresses
      Writes docs/game/addresses.toml again from the research notes and
      the game's pages: every address of eu4.exe they name, with the notes
      that name it, each name kept, and its kind (a function begins there,
      code inside one, data) from the game's eu4.exe when it is found
      (docs/game/README.md).
  cargo xtask what [--brief] <rva... | search terms>
      The index's entry of one or more addresses, and of the functions they are
      in, and each line of the notes, the game's pages and the code that names
      either; or, when given search terms, every matching entry in
      docs/game/addresses.toml. --brief prints only function/index summaries.
  cargo xtask verify-binaries [--dir <dir>]
      Checks PE invariants on the built shipped binaries (in the release output
      by default): version.dll exports only the 17 System32 forwards and
      eu4_harmony_proxy_interface (never DllMain) with ProductName \"Harmony\"
      and independent ProxyRevision >= 2; eu4_harmony_core.dll exports only
      eu4_harmony_bootstrap (at the end of .text) and eu4h_jump_stubs (outside
      .text) without importing dbghelp.dll; and no shipped binary embeds a
      directory path in its CodeView RSDS PDB record.
  cargo xtask offline-check
      Compares every dependency point's bytes with the game's eu4.exe, and
      checks that each observer forwards at least the arguments its function
      reads: every core and xtask ignored offline check, with EU4_GAME_DIR set,
      in a player's build and then in a developer build with every tool, whose
      points only it declares.
  cargo xtask miri [filter... | -p <pkg> ...]
      Runs Miri (-Zmiri-strict-provenance) on pure-Rust unsafe and state-machine
      unit tests (modifier_set, window_input, unicode::pages, lua::watch), on
      curated suites matching the given filter(s), or with explicit `-p <pkg>`
      arguments passed through to `cargo miri test`. Requires the nightly
      toolchain with the miri and rust-src components installed.
  cargo xtask scenario
  cargo xtask scenario <name>... --owner <name> [--out <dir>] [--jobs <n>] [--exclusive]
                       [--game-dir <dir>] [--<name>.<parameter> <value>]...
  cargo xtask scenario --from-report <dir>
      Plays scenarios in the game, driven through remote control, and
      writes report.json and report.md into <dir> (target\\scenarios\\<time>
      by default): how each ended and what it found (docs/dev-tools.md#scenarios).
      With no name it lists them, with their builds and parameters. It
      needs Steam running, builds each build the scenarios need with the
      test games' pipes, set aside in the report's folder, and plays each
      scenario in a test game of its own, claimed as
      <owner>-<scenario>-<six letters and digits>, started hidden with its
      build and released after it; the report is written again as each
      scenario ends. --<name>.<parameter> changes a parameter for this run.
      --jobs <n> plays n scenarios at a time, at most the 4 test games that
      run at once (release and smoke: 4 unless given; else 1), the longest
      first; its builds made first and set aside in the report's folder;
      perf (and any alone() scenario) acquires one continuous exclusive hold
      after shared scenarios finish (draining other test games and blocking new
      shared starts until done); --exclusive runs all requested scenarios
      sequentially under one exclusive hold (incompatible with --jobs > 1).
      --from-report writes report.md again from the report.json there.
  cargo xtask profile <out> [--seconds 60] [--hz 50] [--slice <seconds>] [--wait] [--threads] [--waiting-in <functions>] [--test-game <name>]
  cargo xtask profile <out>.folded --tree [--root <frame>] [--depth 6] [--min 1]
      Samples the running game's main thread (the test game --test-game
      names, else the only eu4.exe), its call stack
      at a steady rate, and writes where its time went into <out>.txt, and its stacks
      into <out>.folded for flame graph tools: inside days, in frames inside
      days and between days, by part and by function. A sample holds the
      thread about 0.1 ms, for its registers and a copy of its stack.
      --threads samples every thread that runs at each tick too, into
      <out>.threads.folded (a root frame per thread) and <out>.game.folded
      (the threads merged), counting a thread only while it runs, and
      <out>.waited.folded: what the other threads ran while the main thread
      waited, each tick's wait shared out among them, in microseconds. The
      main thread waits asleep in the kernel, or in a function that
      --waiting-in names as the stacks do (0x179e90,ntdll.dll+0x1234). --slice
      counts the samples of each stretch of that many seconds apart too, and
      --wait waits for eu4.exe to start: for the game's startup or a load.
      --tree prints a .folded file's stacks as a call tree, or the tree
      below one frame, such as a stretch's.
  cargo xtask saves fetch [--force] [--only short|late]
  cargo xtask saves verify [--print-hashes]
  cargo xtask saves generate (--short | --late | --all) --owner <name> [--out <dir>] [--game-dir <dir>]
      Manages the shared full-DLC test saves in
      %LOCALAPPDATA%\\eu4-harmony-dev\\saves\\ (docs/dev-tools.md). fetch downloads
      and SHA-256 checks them from EU4_HARMONY_SAVES_URL or the release in
      xtask/saves.toml. verify checks local saves against xtask/saves.toml.
      generate produces clean, unmodded compressed saves in a test game.
  cargo xtask crash-dump <dump> <log> [--symbols <dir>] <command>...
      Runs debugger commands on a crash dump with Windows' own dbgeng.dll,
      writing their output to <log>, such as !analyze -v, .ecxr, kn 30, r,
      u @rip-0x20 L20 and lmvm eu4_harmony_core. Symbols come from this
      checkout's release build and Microsoft's symbol server, cached in
      --symbols (%LOCALAPPDATA%\\eu4-harmony-dev\\symbols by default).
";

/// Positional arguments and `--key value` / `--flag` options.
#[derive(Debug)]
struct Args {
    positional: Vec<String>,
    options: HashMap<String, Option<String>>,
    /// The values of the options that may be given more than once, in order.
    repeated: Vec<(String, String)>,
}

impl Args {
    /// Reads `raw`, where `flags` take no value and the options in `values`
    /// take one; any other option is refused.
    fn parse(raw: &[String], flags: &[&str], values: &[&str]) -> Result<Self> {
        Self::parse_repeated(raw, flags, values, &[])
    }

    /// Reads `raw` as [`Args::parse`] does, the options in `repeated` taking
    /// a value each time they are given.
    fn parse_repeated(raw: &[String], flags: &[&str], values: &[&str], repeated: &[&str]) -> Result<Self> {
        let mut args = Args { positional: Vec::new(), options: HashMap::new(), repeated: Vec::new() };
        let mut i = 0;
        while i < raw.len() {
            if let Some(key) = raw[i].strip_prefix("--") {
                if flags.contains(&key) {
                    args.options.insert(key.to_string(), None);
                } else if repeated.contains(&key) {
                    let value = raw.get(i + 1).ok_or_else(|| format!("--{key} needs a value"))?;
                    args.repeated.push((key.to_string(), value.clone()));
                    i += 1;
                } else if values.contains(&key) {
                    let value = raw.get(i + 1).ok_or_else(|| format!("--{key} needs a value"))?;
                    args.options.insert(key.to_string(), Some(value.clone()));
                    i += 1;
                } else {
                    return Err(format!("unknown option --{key}; cargo xtask --help lists them"));
                }
            } else {
                args.positional.push(raw[i].clone());
            }
            i += 1;
        }
        Ok(args)
    }

    fn value(&self, key: &str) -> Option<&str> {
        self.options.get(key).and_then(|v| v.as_deref())
    }

    fn flag(&self, key: &str) -> bool {
        self.options.contains_key(key)
    }

    /// Every value of the repeated option `key`, in order.
    fn values(&self, key: &str) -> Vec<String> {
        self.repeated.iter().filter(|(k, _)| k == key).map(|(_, v)| v.clone()).collect()
    }

    /// The whole number `--key` gives, or `default`.
    fn number(&self, key: &str, default: u32) -> Result<u32> {
        self.value(key).map_or(Ok(default), |v| v.parse().map_err(|_| format!("--{key} takes a whole number; {v:?} is not one")))
    }

    /// `--game-dir`, else the game folder `game::dir` finds.
    fn game_dir(&self) -> Result<PathBuf> {
        eu4_harmony_folders::game_dir(self.value("game-dir").map(Path::new))
    }
}

/// The repository's root, which holds this crate.
fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("xtask sits in the repository").to_path_buf()
}

/// Where `cargo build --release` puts what it builds, for the target
/// `.cargo/config.toml` names.
fn built() -> PathBuf {
    repo().join("target").join("x86_64-pc-windows-msvc").join("release")
}

/// Where `cargo xtask release` builds the player package before packing it,
/// in the profile of its own that Cargo.toml gives it.
fn built_package() -> PathBuf {
    built().with_file_name(files::PACKAGE_PROFILE)
}

/// The development folder path: `EU4_HARMONY_DEV_DIR` when non-empty, else
/// `%LOCALAPPDATA%\eu4-harmony-dev`. Does not create the directory.
pub(crate) fn dev_dir_path() -> Result<PathBuf> {
    match std::env::var_os("EU4_HARMONY_DEV_DIR").filter(|d| !d.is_empty()) {
        Some(dir) => Ok(PathBuf::from(dir.to_string_lossy().replace('/', "\\"))),
        None => Ok(PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA is not set")?).join("eu4-harmony-dev")),
    }
}

/// The development folder, created when missing.
pub(crate) fn dev_dir() -> Result<PathBuf> {
    let base = dev_dir_path()?;
    std::fs::create_dir_all(&base).map_err(|e| format!("cannot make {}: {e}", base.display()))?;
    Ok(base)
}

/// Default symbol cache directory under the development folder, created when
/// missing.
pub(crate) fn symbols_dir() -> Result<PathBuf> {
    let dir = dev_dir()?.join("symbols");
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
    Ok(dir)
}

/// Cargo, run from the repository: the one running this command.
fn cargo() -> std::process::Command {
    let mut cargo = std::process::Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cargo.current_dir(repo());
    cargo
}

/// Runs `command` to its end; an error unless it succeeds.
fn run(mut command: std::process::Command, what: &str) -> Result<()> {
    let status = command.status().map_err(|e| format!("cannot run {what}: {e}"))?;
    status.success().then_some(()).ok_or_else(|| format!("{what} failed"))
}

/// `cargo xtask offline-check`: the core crates' ignored tests, with the game found.
fn with_game(arguments: &[&str], rest: &[String], what: &str) -> Result<()> {
    let mut cargo = cargo();
    cargo.args(arguments).args(rest).env("EU4_GAME_DIR", game::dir()?);
    run(cargo, what)
}

fn has_ignored_test(dir: &Path) -> Result<bool> {
    if !dir.is_dir() {
        return Ok(false);
    }
    for entry in std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))? {
        let path = entry.map_err(|e| format!("cannot read {}: {e}", dir.display()))?.path();
        if path.is_dir() {
            if has_ignored_test(&path)? {
                return Ok(true);
            }
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let text = std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            if text.lines().any(|line| {
                let trimmed = line.trim_start();
                trimmed.starts_with("#[ignore]") || trimmed.starts_with("#[ignore =") || trimmed.starts_with("#[ignore=")
            }) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Discovers every `core/*` crate declaring at least one `#[ignore]`
/// game-file offline check so new crates under `core/` are picked up automatically.
fn offline_check_player_packages(repo_root: &Path) -> Result<Vec<String>> {
    let core_root = repo_root.join("core");
    let mut crate_dirs = Vec::new();
    for entry in std::fs::read_dir(&core_root).map_err(|e| format!("cannot read {}: {e}", core_root.display()))? {
        let path = entry.map_err(|e| format!("cannot read {}: {e}", core_root.display()))?.path();
        if path.is_dir() && path.join("Cargo.toml").is_file() {
            crate_dirs.push(path);
        }
    }
    let mut found = Vec::new();
    for dir in crate_dirs {
        if !has_ignored_test(&dir.join("src"))? {
            continue;
        }
        let manifest_path = dir.join("Cargo.toml");
        let manifest: toml::Value =
            toml::from_str(&std::fs::read_to_string(&manifest_path).map_err(|e| format!("cannot read {}: {e}", manifest_path.display()))?)
                .map_err(|e| format!("cannot parse {}: {e}", manifest_path.display()))?;
        let name = manifest
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(toml::Value::as_str)
            .ok_or_else(|| format!("{} is missing package.name", manifest_path.display()))?;
        found.push(name.to_string());
    }
    found.sort();
    Ok(found)
}

fn offline_check(rest: &[String]) -> Result<()> {
    let root = repo();
    let packages = offline_check_player_packages(&root)?;
    if packages.is_empty() {
        return Err("no core packages with #[ignore] offline checks were discovered".into());
    }
    let mut player_args: Vec<&str> = vec!["test", "--release"];
    for pkg in &packages {
        player_args.push("-p");
        player_args.push(pkg.as_str());
    }
    player_args.extend(["--", "--ignored"]);
    with_game(&player_args, rest, "the offline checks")?;
    // Run `xtask`'s own `eu4.exe` checks via `--bin xtask` so Cargo builds only
    // the unit-test harness and does not attempt to overwrite the running `xtask.exe`.
    if has_ignored_test(&root.join("xtask").join("src"))? {
        with_game(&["test", "--release", "-p", "xtask", "--bin", "xtask", "--", "--ignored"], rest, "xtask's offline checks")?;
    }
    with_game(
        &["test", "--release", "-p", "eu4-harmony-core", "--features", "eu4-harmony-core/dev", "--", "--ignored"],
        rest,
        "the offline checks of the developer build",
    )
}

/// Curated pure-Rust unsafe and state-machine test suites checked under Miri.
const MIRI_SUITES: &[(&str, &str)] = &[
    ("eu4-harmony-core-speed", "modifier_set::tests"),
    ("eu4-harmony-core-render", "window_input::tests"),
    ("eu4-harmony-core-text", "unicode::pages::tests"),
    ("eu4-harmony-lua", "watch::tests"),
];

#[derive(Debug, PartialEq, Eq)]
enum MiriPlan {
    Custom(Vec<String>),
    Suites(Vec<(&'static str, Vec<String>)>),
}

/// Resolves `cargo xtask miri` arguments to curated suite invocations, or
/// forwards explicit `-p`/`--package` arguments directly to `cargo miri test`.
fn plan_miri(rest: &[String]) -> Result<MiriPlan> {
    if rest.is_empty() {
        return Ok(MiriPlan::Suites(MIRI_SUITES.iter().map(|&(pkg, filter)| (pkg, vec![filter.to_string()])).collect()));
    }
    let (before_dd, after_dd) = match rest.iter().position(|arg| arg == "--") {
        Some(idx) => (&rest[..idx], Some(&rest[idx + 1..])),
        None => (rest, None),
    };
    if before_dd.iter().any(|arg| arg == "-p" || arg == "--package" || arg.starts_with("--package=") || (arg.starts_with("-p") && arg.len() > 2)) {
        return Ok(MiriPlan::Custom(rest.to_vec()));
    }

    let (cargo_flags, filters): (Vec<String>, Vec<String>) = before_dd.iter().cloned().partition(|arg| arg.starts_with('-'));

    let build_args = |suite_filters: &[String]| -> Vec<String> {
        let mut args = cargo_flags.clone();
        let mut trailing: Vec<String> = Vec::new();
        if suite_filters.len() == 1 {
            args.push(suite_filters[0].clone());
        } else {
            trailing.extend(suite_filters.iter().cloned());
        }
        if let Some(after) = after_dd {
            trailing.extend(after.iter().cloned());
        }
        if !trailing.is_empty() {
            args.push("--".to_string());
            args.extend(trailing);
        }
        args
    };

    if filters.is_empty() {
        return Ok(MiriPlan::Suites(MIRI_SUITES.iter().map(|&(pkg, suite)| (pkg, build_args(&[suite.to_string()]))).collect()));
    }

    let mut per_suite: Vec<(&'static str, &'static str, Vec<String>)> = Vec::new();
    for term in &filters {
        let mut matched_any = false;
        for &(pkg, suite) in MIRI_SUITES {
            let effective = if suite.contains(term.as_str()) || term.starts_with(suite) {
                Some(term.clone())
            } else if pkg.contains(term.as_str()) {
                Some(suite.to_string())
            } else {
                None
            };
            if let Some(filter) = effective {
                matched_any = true;
                if let Some((_, _, existing)) = per_suite.iter_mut().find(|(p, s, _)| *p == pkg && *s == suite) {
                    if !existing.contains(&filter) {
                        existing.push(filter);
                    }
                } else {
                    per_suite.push((pkg, suite, vec![filter]));
                }
            }
        }
        if !matched_any {
            let available: Vec<String> = MIRI_SUITES.iter().map(|(pkg, suite)| format!("{pkg} ({suite})")).collect();
            return Err(format!("no curated Miri suite matches {term:?}; pass one of [{}] or `-p <package>` explicitly", available.join(", ")));
        }
    }

    let mut planned = Vec::new();
    for (pkg, suite, mut suite_filters) in per_suite {
        if suite_filters.iter().any(|f| f == suite) {
            suite_filters = vec![suite.to_string()];
        }
        planned.push((pkg, build_args(&suite_filters)));
    }
    Ok(MiriPlan::Suites(planned))
}

/// Runs Miri (`-Zmiri-strict-provenance`) on [`MIRI_SUITES`], on curated suites
/// matching `rest`, or with explicit `-p <package>` arguments passed through.
fn miri(rest: &[String]) -> Result<()> {
    let plan = plan_miri(rest)?;
    let check = std::process::Command::new("rustup").args(["run", "nightly", "cargo", "miri", "--version"]).output();
    match check {
        Ok(out) if out.status.success() => {}
        _ => {
            return Err(
                "nightly toolchain with miri is not installed; run: rustup toolchain install nightly --profile minimal --component miri --component rust-src"
                    .into(),
            );
        }
    }
    let mut flags = std::env::var("MIRIFLAGS").unwrap_or_default();
    if !flags.contains("-Zmiri-strict-provenance") {
        if !flags.is_empty() {
            flags.push(' ');
        }
        flags.push_str("-Zmiri-strict-provenance");
    }
    match plan {
        MiriPlan::Custom(args) => {
            let mut cmd = std::process::Command::new("rustup");
            cmd.current_dir(repo()).env("MIRIFLAGS", &flags).args(["run", "nightly", "cargo", "miri", "test"]).args(&args);
            run(cmd, "miri tests")
        }
        MiriPlan::Suites(suites) => {
            for (package, args) in suites {
                let mut cmd = std::process::Command::new("rustup");
                cmd.current_dir(repo()).env("MIRIFLAGS", &flags).args(["run", "nightly", "cargo", "miri", "test", "-p", package, "--lib"]).args(&args);
                run(cmd, &format!("miri {package} {}", args.join(" ")))?;
            }
            Ok(())
        }
    }
}

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let rest = raw.get(1..).unwrap_or_default();
    let result = match raw.first().map(String::as_str) {
        Some("game-dir") => game::dir().map(|dir| println!("{}", dir.display())),
        Some("install") => Args::parse(rest, &["uninstall"], &["game-dir"]).and_then(|a| files::install(&a)),
        Some("game") => claim::run(rest),
        Some("release") => Args::parse(rest, &["no-workshop"], &["out", "channel"]).and_then(|a| files::release(&a)),
        Some("release-check") => Args::parse(rest, &[], &["tag", "out", "branch"]).and_then(|a| release::run(&a)),
        Some("workshop-pack-release") => Args::parse(rest, &[], &["archive", "repo"]).and_then(|a| workshop::pack_from_release(&a)),
        Some("workshop-upload") => {
            Args::parse(rest, &["create", "sync-page", "allow-branch", "allow-local-build"], &["channel", "note", "visibility", "game-dir"])
                .and_then(|a| workshop::upload(&a))
        }
        Some("workshop-sync-page") => Args::parse(rest, &[], &["channel", "visibility", "game-dir"]).and_then(|a| workshop::sync_page(&a)),
        Some("workshop-status") => Args::parse(rest, &[], &["channel", "game-dir"]).and_then(|a| workshop::status(&a)),
        Some("disasm") => disasm::run(rest),
        Some("decompile") => decompile::run(rest),
        Some("verify-binaries") => Args::parse(rest, &[], &["dir"]).and_then(|a| files::verify_binaries(&a)),
        // A player's build's offline checks across every core crate that declares
        // them, then the developer build's with every tool, whose points the
        // player's build does not declare.
        Some("offline-check") => offline_check(rest),
        Some("miri") => miri(rest),
        Some("addresses") => Args::parse(rest, &[], &[]).and_then(|_| addresses::update(&repo())),
        Some("what") => Args::parse(rest, &["brief"], &[]).and_then(|a| {
            if a.positional.is_empty() {
                Err(format!("what takes an address or search terms\n\n{USAGE}"))
            } else {
                addresses::what(&repo(), &a.positional, a.flag("brief"))
            }
        }),
        Some("saves") => saves::run(rest),
        Some("scenario") => scenario::run(rest),
        Some("profile") => Args::parse(rest, &["tree", "wait", "threads"], &["seconds", "hz", "slice", "root", "depth", "min", "waiting-in", "test-game"])
            .and_then(|a| profile::run(&a)),
        // Debugger commands are words of their own, which may start with --.
        Some("crash-dump") => crash_dump::run(rest),
        None | Some("-h" | "--help" | "help") => {
            print!("{USAGE}");
            Ok(())
        }
        Some(other) => Err(format!("unknown command {other:?}\n\n{USAGE}")),
    };
    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn args_take_flags_values_and_positionals_and_refuse_the_rest() {
        let a = Args::parse(&words("--out D:\\r a b --keep-game --rounds 3"), &["keep-game"], &["out", "rounds"]).unwrap();
        assert_eq!(a.positional, ["a", "b"]);
        assert_eq!(a.value("out"), Some("D:\\r"));
        assert!(a.flag("keep-game") && !a.flag("from-report"));
        assert_eq!(a.number("rounds", 10), Ok(3));
        assert_eq!(a.number("days", 30), Ok(30));
        assert!(Args::parse(&words("--rounds"), &[], &["rounds"]).unwrap_err().contains("needs a value"));
        assert!(Args::parse(&words("--round 3"), &[], &["rounds"]).unwrap_err().contains("unknown option --round"));
        assert!(Args::parse(&words("--rounds x"), &[], &["rounds"]).unwrap().number("rounds", 1).unwrap_err().contains("whole number"));
    }

    #[test]
    fn offline_check_discovers_ignored_core_and_xtask_packages() {
        let root = repo();
        let found = offline_check_player_packages(&root).unwrap();
        assert!(found.contains(&"eu4-harmony-core".to_string()), "missing eu4-harmony-core in {found:?}");
        assert!(found.contains(&"eu4-harmony-core-text".to_string()), "missing eu4-harmony-core-text in {found:?}");
        assert!(found.contains(&"eu4-harmony-core-tweaks".to_string()), "missing eu4-harmony-core-tweaks in {found:?}");
        assert!(has_ignored_test(&root.join("xtask").join("src")).unwrap(), "expected xtask to declare an ignored offline check");
    }

    #[test]
    fn miri_plan_routes_filters_to_matching_suites_and_forwards_explicit_packages() {
        assert_eq!(plan_miri(&words("modifier_set")).unwrap(), MiriPlan::Suites(vec![("eu4-harmony-core-speed", words("modifier_set"))]));
        assert_eq!(
            plan_miri(&words("modifier_set::tests::some_test -- --nocapture")).unwrap(),
            MiriPlan::Suites(vec![("eu4-harmony-core-speed", words("modifier_set::tests::some_test -- --nocapture"))])
        );
        // Matching by package name runs the suite's curated filter, never the package name itself.
        assert_eq!(plan_miri(&words("eu4-harmony-lua")).unwrap(), MiriPlan::Suites(vec![("eu4-harmony-lua", words("watch::tests"))]));
        // Multiple suite filters dispatch each to its matching suite.
        assert_eq!(
            plan_miri(&words("modifier_set watch")).unwrap(),
            MiriPlan::Suites(vec![("eu4-harmony-core-speed", words("modifier_set")), ("eu4-harmony-lua", words("watch"))])
        );
        // Multiple filters within one suite move after `--` so libtest receives them all.
        assert_eq!(
            plan_miri(&words("modifier_set::tests::a modifier_set::tests::b -- --nocapture")).unwrap(),
            MiriPlan::Suites(vec![("eu4-harmony-core-speed", words("-- modifier_set::tests::a modifier_set::tests::b --nocapture"))])
        );
        // Libtest flags without positional filters preserve each suite's curated filter.
        assert_eq!(
            plan_miri(&words("-- --nocapture --test-threads 1")).unwrap(),
            MiriPlan::Suites(vec![
                ("eu4-harmony-core-speed", words("modifier_set::tests -- --nocapture --test-threads 1")),
                ("eu4-harmony-core-render", words("window_input::tests -- --nocapture --test-threads 1")),
                ("eu4-harmony-core-text", words("unicode::pages::tests -- --nocapture --test-threads 1")),
                ("eu4-harmony-lua", words("watch::tests -- --nocapture --test-threads 1")),
            ])
        );
        assert_eq!(plan_miri(&words("-p eu4-harmony-core-text --lib pages")).unwrap(), MiriPlan::Custom(words("-p eu4-harmony-core-text --lib pages")));
        assert!(plan_miri(&words("no_such_suite")).unwrap_err().contains("no curated Miri suite matches"));
    }
}
