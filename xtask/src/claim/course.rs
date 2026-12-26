//! The claim's course: a standalone test game claims before starting and
//! releases automatically when the game ends (or via `game stop`), keeping its
//! logs and removing private runtime files; at most [`AT_ONCE`] shared test
//! games run at once, a start waiting for a place while they run; an active or
//! queued exclusive hold (either a single-game `game start --exclusive` or a
//! process-bound scope from `game exclusive` / `scenario`) drains running test
//! games and blocks new shared starts in writer-preference FIFO order; and a
//! multi-launch run, such as the scenario runner's, holds a claim across
//! restarts from `claim_for_run` to `play_within`'s release
//! (docs/dev-tools.md#test-games).
//! It reaches the computer only through [`Machine`], so that the order of its
//! writes of the record against what it does to the games and the folders is
//! what the tests below follow.
use super::machine::{Kept, Machine, ProxyStatus, StartedGame};
use super::record::{self, Claim, Exclusive, ExclusiveKind, Found, GameEnd, Process, Seen, State, AT_ONCE};
use crate::Result;
use eu4_harmony_client::start::{Start, TestGame};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Duration,
};

/// How a test game is started.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Starting {
    /// Start with the window shown from launch (instead of `-harmony_hidden`).
    pub visible: bool,
    /// Keep audio enabled (instead of `-harmony_mute`).
    pub sound: bool,
    /// Copy the player's game settings into the test game's user folder.
    pub player_settings: bool,
    /// Copy the player's framework settings into the test game's user folder.
    pub player_framework_settings: bool,
    /// Copy the player's active playset (relocated `.mod` descriptors) into
    /// the test game's user folder before layering any `--mod` test mods.
    pub player_playset: bool,
    pub seed: Option<u32>,
    /// The saves to copy (explicit paths or names from `%LOCALAPPDATA%\eu4-harmony-dev\saves\`) into the test game's user folder.
    pub saves: Vec<String>,
    /// The developer tools' options to start the core with, in place of this
    /// checkout's `dev.toml`.
    pub options: Option<String>,
    /// Test mods, folders of Harmony mods, put in the test game's playset
    /// ; a start with none takes them out.
    pub mods: Vec<PathBuf>,
    /// The folder of the build to start the core of, in place of this
    /// checkout's last build: a copy of a build of its, made aside so that
    /// another build may follow while this one plays.
    pub build: Option<PathBuf>,
    /// Leave the test game's `dlc_load.json` untouched on launch (for testing
    /// missing or corrupt playset recovery).
    pub preserve_dlc_load: bool,
    /// Leave the test game's synthetic `settings.txt` and
    /// `eu4-harmony/settings.txt` untouched on launch (for multi-phase
    /// scenarios that edit settings before restarting).
    pub preserve_settings: bool,
    /// Point `-harmony_core` at a non-PE dummy DLL containing only client
    /// launch marker strings so `version.dll` exercises its live load-failure
    /// path.
    pub corrupt_core: bool,
}

/// Exclusive policy for a standalone `game start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchExclusive<'a> {
    /// Normal shared test game: waits behind any exclusive hold/queue and
    /// shares the [`AT_ONCE`] pool.
    Shared,
    /// Single-game exclusive hold bound to this claim's lifetime
    /// (`game start --exclusive`).
    Game,
    /// Run inside an active enclosing exclusive scope (`EU4_HARMONY_EXCLUSIVE`).
    InScope(&'a str),
}

/// An acquired exclusive scope, either newly owned by this process or
/// reentrantly borrowed from an enclosing `EU4_HARMONY_EXCLUSIVE` scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExclusiveScope {
    pub token: String,
    /// `true` when this handle queued and owns the `ExclusiveKind::Scope` entry
    /// in `claims.json`; `false` when reentrantly reusing an enclosing scope.
    pub owned: bool,
    /// Folders of claims already present under `token` when this scope was
    /// entered, so a reentrant inner scope never stops games started outside it.
    pub pre_existing_folders: Vec<String>,
}

/// Monotonic sequence mixed into exclusive tokens for per-process uniqueness.
static EXCLUSIVE_SEQ: AtomicU64 = AtomicU64::new(1);

fn new_exclusive_token<M: Machine>(m: &M, owner: &str) -> String {
    let (_, stamp) = m.stamps();
    let me = m.me();
    let seq = EXCLUSIVE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{owner}-{stamp}-{}-{}-{seq}", me.id, me.started)
}

fn remove_claim_from_state(state: &mut State, owner: &str, folder: &str) {
    let mut removed_tokens = Vec::new();
    state.claims.retain(|c| {
        if c.owner == owner && c.folder == folder {
            if let Some(tok) = &c.exclusive {
                removed_tokens.push(tok.clone());
            }
            false
        } else {
            true
        }
    });
    for tok in removed_tokens {
        state.remove_game_exclusive(&tok);
    }
}

/// How often a start waiting for a place looks whether one is free.
const PLACE_LOOKS_EVERY: Duration = Duration::from_secs(5);
/// How long `launch` or `stop` waits for a previous follower/releaser to finish
/// releasing the same owner's claim.
const FINISH_WAIT_STEPS: usize = 40;
const FINISH_POLL: Duration = Duration::from_millis(250);

/// What this process sees now, for a look at the record.
fn seen<M: Machine>(m: &M) -> Seen<'_> {
    Seen { me: m.me(), alive: Box::new(|p| m.alive(p)) }
}

/// The pipe of `owner`'s test game.
pub fn pipe_of(owner: &str) -> Result<String> {
    eu4_harmony_remote::pipe_of(Some(owner))
}

/// The claim's test game's user folder.
pub fn user_dir(claim: &Claim) -> PathBuf {
    Path::new(&claim.folder).join("user")
}

/// `owner`'s claim, once its folder is made.
pub fn held_by<M: Machine>(m: &M, owner: &str) -> Result<Claim> {
    match m.locked(|s| s.of(owner).cloned())? {
        Some(c) if c.ready => Ok(c),
        Some(_) => Err(format!("{owner}'s test game is being set up")),
        None => Err(format!("{owner} has no active test game")),
    }
}

/// The process of the claim's test game while it runs: the one it was
/// started as, or the one serving its pipe, which a restart started.
fn game_of<M: Machine>(m: &M, claim: &Claim) -> Option<u32> {
    claim.game.filter(|g| m.alive(g)).map(|g| g.id).or_else(|| m.serving(&pipe_of(&claim.owner).ok()?))
}

/// The process of `owner`'s test game while it runs.
pub fn game_of_owner<M: Machine>(m: &M, owner: &str) -> Option<u32> {
    game_of(m, &held_by(m, owner).ok()?)
}

/// How the games of `owner`'s test game have ended so far, as its follower
/// wrote them; none when `owner` has no active test game.
pub fn ends_of<M: Machine>(m: &M, owner: &str) -> Vec<GameEnd> {
    held_by(m, owner).map(|c| m.ends(Path::new(&c.folder))).unwrap_or_default()
}

/// Verifies that `game_dir` has an up-to-date framework proxy (`version.dll`).
fn require_proxy<M: Machine>(m: &M, game_dir: &Path) -> Result<()> {
    match m.proxy_status(game_dir) {
        ProxyStatus::Ready => Ok(()),
        ProxyStatus::Missing => Err(format!(
            "Harmony's proxy version.dll is not installed in {}: run `cargo build --release` and `cargo xtask install` with the game closed first",
            game_dir.display()
        )),
        ProxyStatus::Outdated => Err(format!(
            "the framework's proxy in {} cannot load a test game's core: run `cargo xtask install` with the game closed to update it",
            game_dir.display()
        )),
    }
}

/// Whether `claim` has no live game and no live process owning it. Checks fast
/// process liveness before probing the named pipe.
fn is_orphaned<M: Machine>(m: &M, claim: &Claim, seen: &Seen) -> bool {
    if !claim.orphaned(seen, false) {
        return false;
    }
    game_of(m, claim).is_none()
}

/// Reaps claims that were cut short while their folder was made, ready claims
/// whose game, starter, runner, follower and releaser have all ended (for
/// example if `follow.exe` was terminated externally), and exclusive holds
/// whose holder process (and claim, for game-bound holds) is gone.
fn reap_stale<M: Machine>(m: &M, skip_owner: Option<&str>) -> Result<()> {
    let me = m.me();
    let (cut, orphaned, stale_exclusive) = m.locked(|s| {
        let seen = seen(m);
        let mut cut = Vec::new();
        let mut orphaned = Vec::new();
        let mut kept = Vec::with_capacity(s.claims.len());
        for mut c in s.claims.drain(..) {
            if c.cut_short(&seen) {
                cut.push(c);
            } else if skip_owner != Some(c.owner.as_str()) && is_orphaned(m, &c, &seen) {
                c.releasing = Some(me);
                orphaned.push(c.clone());
                kept.push(c);
            } else {
                kept.push(c);
            }
        }
        s.claims = kept;
        let stale_exclusive = s.prune_exclusive(&seen);
        (cut, orphaned, stale_exclusive)
    })?;
    for c in &cut {
        m.say(&format!("{}'s claim was cut short while it was made; its folder goes", c.owner));
        let _ = m.remove_folder(Path::new(&c.folder));
    }
    for ex in &stale_exclusive {
        m.say(&format!("cleaned up ended exclusive hold {}", ex.describe()));
    }
    for c in &orphaned {
        let folder = Path::new(&c.folder);
        m.mark_released(folder);
        m.stop_following(folder);
        match m.keep_and_remove(folder) {
            Ok(kept) => {
                let _ = m.locked(|s| {
                    remove_claim_from_state(s, &c.owner, &c.folder);
                    let seen = seen(m);
                    s.prune_exclusive(&seen);
                });
                if kept.any {
                    m.say(&format!("cleaned up ended test game {} (kept: {})", c.owner, folder.join("kept").display()));
                } else {
                    m.say(&format!("cleaned up ended test game {}", c.owner));
                }
            }
            Err(e) => {
                let _ = m.locked(|s| {
                    if let Some(entry) = s.claims.iter_mut().find(|entry| entry.owner == c.owner && entry.folder == c.folder) {
                        entry.releasing = None;
                    }
                });
                m.say(&format!("could not clean up ended test game {}: {e}", c.owner));
            }
        }
    }
    Ok(())
}

/// Verifies that `token` is the currently active front exclusive hold and
/// returns its entry.
pub fn verify_active_exclusive<M: Machine>(m: &M, token: &str) -> Result<Exclusive> {
    reap_stale(m, None)?;
    m.locked(|s| {
        let seen = seen(m);
        s.prune_exclusive(&seen);
        match s.exclusive_position(token) {
            Some(0) => Ok(s.exclusive[0].clone()),
            Some(pos) => Err(format!("exclusive hold {token:?} is still waiting in queue (position {pos}) and is not active yet")),
            None => Err(format!("exclusive hold {token:?} is no longer active")),
        }
    })?
}

/// Waits briefly if `owner`'s previous game has ended and its follower or a
/// concurrent `stop` is still finishing release (or checking for a vanilla
/// restart).
fn wait_finishing<M: Machine>(m: &M, owner: &str) -> Result<()> {
    for _ in 0..FINISH_WAIT_STEPS {
        let finishing = m.locked(|s| {
            let Some(c) = s.of(owner) else { return false };
            let seen = seen(m);
            c.finishing(&seen, game_of(m, c).is_some())
        })?;
        if !finishing {
            return Ok(());
        }
        m.wait(FINISH_POLL);
    }
    Ok(())
}

/// Creates a new claim record and its synthetic user folder. When `runner` is
/// `None`, `maker` stays set after `ready = true` so the claim is protected
/// while `launch` waits for a place and starts the game. When
/// `queue_game_exclusive` is set, enqueues a game-bound exclusive hold under
/// `exclusive_token` atomically when the claim becomes ready.
fn create_claim<M: Machine>(
    m: &M,
    owner: &str,
    purpose: &str,
    game_dir: &Path,
    runner: Option<Process>,
    exclusive_token: Option<String>,
    queue_game_exclusive: bool,
) -> Result<Claim> {
    require_proxy(m, game_dir)?;
    reap_stale(m, None)?;
    if runner.is_none() {
        wait_finishing(m, owner)?;
        reap_stale(m, None)?;
    }
    let claims = m.claims()?;
    let seen = seen(m);
    let mut created: Option<Claim> = None;
    let mut existing: Option<(Claim, Option<u32>)> = None;
    let (found, cut) = m.locked(|s| {
        let (found, cut) = record::look(owner, s, &seen);
        match found {
            Found::Free => {
                let (since, stamp) = m.stamps();
                let folder = claims.join(format!("{owner}-{stamp}"));
                let claim = Claim {
                    owner: owner.to_string(),
                    purpose: purpose.to_string(),
                    checkout: crate::repo().display().to_string(),
                    since,
                    folder: folder.display().to_string(),
                    maker: Some(m.me()),
                    ready: false,
                    game: None,
                    starting: None,
                    runner,
                    follower: None,
                    releasing: None,
                    exclusive: exclusive_token.clone(),
                };
                s.claims.push(claim.clone());
                created = Some(claim);
            }
            Found::Held => {
                if let Some(c) = s.of(owner).cloned() {
                    let pid = game_of(m, &c);
                    existing = Some((c, pid));
                }
            }
            Found::BeingMade(_) => {}
        }
        (found, cut)
    })?;
    for c in &cut {
        m.say(&format!("{}'s claim was cut short while it was made; its folder goes", c.owner));
        m.remove_folder(Path::new(&c.folder))?;
    }
    match found {
        Found::Held => {
            if let Some((held, Some(id))) = existing {
                Err(format!("{}'s test game runs already (eu4.exe {id}); cargo xtask game stop ends it", held.owner))
            } else if let Some((held, None)) = existing {
                Err(format!("{owner} holds a test game already: {}", held.describe()))
            } else {
                Err(format!("{owner} holds a test game already"))
            }
        }
        Found::BeingMade(why) => Err(why),
        Found::Free => {
            let mut claim = created.expect("Free branch created claim");
            let folder = PathBuf::from(&claim.folder);
            if let Err(e) = m.make_folder(&folder) {
                let _ = m.remove_folder(&folder);
                m.locked(|s| remove_claim_from_state(s, owner, &claim.folder))?;
                return Err(format!("the test game's folder could not be made, so it is not claimed: {e}"));
            }
            let me = m.me();
            let mut finalized = false;
            m.locked(|s| {
                if let Some(c) = s.claims.iter_mut().find(|c| c.owner == owner && c.folder == claim.folder) {
                    c.ready = true;
                    if runner.is_some() {
                        c.maker = None;
                    }
                    claim = c.clone();
                    finalized = true;
                    if queue_game_exclusive {
                        if let Some(tok) = exclusive_token {
                            s.exclusive.push(Exclusive {
                                token: tok,
                                owner: owner.to_string(),
                                purpose: purpose.to_string(),
                                since: claim.since.clone(),
                                kind: ExclusiveKind::Game,
                                holder: me,
                            });
                        }
                    }
                }
            })?;
            if !finalized {
                let _ = m.remove_folder(&folder);
                return Err(format!("{owner}'s claim was removed while its folder was being created"));
            }
            Ok(claim)
        }
    }
}

/// Removes `claim` from the record (along with any game-bound exclusive hold)
/// and deletes its folder (used when setup fails before a game process is ever
/// launched).
fn discard_claim<M: Machine>(m: &M, claim: &Claim) {
    let _ = m.remove_folder(Path::new(&claim.folder));
    let _ = m.locked(|s| remove_claim_from_state(s, &claim.owner, &claim.folder));
}

/// Ends the game of a claim being released and keeps its logs.
fn end_and_keep<M: Machine>(m: &M, claim: &Claim) -> Result<(Vec<GameEnd>, Kept)> {
    let folder = Path::new(&claim.folder);
    m.mark_released(folder);
    if let Some(id) = game_of(m, claim) {
        m.end_game(id)?;
    }
    m.stop_following(folder);
    let ends = m.ends(folder);
    let kept = m.keep_and_remove(folder)?;
    Ok((ends, kept))
}

/// Prints the release summary for `claim`.
fn report_release<M: Machine>(m: &M, claim: &Claim, ends: &[GameEnd], kept: Kept) {
    m.say(&format!("released {}'s test game, held since {}", claim.owner, claim.since));
    for end in ends {
        m.say(&format!("  {}", end.describe()));
    }
    let crashed = kept.crashed || ends.iter().any(GameEnd::crashed);
    m.say(if crashed { "  the game crashed" } else { "  the game did not crash" });
    if kept.any || !ends.is_empty() || crashed {
        m.say(&format!("  kept: {}", Path::new(&claim.folder).join("kept").display()));
    }
}

/// The claims whose test games run or are being started.
fn running_claims<'a, M: Machine>(m: &M, state: &'a State) -> Vec<&'a Claim> {
    state.claims.iter().filter(|c| game_of(m, c).is_some() || c.starting.is_some_and(|p| m.alive(&p))).collect()
}

/// The claims that must drain before an exclusive hold may proceed: any claim
/// with a running or starting test game, or a live `follow.exe` / releaser
/// (which covers vanilla return-to-main-menu restarts and log archival cleanup).
fn draining_claims<'a, M: Machine>(m: &M, state: &'a State) -> Vec<&'a Claim> {
    state
        .claims
        .iter()
        .filter(|c| {
            game_of(m, c).is_some()
                || c.starting.is_some_and(|p| m.alive(&p))
                || c.follower.is_some_and(|p| m.alive(&p))
                || c.releasing.is_some_and(|p| m.alive(&p))
        })
        .collect()
}

/// The owners of the test games that run or are being started.
fn running<M: Machine>(m: &M, state: &State) -> Vec<String> {
    running_claims(m, state).into_iter().map(|c| c.owner.clone()).collect()
}

/// Takes a running place for `owner`'s start, respecting both the writer-
/// preference FIFO exclusive queue and the [`AT_ONCE`] shared concurrency
/// limit, waiting until a place is free or `given_up`.
fn take_place<M: Machine>(m: &M, owner: &str, exclusive_token: Option<&str>, given_up: &dyn Fn() -> bool) -> Result<()> {
    enum Decision {
        Granted,
        Wait(String),
        Error(String),
    }

    let me = m.me();
    let mut last_message: Option<String> = None;
    loop {
        if given_up() {
            return Err("given up waiting for a place to start the test game".into());
        }
        reap_stale(m, Some(owner))?;
        let decision = m.locked(|s| {
            let seen = seen(m);
            s.prune_exclusive(&seen);
            if s.of(owner).is_none() {
                return Decision::Error(format!("{owner}'s claim was removed while waiting for a place"));
            }
            if let Some(tok) = exclusive_token {
                match s.exclusive_position(tok) {
                    None => Decision::Error(format!("exclusive hold {tok:?} is no longer active")),
                    Some(pos) if pos > 0 => {
                        let head = &s.exclusive[0];
                        Decision::Wait(format!("waiting for exclusive hold ahead of it: {} (queue position {pos})", head.describe()))
                    }
                    Some(_) => {
                        let active_same_scope =
                            running_claims(m, s).into_iter().find(|c| c.owner != owner && c.exclusive.as_deref() == Some(tok)).map(|c| c.owner.clone());
                        if let Some(other_owner) = active_same_scope {
                            let holder_owner = &s.exclusive[0].owner;
                            return Decision::Error(format!(
                                "exclusive hold {holder_owner} already has a running test game ({other_owner}); stop it before starting another"
                            ));
                        }
                        let others: Vec<String> = draining_claims(m, s).into_iter().filter(|c| c.owner != owner).map(|c| c.owner.clone()).collect();
                        if others.is_empty() {
                            if let Some(c) = s.of_mut(owner) {
                                c.starting = Some(me);
                                Decision::Granted
                            } else {
                                Decision::Error(format!("{owner}'s claim was removed while waiting for a place"))
                            }
                        } else {
                            Decision::Wait(format!(
                                "waiting for {} running test game(s) to end before exclusive hold begins: {}",
                                others.len(),
                                others.join(", ")
                            ))
                        }
                    }
                }
            } else if let Some(head) = s.exclusive_head() {
                Decision::Wait(format!("exclusive hold by {} is active or queued; waiting for it to finish", head.describe()))
            } else {
                let others: Vec<String> = running(m, s).into_iter().filter(|o| o != owner).collect();
                if others.len() < AT_ONCE {
                    if let Some(c) = s.of_mut(owner) {
                        c.starting = Some(me);
                        Decision::Granted
                    } else {
                        Decision::Error(format!("{owner}'s claim was removed while waiting for a place"))
                    }
                } else {
                    Decision::Wait(format!("{AT_ONCE} test games run already ({}); waiting for one of them to end", others.join(", ")))
                }
            }
        })?;
        match decision {
            Decision::Granted => return Ok(()),
            Decision::Error(e) => return Err(e),
            Decision::Wait(message) => {
                if given_up() {
                    return Err(format!("given up waiting: {message}"));
                }
                if last_message.as_deref() != Some(message.as_str()) {
                    m.say(&message);
                    last_message = Some(message);
                }
                m.wait(PLACE_LOOKS_EVERY);
            }
        }
    }
}

/// Acquires an exclusive scope for `owner` (or reentrantly borrows
/// `inherited_token` when already inside an active exclusive scope).
///
/// For a new scope, pushes an [`ExclusiveKind::Scope`] entry onto the FIFO
/// queue and waits until it reaches the front and every running, restarting,
/// or finishing test game has ended. On `given_up`, withdraws its queue entry
/// and fails.
pub fn acquire_exclusive_scope<M: Machine>(
    m: &M,
    owner: &str,
    purpose: &str,
    inherited_token: Option<&str>,
    given_up: &dyn Fn() -> bool,
) -> Result<ExclusiveScope> {
    if given_up() {
        return Err("given up waiting for exclusive hold".into());
    }
    if let Some(tok) = inherited_token {
        let active = verify_active_exclusive(m, tok)?;
        let pre_existing_folders =
            m.locked(|s| s.claims.iter().filter(|c| c.exclusive.as_deref() == Some(tok)).map(|c| c.folder.clone()).collect::<Vec<_>>())?;
        m.say(&format!("reusing active exclusive hold {}", active.describe()));
        return Ok(ExclusiveScope { token: tok.to_string(), owned: false, pre_existing_folders });
    }

    reap_stale(m, None)?;
    let token = new_exclusive_token(m, owner);
    let me = m.me();
    let (since, _) = m.stamps();
    m.locked(|s| {
        let seen = seen(m);
        s.prune_exclusive(&seen);
        s.exclusive.push(Exclusive {
            token: token.clone(),
            owner: owner.to_string(),
            purpose: purpose.to_string(),
            since,
            kind: ExclusiveKind::Scope,
            holder: me,
        });
    })?;

    enum Decision {
        Granted,
        Wait(String),
        Lost,
    }

    let mut last_message: Option<String> = None;
    loop {
        if given_up() {
            let _ = m.locked(|s| s.remove_exclusive(&token));
            return Err("given up waiting for exclusive hold".into());
        }
        reap_stale(m, None)?;
        let decision = m.locked(|s| {
            let seen = seen(m);
            s.prune_exclusive(&seen);
            match s.exclusive_position(&token) {
                None => Decision::Lost,
                Some(pos) if pos > 0 => {
                    let head = &s.exclusive[0];
                    Decision::Wait(format!("waiting for exclusive hold ahead of it: {} (queue position {pos})", head.describe()))
                }
                Some(_) => {
                    let others: Vec<String> = draining_claims(m, s).into_iter().map(|c| c.owner.clone()).collect();
                    if others.is_empty() {
                        Decision::Granted
                    } else {
                        Decision::Wait(format!("waiting for {} running test game(s) to end before exclusive hold begins: {}", others.len(), others.join(", ")))
                    }
                }
            }
        })?;
        match decision {
            Decision::Granted => {
                m.say(&format!("acquired exclusive hold for {owner}"));
                return Ok(ExclusiveScope { token, owned: true, pre_existing_folders: Vec::new() });
            }
            Decision::Lost => return Err(format!("exclusive hold for {owner} was unexpectedly removed from the queue")),
            Decision::Wait(message) => {
                if given_up() {
                    let _ = m.locked(|s| s.remove_exclusive(&token));
                    return Err(format!("given up waiting for exclusive hold: {message}"));
                }
                if last_message.as_deref() != Some(message.as_str()) {
                    m.say(&message);
                    last_message = Some(message);
                }
                m.wait(PLACE_LOOKS_EVERY);
            }
        }
    }
}

/// Releases an [`ExclusiveScope`]: stops and releases any test games created
/// within this scope that are still active (preserving their `kept\` logs),
/// and removes the scope's exclusive queue entry if `scope.owned`.
pub fn release_exclusive_scope<M: Machine>(m: &M, scope: &ExclusiveScope) -> Result<()> {
    let leftovers: Vec<(String, String)> = m.locked(|s| {
        s.claims
            .iter()
            .filter(|c| c.exclusive.as_deref() == Some(scope.token.as_str()) && !scope.pre_existing_folders.contains(&c.folder))
            .map(|c| (c.owner.clone(), c.folder.clone()))
            .collect()
    })?;
    let mut first_err: Option<String> = None;
    for (owner, folder) in leftovers {
        match stop_and_release_matching(m, &owner, Some(&folder), Some(&scope.token)) {
            Ok(()) => {}
            Err(e) if e == format!("{owner} has no active test game") => {}
            Err(e) => {
                m.say(&format!("cleaning up exclusive test game {owner}: {e}"));
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }
    if scope.owned {
        if let Err(e) = m.locked(|s| s.remove_exclusive(&scope.token)) {
            if first_err.is_none() {
                first_err = Some(e);
            }
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Runs `body` inside an acquired [`ExclusiveScope`], guaranteeing cleanup of
/// leftover scope test games and release of the exclusive hold on return,
/// error, or panic.
pub fn within_exclusive_scope<M: Machine, T>(
    m: &M,
    owner: &str,
    purpose: &str,
    inherited_token: Option<&str>,
    given_up: &dyn Fn() -> bool,
    body: impl FnOnce(&ExclusiveScope) -> Result<T>,
) -> Result<T> {
    let scope = acquire_exclusive_scope(m, owner, purpose, inherited_token, given_up)?;
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(&scope)));
    let released = release_exclusive_scope(m, &scope);
    given_back(ran, released, "releasing the exclusive hold")
}

enum StartError {
    /// Failed before invoking `start_game` (no game process ran).
    Prepare(String),
    /// Failed during `start_game` (the game may have written logs or crashed).
    Start(String),
}

impl StartError {
    fn into_message(self) -> String {
        match self {
            Self::Prepare(e) | Self::Start(e) => e,
        }
    }
}

/// Parameters for launching a standalone test game via [`launch`].
pub struct Launch<'a> {
    pub owner: &'a str,
    pub purpose: &'a str,
    pub game_dir: &'a Path,
    pub starting: &'a Starting,
    pub wait: Duration,
    pub exclusive: LaunchExclusive<'a>,
}

/// Claims a test game for `req.owner`, starts it with `req.starting`, and
/// attaches `follow.exe` with auto-release so the claim ends when the game
/// ends. Any failure cleans up or releases the claim automatically.
pub fn launch<M: Machine>(m: &M, req: &Launch<'_>, given_up: &dyn Fn() -> bool) -> Result<f64> {
    let (owner, purpose, game_dir, starting, wait, exclusive) = (req.owner, req.purpose, req.game_dir, req.starting, req.wait, req.exclusive);
    let (exclusive_token, queue_game_exclusive) = match exclusive {
        LaunchExclusive::Shared => (None, false),
        LaunchExclusive::Game => (Some(new_exclusive_token(m, owner)), true),
        LaunchExclusive::InScope(tok) => {
            verify_active_exclusive(m, tok)?;
            (Some(tok.to_string()), false)
        }
    };
    let claim = create_claim(m, owner, purpose, game_dir, None, exclusive_token.clone(), queue_game_exclusive)?;
    if let Err(e) = take_place(m, owner, exclusive_token.as_deref(), given_up) {
        discard_claim(m, &claim);
        return Err(e);
    }
    match start_in_place(m, owner, &claim, game_dir, starting, wait, true) {
        Ok(seconds) => {
            let folder = Path::new(&claim.folder);
            m.say(&format!("started test game {owner}: {}", folder.display()));
            m.say(&format!("  ask it with eu4-harmony game --test-game {owner} ..., or with EU4_HARMONY_TEST_GAME={owner}"));
            m.say(&format!("  logs will be kept in {} when the game ends", folder.join("kept").display()));
            Ok(seconds)
        }
        Err(StartError::Prepare(e)) => {
            discard_claim(m, &claim);
            Err(e)
        }
        Err(StartError::Start(e)) => {
            let mut latest = claim.clone();
            let _ = m.locked(|s| {
                if let Some(c) = s.claims.iter_mut().find(|c| c.owner == owner && c.folder == claim.folder) {
                    c.starting = None;
                    c.releasing = Some(m.me());
                    latest = c.clone();
                }
            });
            match end_and_keep(m, &latest) {
                Ok((ends, kept)) => {
                    let _ = m.locked(|s| remove_claim_from_state(s, owner, &claim.folder));
                    if !ends.is_empty() || kept.any || kept.crashed {
                        report_release(m, &latest, &ends, kept);
                    }
                }
                Err(release_err) => {
                    let _ = m.locked(|s| {
                        if let Some(c) = s.claims.iter_mut().find(|c| c.owner == owner && c.folder == claim.folder) {
                            c.releasing = None;
                        }
                    });
                    return Err(format!("{e}; releasing the test game: {release_err}"));
                }
            }
            Err(e)
        }
    }
}

/// Starts `owner`'s test game inside an already-held run claim (such as the
/// scenario runner's), waiting for a place while [`AT_ONCE`] other test games
/// run (or while an exclusive hold runs), then up to `wait` for its main menu.
/// `follow.exe` records exit codes without auto-releasing, because the run
/// itself releases the claim in [`play_within`].
pub fn start_game<M: Machine>(m: &M, owner: &str, game_dir: &Path, starting: &Starting, wait: Duration, given_up: &dyn Fn() -> bool) -> Result<f64> {
    let claim = held_by(m, owner)?;
    if let Some(id) = game_of(m, &claim) {
        return Err(format!("{owner}'s test game runs already (eu4.exe {id}); cargo xtask game stop ends it"));
    }
    take_place(m, owner, claim.exclusive.as_deref(), given_up)?;
    let started = start_in_place(m, owner, &claim, game_dir, starting, wait, false).map_err(StartError::into_message);
    m.locked(|s| s.of_mut(owner).map(|c| c.starting = None))?;
    started
}

/// Starts the claim's test game, which has a place to run in.
fn start_in_place<M: Machine>(
    m: &M,
    owner: &str,
    claim: &Claim,
    game_dir: &Path,
    starting: &Starting,
    wait: Duration,
    auto_release: bool,
) -> std::result::Result<f64, StartError> {
    let folder = Path::new(&claim.folder);
    let core = m.prepare_start(folder, game_dir, starting).map_err(StartError::Prepare)?;
    let user = user_dir(claim);
    let log = user.join("eu4-harmony").join("logs").join("core.log");
    let test_game = TestGame { name: owner.to_string(), user_dir: user, core };
    let start = Start { hidden: !starting.visible, mute: !starting.sound, seed: starting.seed, user_dir: None, test_game: Some(test_game) };
    // A game that ends before its main menu is followed by no `follow.exe`,
    // so the start records its end, for the release to tell of.
    let (started, seconds) = m.start_game(game_dir, &log, &start, wait).map_err(|failed| {
        if let Some(ended) = failed.ended {
            m.record_end(folder, Process { id: ended.id, started: ended.started }, ended.code);
        }
        StartError::Start(failed.message)
    })?;
    let game = started.process();
    m.locked(|s| s.of_mut(owner).map(|c| c.game = Some(game))).map_err(StartError::Start)?;
    let pipe = start.pipe().map_err(StartError::Start)?;
    let follower = match m.follow(folder, owner, started, &pipe, auto_release) {
        Ok(follower) => follower,
        Err(e) => {
            m.say(&format!("its end will not be followed: {e}"));
            None
        }
    };
    m.locked(|s| {
        if let Some(c) = s.of_mut(owner) {
            c.follower = follower;
            c.starting = None;
            c.maker = None;
        }
    })
    .map_err(StartError::Start)?;
    Ok(seconds)
}

/// Ends `owner`'s test game without releasing its claim (used by `scenario`
/// and `saves generate` between restarts inside [`play_within`]).
pub fn stop_game<M: Machine>(m: &M, owner: &str) -> Result<()> {
    let claim = held_by(m, owner)?;
    match game_of(m, &claim) {
        Some(id) => {
            m.end_game(id)?;
            m.say("the test game is closed");
        }
        None => m.say("the test game was not running"),
    }
    Ok(())
}

/// Automatically releases a game-instance-bound claim when `follow.exe` sees
/// the game has ended (and is not restarting). Never touches runner-owned
/// claims or claims already being released by another process.
pub fn auto_release<M: Machine>(m: &M, owner: &str, folder: &Path) -> Result<()> {
    let me = m.me();
    let claim = m.locked(|s| {
        let seen = seen(m);
        let c = s.claims.iter_mut().find(|c| c.owner == owner && Path::new(&c.folder) == folder)?;
        if c.runner.is_some() || c.releasing_by_other(&seen) || game_of(m, c).is_some() {
            return None;
        }
        c.releasing = Some(me);
        Some(c.clone())
    })?;
    let Some(claim) = claim else { return Ok(()) };
    match m.keep_and_remove(folder) {
        Ok(_) => {
            m.locked(|s| remove_claim_from_state(s, &claim.owner, &claim.folder))?;
            Ok(())
        }
        Err(e) => {
            let _ = m.locked(|s| {
                if let Some(c) = s.claims.iter_mut().find(|c| c.owner == claim.owner && c.folder == claim.folder) {
                    c.releasing = None;
                }
            });
            Err(e)
        }
    }
}

/// `cargo xtask game stop --owner <name>`: ends `owner`'s test game (if still
/// running) and releases its claim, keeping logs and crash folders in `kept\`.
/// Refuses to stop a claim owned by an active runner or an enclosing exclusive
/// scope unless `caller_exclusive_token` matches that scope.
pub fn stop_and_release<M: Machine>(m: &M, owner: &str, caller_exclusive_token: Option<&str>) -> Result<()> {
    stop_and_release_matching(m, owner, None, caller_exclusive_token)
}

fn stop_and_release_matching<M: Machine>(m: &M, owner: &str, expected_folder: Option<&str>, caller_exclusive_token: Option<&str>) -> Result<()> {
    reap_stale(m, Some(owner))?;
    let me = m.me();
    loop {
        enum Action {
            Release(Box<Claim>),
            WaitOther(String),
            Missing,
            BeingMade(u32),
            ManagedByRunner(u32),
            ManagedByExclusiveScope(String, u32),
        }
        let action = m.locked(|s| {
            let seen = seen(m);
            s.prune_exclusive(&seen);
            let Some(c) = s.of(owner) else { return Action::Missing };
            if let Some(folder) = expected_folder {
                if c.folder != folder || c.exclusive.as_deref() != caller_exclusive_token {
                    return Action::Missing;
                }
            }
            if !c.ready {
                if let Some(maker) = c.maker.filter(|p| *p != me && m.alive(p)) {
                    return Action::BeingMade(maker.id);
                }
            }
            if c.releasing_by_other(&seen) {
                return Action::WaitOther(c.folder.clone());
            }
            if let Some(runner) = c.runner.filter(|p| *p != me && m.alive(p)) {
                return Action::ManagedByRunner(runner.id);
            }
            if let Some(tok) = c.exclusive.as_deref() {
                if caller_exclusive_token != Some(tok) {
                    if let Some(scope) =
                        s.exclusive.iter().find(|ex| ex.kind == ExclusiveKind::Scope && ex.token == tok && ex.holder != me && m.alive(&ex.holder))
                    {
                        return Action::ManagedByExclusiveScope(scope.owner.clone(), scope.holder.id);
                    }
                }
            }
            let c = s.of_mut(owner).expect("owner just found");
            c.releasing = Some(me);
            Action::Release(Box::new(c.clone()))
        })?;
        match action {
            Action::Missing => return Err(format!("{owner} has no active test game")),
            Action::BeingMade(pid) => {
                return Err(format!("{owner}'s test game is being set up by process {pid}; wait for it or interrupt that process instead"));
            }
            Action::ManagedByRunner(pid) => {
                return Err(format!("{owner}'s test game is managed by a running task (process {pid}); interrupt that task instead"));
            }
            Action::ManagedByExclusiveScope(scope_owner, pid) => {
                return Err(format!(
                    "{owner}'s test game belongs to an active exclusive scope held by {scope_owner} (process {pid}); interrupt that task instead"
                ));
            }
            Action::WaitOther(folder) => {
                let mut gone = false;
                for _ in 0..FINISH_WAIT_STEPS {
                    m.wait(FINISH_POLL);
                    let still_releasing = m.locked(|s| {
                        let seen = seen(m);
                        s.of(owner).filter(|c| c.folder == folder).map(|c| c.releasing_by_other(&seen))
                    })?;
                    match still_releasing {
                        None => {
                            gone = true;
                            break;
                        }
                        Some(true) => {}
                        Some(false) => break,
                    }
                }
                if gone {
                    m.say(&format!("{owner}'s test game had already ended and was released"));
                    m.say(&format!("  kept: {}", Path::new(&folder).join("kept").display()));
                    return Ok(());
                }
            }
            Action::Release(claim) => {
                let outcome = end_and_keep(m, &claim);
                match outcome {
                    Ok((ends, kept)) => {
                        m.locked(|s| remove_claim_from_state(s, &claim.owner, &claim.folder))?;
                        report_release(m, &claim, &ends, kept);
                        return Ok(());
                    }
                    Err(e) => {
                        let _ = m.locked(|s| {
                            if let Some(c) = s.claims.iter_mut().find(|c| c.owner == claim.owner && c.folder == claim.folder) {
                                c.releasing = None;
                            }
                        });
                        return Err(e);
                    }
                }
            }
        }
    }
}

/// Releases `owner`'s run-owned claim (called by [`play_within`]): ends its
/// game, keeps its logs, removes the rest of its folder, and only then takes
/// it out of the record.
pub fn release<M: Machine>(m: &M, owner: &str) -> Result<()> {
    let me = m.me();
    let claim = m
        .locked(|s| {
            let c = s.of_mut(owner)?;
            c.releasing = Some(me);
            Some(c.clone())
        })?
        .ok_or_else(|| format!("{owner} has no active test game"))?;
    let (ends, kept) = match end_and_keep(m, &claim) {
        Ok(res) => res,
        Err(e) => {
            let _ = m.locked(|s| {
                if let Some(c) = s.claims.iter_mut().find(|c| c.owner == claim.owner && c.folder == claim.folder) {
                    c.releasing = None;
                }
            });
            return Err(e);
        }
    };
    m.locked(|s| remove_claim_from_state(s, &claim.owner, &claim.folder))?;
    report_release(m, &claim, &ends, kept);
    Ok(())
}

/// Says which test games are active, whether an exclusive hold is active or
/// queued, which `eu4.exe` are no test game's, and what no claim refers to;
/// cleans up any ended claims or exclusive holds left behind first.
pub fn status<M: Machine>(m: &M) -> Result<()> {
    reap_stale(m, None)?;
    let state: State = m.locked(|s| s.clone())?;
    let seen = seen(m);
    let running_list = running_claims(m, &state);
    let draining_list = draining_claims(m, &state);
    m.say(&format!("{} test games active, {} of them running, {AT_ONCE} at most", state.claims.len(), running_list.len()));
    if let Some((head, queued)) = state.exclusive.split_first() {
        let draining: Vec<&str> = draining_list.iter().filter(|c| c.exclusive.as_deref() != Some(head.token.as_str())).map(|c| c.owner.as_str()).collect();
        if draining.is_empty() {
            m.say(&format!("exclusive: held by {}", head.describe()));
        } else {
            m.say(&format!("exclusive: draining for {} (waiting for {})", head.describe(), draining.join(", ")));
        }
        if !queued.is_empty() {
            m.say("exclusive queue:");
            for (idx, ex) in queued.iter().enumerate() {
                m.say(&format!("  #{} {}", idx + 1, ex.describe()));
            }
        }
    }
    let mut theirs = Vec::new();
    for c in &state.claims {
        let tag = if c.exclusive.as_deref().is_some_and(|tok| state.exclusive_position(tok).is_some()) { " [exclusive]" } else { "" };
        m.say(&format!("  {}{tag}", c.describe()));
        m.say(&format!("    folder: {}", c.folder));
        match game_of(m, c) {
            Some(id) => {
                m.say(&format!("    eu4.exe {id}, on {}", pipe_of(&c.owner)?));
                theirs.push(id);
            }
            None if !c.ready => m.say("    being set up"),
            None if c.starting.is_some_and(|p| m.alive(&p)) => m.say("    starting"),
            None if c.releasing_by_other(&seen) => m.say("    releasing"),
            None if c.finishing(&seen, false) => m.say("    ending"),
            None if c.maker.is_some_and(|p| m.alive(&p)) => {
                if let Some(head) = state.exclusive_head() {
                    if c.exclusive.as_deref() == Some(head.token.as_str()) {
                        m.say("    draining for exclusive hold");
                    } else {
                        m.say("    waiting for exclusive hold");
                    }
                } else {
                    m.say("    waiting for a place");
                }
            }
            None if c.runner.is_some_and(|p| m.alive(&p)) => m.say("    between runs"),
            None => m.say("    not running"),
        }
    }
    match m.games() {
        Ok(games) => {
            let others: Vec<String> = games.iter().filter(|g| !theirs.contains(g)).map(u32::to_string).collect();
            if !others.is_empty() {
                m.say(&format!("eu4.exe no test game's (the player's, or an older checkout's): {}", others.join(", ")));
            }
        }
        Err(e) => m.say(&format!("the eu4.exe that run cannot be told: {e}")),
    }
    m.leftovers(&state)?.iter().for_each(|line| m.say(line));
    Ok(())
}

/// The claim a run plays in, such as the scenario runner's: one the run
/// made, which it releases when it ends.
#[derive(Debug, PartialEq, Eq)]
pub struct Run {
    pub owner: String,
}

/// How often a run looks whether it is interrupted.
const RUN_LOOKS_EVERY: Duration = Duration::from_secs(1);

/// Claims a test game for a run of `owner`'s; one `owner` holds already is
/// another's, and refused.
pub fn claim_for_run<M: Machine>(m: &M, owner: &str, purpose: &str, game_dir: &Path, exclusive_token: Option<&str>) -> Result<Run> {
    if let Some(tok) = exclusive_token {
        verify_active_exclusive(m, tok)?;
    }
    let claim = create_claim(m, owner, purpose, game_dir, Some(m.me()), exclusive_token.map(str::to_string), false)?;
    m.say(&format!("claimed a test game for {}: {}", claim.owner, claim.folder));
    m.say(&format!("  ask it with eu4-harmony game --test-game {} ..., or with EU4_HARMONY_TEST_GAME={}", claim.owner, claim.owner));
    Ok(Run { owner: owner.into() })
}

/// Ends the run's test game, if it runs.
pub fn end_run_game<M: Machine>(m: &M, run: &Run) {
    if let Ok(claim) = held_by(m, &run.owner) {
        if let Some(id) = game_of(m, &claim) {
            let _ = m.end_game(id);
        }
    }
}

/// Plays `play` within `run`'s claim, while another thread ends the test
/// game once the run is `interrupted`, so that the step waiting on it ends;
/// then, whatever `play`
/// comes to, an error, a panic or `interrupted`, ends the test game and
/// releases the run's claim. An error comes back with the release's
/// own; a panic goes on once the claim is released.
pub fn play_within<M: Machine + Sync, T>(m: &M, run: &Run, interrupted: &(dyn Fn() -> bool + Sync), play: impl FnOnce() -> Result<T>) -> Result<T> {
    let done = AtomicBool::new(false);
    let played = std::thread::scope(|s| {
        s.spawn(|| {
            let mut ended = false;
            while !done.load(Ordering::SeqCst) {
                if interrupted() && !ended {
                    end_run_game(m, run);
                    ended = true;
                }
                m.wait(RUN_LOOKS_EVERY);
            }
        });
        let played = std::panic::catch_unwind(std::panic::AssertUnwindSafe(play));
        end_run_game(m, run);
        done.store(true, Ordering::SeqCst);
        played
    });
    let given = release(m, &run.owner);
    given_back(played, given, "releasing the test game")
}

/// What a run came to, `played`, with what releasing its claim or exclusive
/// hold came to, `given`: an error comes back with the release's own, and a
/// panic goes on.
fn given_back<T>(played: std::thread::Result<Result<T>>, given: Result<()>, releasing: &str) -> Result<T> {
    match (played, given) {
        (Err(panic), given) => {
            if let Err(e) = given {
                eprintln!("{e}");
            }
            std::panic::resume_unwind(panic)
        }
        (Ok(Err(e)), Err(not_given)) => Err(format!("{e}; {releasing}: {not_given}")),
        (Ok(_), Err(not_given)) => Err(not_given),
        (Ok(played), Ok(())) => played,
    }
}

#[cfg(test)]
mod tests {
    use super::super::recorded::*;
    use super::*;

    fn shared_launch(m: &Recorded, owner: &str, purpose: &str, starting: &Starting, given_up: &dyn Fn() -> bool) -> Result<f64> {
        launch(m, &Launch { owner, purpose, game_dir: game_dir(), starting, wait: Duration::from_secs(300), exclusive: LaunchExclusive::Shared }, given_up)
    }

    /// `launch` automatically claims before starting, follows with
    /// auto-release, refuses a second start while running, and `stop_and_release`
    /// marks released, ends the game, keeps logs and removes the claim.
    #[test]
    fn launch_claims_starts_and_stop_releases() {
        let m = Recorded::new(State::default());
        shared_launch(&m, "a", "a run", &Starting::default(), &|| false).unwrap();
        assert!(shared_launch(&m, "a", "a run", &Starting::default(), &|| false).unwrap_err().contains("runs already"));
        stop_and_release(&m, "a", None).unwrap();
        let folder = "C:\\claims\\a-1000".to_string();
        assert_eq!(
            m.did(),
            [
                Did::Wrote("a?".into()),
                Did::MakeFolder(folder.clone()),
                Did::Wrote("a".into()),
                Did::Prepare,
                Did::Start,
                Did::Follow(GAME.id, true),
                Did::MarkReleased,
                Did::End(GAME.id),
                Did::StopFollowing,
                Did::Keep(folder),
                Did::Wrote(String::new()),
            ]
        );
        assert!(m.said().contains("--test-game a"));
        assert!(m.state.lock().unwrap().claims.is_empty());
    }

    /// A folder that cannot be made leaves nothing claimed.
    #[test]
    fn a_folder_that_cannot_be_made_gives_the_test_game_back() {
        let mut m = Recorded::new(State::default());
        m.fail_folder = true;
        assert!(shared_launch(&m, "a", "", &Starting::default(), &|| false).unwrap_err().contains("the disk is full"));
        assert!(m.state.lock().unwrap().claims.is_empty());
        assert!(m.did().contains(&Did::RemoveFolder("C:\\claims\\a-1000".into())));
    }

    /// Failure during `prepare_start` discards the claim and folder without
    /// creating a `kept\` directory.
    #[test]
    fn prepare_failure_discards_claim_without_keeping() {
        let mut m = Recorded::new(State::default());
        m.fail_prepare = true;
        assert!(shared_launch(&m, "a", "", &Starting::default(), &|| false).unwrap_err().contains("missing core dll"));
        assert!(m.state.lock().unwrap().claims.is_empty());
        assert!(m.did().contains(&Did::RemoveFolder("C:\\claims\\a-1000".into())));
        assert!(!m.did().iter().any(|d| matches!(d, Did::Keep(_))));
    }

    /// No launch while the game folder's proxy is missing or cannot load a test
    /// game's core.
    #[test]
    fn a_missing_or_outdated_proxy_is_refused() {
        let mut m = Recorded::new(State::default());
        m.proxy = ProxyStatus::Missing;
        let err = shared_launch(&m, "a", "", &Starting::default(), &|| false).unwrap_err();
        assert!(err.contains("version.dll is not installed") && err.contains("cargo xtask install"), "{err}");
        m.proxy = ProxyStatus::Outdated;
        let err = shared_launch(&m, "a", "", &Starting::default(), &|| false).unwrap_err();
        assert!(err.contains("cannot load a test game's core") && err.contains("cargo xtask install"), "{err}");
        assert_eq!(m.did(), []);
    }

    /// A game that crashes before its main menu records its end, releases the
    /// claim automatically, keeps logs and reports the crash.
    #[test]
    fn a_crash_before_the_main_menu_auto_releases_and_tells_of_the_crash() {
        let mut m = Recorded::new(State::default());
        m.ends_before_menu = Some(0xc000_0005);
        let error = shared_launch(&m, "a", "a run", &Starting::default(), &|| false).unwrap_err();
        assert!(error.contains("before its main menu"));
        assert!(m.state.lock().unwrap().claims.is_empty());
        assert!(m.did().contains(&Did::RecordEnd(0xc000_0005)));
        assert!(m.did().contains(&Did::Keep("C:\\claims\\a-1000".into())));
        assert!(!m.did().iter().any(|d| matches!(d, Did::Follow(_, _))));
        let said = m.said();
        assert!(said.contains("eu4.exe 40 had ended by 10:00:00: an access violation (exit code 0xc0000005)"), "{said}");
        assert!(said.contains("the game crashed"), "{said}");
    }

    /// When a game exits on its own, `follow.exe`'s `auto_release` keeps logs
    /// and removes the claim, while leaving runner-owned claims untouched.
    #[test]
    fn auto_release_cleans_up_ended_game_claim_but_not_runner_claim() {
        let m = Recorded::new(State::default());
        shared_launch(&m, "a", "play", &Starting::default(), &|| false).unwrap();
        let folder = m.state.lock().unwrap().of("a").unwrap().folder.clone();
        // While the game still runs, auto_release does nothing.
        auto_release(&m, "a", Path::new(&folder)).unwrap();
        assert_eq!(m.state.lock().unwrap().claims.len(), 1);
        // Once the game exits, auto_release keeps logs and removes the claim.
        m.serving.lock().unwrap().clear();
        auto_release(&m, "a", Path::new(&folder)).unwrap();
        assert!(m.state.lock().unwrap().claims.is_empty());
        assert!(m.did().contains(&Did::Keep(folder)));

        // A runner-owned claim is never auto-released by a follower.
        let run = claim_for_run(&m, "b", "scenario", game_dir(), None).unwrap();
        let run_folder = m.state.lock().unwrap().of(&run.owner).unwrap().folder.clone();
        auto_release(&m, "b", Path::new(&run_folder)).unwrap();
        assert_eq!(m.state.lock().unwrap().claims.len(), 1);
    }

    /// Orphaned claims (whose game and follower are both dead) are reaped
    /// automatically by `status` and before a new `launch`.
    #[test]
    fn orphaned_claims_are_reaped_by_status_and_launch() {
        let mut stale = held("a");
        stale.runner = None;
        stale.game = Some(Process { id: 99, started: 9 });
        stale.follower = Some(Process { id: 98, started: 8 });
        let m = Recorded::new(state(vec![stale]));
        status(&m).unwrap();
        assert!(m.state.lock().unwrap().claims.is_empty());
        assert!(m.did().contains(&Did::Keep("C:\\claims\\a-1".into())));

        // A stale claim for the same owner does not block a fresh `launch`.
        let mut stale2 = held("a");
        stale2.runner = None;
        let m2 = Recorded::new(state(vec![stale2]));
        shared_launch(&m2, "a", "fresh", &Starting::default(), &|| false).unwrap();
        assert_eq!(m2.state.lock().unwrap().claims.len(), 1);
        assert_eq!(m2.state.lock().unwrap().of("a").unwrap().purpose, "fresh");
    }

    /// If a concurrent releaser died before finishing, `stop_and_release` takes
    /// over once it exits and completes the release.
    #[test]
    fn stop_waits_for_concurrent_releaser_and_takes_over_if_it_dies() {
        let mut releasing = held("a");
        releasing.runner = None;
        releasing.releasing = Some(FOLLOWER);
        let m = Recorded::new(state(vec![releasing]));
        m.alive_extra.lock().unwrap().push(FOLLOWER.id);
        m.end_while_waiting.lock().unwrap().push(FOLLOWER.id);
        stop_and_release(&m, "a", None).unwrap();
        assert!(m.did().contains(&Did::Waited));
        assert!(m.did().contains(&Did::Keep("C:\\claims\\a-1".into())));
        assert!(m.state.lock().unwrap().claims.is_empty());
    }

    /// If a previous game just exited and its follower is finishing release,
    /// a new `launch` for the same owner waits briefly and succeeds once done.
    #[test]
    fn launch_waits_for_finishing_follower_of_same_owner() {
        let mut ending = held("a");
        ending.runner = None;
        ending.follower = Some(FOLLOWER);
        let m = Recorded::new(state(vec![ending]));
        m.alive_extra.lock().unwrap().push(FOLLOWER.id);
        m.end_while_waiting.lock().unwrap().push(FOLLOWER.id);
        shared_launch(&m, "a", "again", &Starting::default(), &|| false).unwrap();
        assert!(m.did().contains(&Did::Waited));
        assert_eq!(m.state.lock().unwrap().of("a").unwrap().purpose, "again");
    }

    /// Only the claim's own game is ended, never another's.
    #[test]
    fn stopping_ends_only_the_claim_s_own_game() {
        let mut a = held("a");
        a.runner = None;
        let mut b = held("b");
        b.runner = None;
        let m = Recorded::new(state(vec![a, b]));
        m.serving.lock().unwrap().extend([(pipe_of("a").unwrap(), 1), (pipe_of("b").unwrap(), 2), (eu4_harmony_remote::PIPE.into(), 3)]);
        stop_and_release(&m, "a", None).unwrap();
        assert!(m.did().contains(&Did::End(1)) && !m.did().contains(&Did::End(2)) && !m.did().contains(&Did::End(3)));
        assert!(m.state.lock().unwrap().of("a").is_none() && m.state.lock().unwrap().of("b").is_some());
        stop_and_release(&m, "b", None).unwrap();
        assert!(m.did().contains(&Did::End(2)) && !m.did().contains(&Did::End(3)));
        assert!(m.state.lock().unwrap().claims.is_empty());
    }

    /// The record with four running games.
    fn four_running(ids: [u32; 4]) -> Recorded {
        let owners = ["h0", "h1", "h2", "h3"];
        let claims = owners
            .iter()
            .zip(ids)
            .map(|(o, id)| {
                let mut c = held(o);
                c.runner = None;
                c.game = Some(Process { id, started: 1 });
                c
            })
            .collect();
        let m = Recorded::new(state(claims));
        m.serving.lock().unwrap().extend(owners.iter().zip(ids).map(|(o, id)| (pipe_of(o).unwrap(), id)));
        m
    }

    /// While four other test games run, a start waits, saying for which,
    /// and starts once one of them ends; its place is given up after.
    #[test]
    fn a_start_waits_while_four_test_games_run() {
        let m = four_running([1, 2, 3, 4]);
        m.end_while_waiting.lock().unwrap().push(3);
        shared_launch(&m, "a", "wait", &Starting::default(), &|| false).unwrap();
        assert!(m.did().contains(&Did::Waited));
        assert!(m.said().contains("4 test games run already (h0, h1, h2, h3); waiting"), "{}", m.said());
        assert!(m.state.lock().unwrap().claims.iter().all(|c| c.starting.is_none()));
    }

    /// A launch that gives up waiting cleans up its folder and leaves nothing
    /// claimed.
    #[test]
    fn a_launch_that_gives_up_waiting_cleans_up_claim() {
        let m = four_running([1, 2, 3, 4]);
        let error = shared_launch(&m, "a", "wait", &Starting::default(), &|| true).unwrap_err();
        assert!(error.contains("given up waiting"), "{error}");
        assert!(!m.did().contains(&Did::Start));
        assert!(m.state.lock().unwrap().of("a").is_none());
        assert!(m.did().contains(&Did::RemoveFolder("C:\\claims\\a-1000".into())));
    }

    /// A game being started holds its place while the process starting it
    /// runs, and gives it up once that process has ended.
    #[test]
    fn a_game_being_started_holds_its_place_while_its_starter_runs() {
        let m = four_running([1, 2, 3, 4]);
        m.serving.lock().unwrap().retain(|(_, id)| *id != 4);
        m.alive_extra.lock().unwrap().push(99);
        {
            let mut state = m.state.lock().unwrap();
            let h3 = state.of_mut("h3").unwrap();
            h3.game = None;
            h3.starting = Some(Process { id: 99, started: 9 });
        }
        m.end_while_waiting.lock().unwrap().push(99);
        shared_launch(&m, "a", "wait", &Starting::default(), &|| false).unwrap();
        assert!(m.did().contains(&Did::Waited));
        assert!(m.did().contains(&Did::Prepare));
    }

    /// A run releases its claim whatever it came to, starts without
    /// auto-release so restarts stay within the run, and claims no test game
    /// already active.
    #[test]
    fn a_run_releases_its_claim_and_takes_none_held() {
        let m = Recorded::new(State::default());
        let run = claim_for_run(&m, "a", "scenarios", game_dir(), None).unwrap();
        let failed: Result<()> = play_within(&m, &run, &|| false, || {
            start_game(&m, "a", game_dir(), &Starting::default(), Duration::from_secs(300), &|| false)?;
            assert!(m.did().contains(&Did::Follow(GAME.id, false)));
            stop_game(&m, "a")?;
            assert!(m.state.lock().unwrap().of("a").is_some(), "stop_game keeps the run's claim");
            Err("a check failed".into())
        });
        assert_eq!(failed.unwrap_err(), "a check failed");
        assert!(m.state.lock().unwrap().claims.is_empty());

        let m = Recorded::new(state(vec![held("a")]));
        assert!(claim_for_run(&m, "a", "scenarios", game_dir(), None).unwrap_err().contains("holds a test game already"));
        assert_eq!(m.state.lock().unwrap().claims.len(), 1);
    }

    /// `--visible` and `--sound` independently control `-harmony_hidden` and
    /// `-harmony_mute` on a test game's start.
    #[test]
    fn visible_and_sound_independently_control_hidden_and_mute() {
        let cases = [(false, false, true, true), (true, false, false, true), (false, true, true, false), (true, true, false, false)];
        for (visible, sound, expected_hidden, expected_mute) in cases {
            let m = Recorded::new(State::default());
            shared_launch(&m, "a", "flags", &Starting { visible, sound, ..Default::default() }, &|| false).unwrap();
            let recorded = m.starts.lock().unwrap();
            assert_eq!(recorded.len(), 1);
            assert_eq!((recorded[0].hidden, recorded[0].mute), (expected_hidden, expected_mute), "visible={visible} sound={sound}");
        }
    }

    /// `game start --exclusive` drains running test games, keeps the exclusive
    /// hold alive across a vanilla restart window while `follow.exe` lives, and
    /// releases the hold when the game exits or is stopped.
    #[test]
    fn exclusive_game_launch_drains_survives_restart_and_releases_on_end() {
        let mut existing = held("h0");
        existing.runner = None;
        existing.game = Some(Process { id: 1, started: 1 });
        let m = Recorded::new(state(vec![existing]));
        m.serving.lock().unwrap().push((pipe_of("h0").unwrap(), 1));
        m.end_while_waiting.lock().unwrap().push(1);

        let req = Launch {
            owner: "bench",
            purpose: "single perf run",
            game_dir: game_dir(),
            starting: &Starting::default(),
            wait: Duration::from_secs(300),
            exclusive: LaunchExclusive::Game,
        };
        launch(&m, &req, &|| false).unwrap();
        assert!(m.did().contains(&Did::Waited));
        assert!(m.said().contains("waiting for 1 running test game(s) to end before exclusive hold begins: h0"), "{}", m.said());
        {
            let st = m.state.lock().unwrap();
            assert_eq!(st.exclusive.len(), 1);
            assert_eq!(st.exclusive[0].kind, ExclusiveKind::Game);
            assert_eq!(st.exclusive[0].owner, "bench");
            assert_eq!(st.of("bench").unwrap().exclusive.as_deref(), Some(st.exclusive[0].token.as_str()));
        }

        // Simulate the starter process having exited and the game restarting
        // (game temporarily absent while follower stays alive): exclusive hold
        // must remain active.
        let folder = m.state.lock().unwrap().of("bench").unwrap().folder.clone();
        m.state.lock().unwrap().exclusive[0].holder = Process { id: 999, started: 99 };
        m.serving.lock().unwrap().clear();
        reap_stale(&m, None).unwrap();
        assert_eq!(m.state.lock().unwrap().exclusive.len(), 1);

        // Once the follower auto-releases after the game genuinely exits, both
        // the claim and its game-bound exclusive hold are removed.
        auto_release(&m, "bench", Path::new(&folder)).unwrap();
        assert!(m.state.lock().unwrap().claims.is_empty());
        assert!(m.state.lock().unwrap().exclusive.is_empty());
    }

    /// Writer-preference: a queued or active exclusive hold blocks new shared
    /// starts even when fewer than `AT_ONCE` games run, until the exclusive
    /// hold finishes.
    #[test]
    fn shared_start_waits_for_active_or_queued_exclusive_hold() {
        let holder = Process { id: 77, started: 7 };
        let ex = Exclusive {
            token: "tok-ex".into(),
            owner: "perf".into(),
            purpose: "late-game bench".into(),
            since: "2026-12-25 10:00".into(),
            kind: ExclusiveKind::Scope,
            holder,
        };
        let m = Recorded::new(State { claims: Vec::new(), exclusive: vec![ex] });
        m.alive_extra.lock().unwrap().push(holder.id);
        m.end_while_waiting.lock().unwrap().push(holder.id);

        shared_launch(&m, "shared-a", "smoke", &Starting::default(), &|| false).unwrap();
        assert!(m.did().contains(&Did::Waited));
        assert!(m.said().contains("exclusive hold by perf (scope, since 2026-12-25 10:00: late-game bench) is active or queued"), "{}", m.said());
        assert!(m.state.lock().unwrap().exclusive.is_empty());
    }

    /// Multiple exclusive requests execute strictly in FIFO order.
    #[test]
    fn multiple_exclusive_holds_wait_in_fifo_order() {
        let ahead_holder = Process { id: 88, started: 8 };
        let ahead = Exclusive {
            token: "tok-1".into(),
            owner: "first".into(),
            purpose: "A".into(),
            since: "2026-12-25 10:00".into(),
            kind: ExclusiveKind::Scope,
            holder: ahead_holder,
        };
        let m = Recorded::new(State { claims: Vec::new(), exclusive: vec![ahead] });
        m.alive_extra.lock().unwrap().push(ahead_holder.id);
        m.end_while_waiting.lock().unwrap().push(ahead_holder.id);

        let scope = acquire_exclusive_scope(&m, "second", "B", None, &|| false).unwrap();
        assert!(m.did().contains(&Did::Waited));
        assert!(m.said().contains("waiting for exclusive hold ahead of it: first (scope, since 2026-12-25 10:00: A) (queue position 1)"), "{}", m.said());
        assert!(scope.owned);
        assert_eq!(m.state.lock().unwrap().exclusive.len(), 1);
        assert_eq!(m.state.lock().unwrap().exclusive[0].owner, "second");

        release_exclusive_scope(&m, &scope).unwrap();
        assert!(m.state.lock().unwrap().exclusive.is_empty());
    }

    /// An exclusive scope allows in-scope starts/stops, enforces a single
    /// running test game inside the scope, blocks external `game stop`,
    /// supports reentrant inner scopes without releasing the outer hold, and
    /// cleans up leftover test games on exit.
    #[test]
    fn exclusive_scope_enforces_single_game_reentrancy_stop_guard_and_cleanup() {
        let mut h0 = held("h0");
        h0.runner = None;
        h0.game = Some(Process { id: 1, started: 1 });
        let m = Recorded::new(state(vec![h0]));
        m.serving.lock().unwrap().push((pipe_of("h0").unwrap(), 1));
        m.end_while_waiting.lock().unwrap().push(1);

        let outer = acquire_exclusive_scope(&m, "bench", "A/B", None, &|| false).unwrap();
        assert!(outer.owned);
        assert!(m.did().contains(&Did::Waited));

        // First in-scope game starts immediately without waiting.
        let before_waits = m.did().iter().filter(|d| matches!(d, Did::Waited)).count();
        let req_a = Launch {
            owner: "bench",
            purpose: "baseline",
            game_dir: game_dir(),
            starting: &Starting::default(),
            wait: Duration::from_secs(300),
            exclusive: LaunchExclusive::InScope(&outer.token),
        };
        launch(&m, &req_a, &|| false).unwrap();
        assert_eq!(m.did().iter().filter(|d| matches!(d, Did::Waited)).count(), before_waits);

        // Starting a second concurrent game inside the same exclusive scope fails fast.
        let req_b = Launch {
            owner: "bench-2",
            purpose: "accidental second",
            game_dir: game_dir(),
            starting: &Starting::default(),
            wait: Duration::from_secs(300),
            exclusive: LaunchExclusive::InScope(&outer.token),
        };
        let err = launch(&m, &req_b, &|| false).unwrap_err();
        assert!(err.contains("already has a running test game (bench)"), "{err}");
        assert!(m.state.lock().unwrap().of("bench-2").is_none());

        // External `stop_and_release` (from a different holder process) is refused,
        // while an in-scope `stop_and_release` succeeds and preserves the outer scope.
        let other_scope_holder = Process { id: 777, started: 77 };
        m.alive_extra.lock().unwrap().push(other_scope_holder.id);
        m.state.lock().unwrap().exclusive[0].holder = other_scope_holder;
        let stop_err = stop_and_release(&m, "bench", None).unwrap_err();
        assert!(stop_err.contains("belongs to an active exclusive scope held by bench (process 777)"), "{stop_err}");
        stop_and_release(&m, "bench", Some(&outer.token)).unwrap();
        assert!(m.state.lock().unwrap().claims.is_empty());
        assert_eq!(m.state.lock().unwrap().exclusive.len(), 1, "stopping an in-scope game keeps the scope hold");

        // Reentrant inner scope reuses outer token, cleans up games started inside
        // the inner scope without dropping the outer hold.
        let inner = acquire_exclusive_scope(&m, "inner", "nested", Some(&outer.token), &|| false).unwrap();
        assert!(!inner.owned);
        assert_eq!(inner.token, outer.token);
        let req_inner = Launch {
            owner: "inner-game",
            purpose: "nested run",
            game_dir: game_dir(),
            starting: &Starting::default(),
            wait: Duration::from_secs(300),
            exclusive: LaunchExclusive::InScope(&inner.token),
        };
        launch(&m, &req_inner, &|| false).unwrap();
        release_exclusive_scope(&m, &inner).unwrap();
        assert!(m.state.lock().unwrap().of("inner-game").is_none(), "inner scope cleans up its own leftover game");
        assert_eq!(m.state.lock().unwrap().exclusive.len(), 1, "inner scope release keeps outer exclusive hold");

        // Outer scope leaves a leaked game running; releasing outer cleans it up and drops the hold.
        let req_leak = Launch {
            owner: "leaked",
            purpose: "forgot stop",
            game_dir: game_dir(),
            starting: &Starting::default(),
            wait: Duration::from_secs(300),
            exclusive: LaunchExclusive::InScope(&outer.token),
        };
        launch(&m, &req_leak, &|| false).unwrap();
        release_exclusive_scope(&m, &outer).unwrap();
        assert!(m.state.lock().unwrap().claims.is_empty());
        assert!(m.state.lock().unwrap().exclusive.is_empty());
    }

    /// Cancelled wait, prepare failure, and startup crash all withdraw a
    /// game-bound exclusive hold cleanly.
    #[test]
    fn failed_or_cancelled_exclusive_game_launch_withdraws_hold() {
        // 1. Cancelled while draining.
        let m = four_running([1, 2, 3, 4]);
        let req = Launch {
            owner: "ex",
            purpose: "perf",
            game_dir: game_dir(),
            starting: &Starting::default(),
            wait: Duration::from_secs(300),
            exclusive: LaunchExclusive::Game,
        };
        assert!(launch(&m, &req, &|| true).unwrap_err().contains("given up waiting"));
        assert!(m.state.lock().unwrap().exclusive.is_empty());
        assert!(m.state.lock().unwrap().of("ex").is_none());

        // 2. Prepare failure withdraws hold without keeping logs.
        let mut m2 = Recorded::new(State::default());
        m2.fail_prepare = true;
        assert!(launch(&m2, &req, &|| false).unwrap_err().contains("missing core dll"));
        assert!(m2.state.lock().unwrap().exclusive.is_empty());
        assert!(m2.state.lock().unwrap().claims.is_empty());

        // 3. Startup crash keeps logs and withdraws hold.
        let mut m3 = Recorded::new(State::default());
        m3.ends_before_menu = Some(0xc000_0005);
        assert!(launch(&m3, &req, &|| false).unwrap_err().contains("before its main menu"));
        assert!(m3.state.lock().unwrap().exclusive.is_empty());
        assert!(m3.state.lock().unwrap().claims.is_empty());
        assert!(m3.did().contains(&Did::Keep("C:\\claims\\ex-1000".into())));
    }

    /// `status` reports active/draining exclusive holds, queued holds, and
    /// reaps dead exclusive scopes automatically.
    #[test]
    fn status_reports_exclusive_holds_queue_and_reaps_dead_entries() {
        let mut h0 = held("h0");
        h0.runner = None;
        h0.game = Some(Process { id: 1, started: 1 });
        let live_a = Process { id: 60, started: 6 };
        let live_b = Process { id: 61, started: 6 };
        let dead = Process { id: 62, started: 6 };
        let m = Recorded::new(State {
            claims: vec![h0],
            exclusive: vec![
                Exclusive {
                    token: "t1".into(),
                    owner: "perf-a".into(),
                    purpose: "run 1".into(),
                    since: "2026-12-25 10:00".into(),
                    kind: ExclusiveKind::Scope,
                    holder: live_a,
                },
                Exclusive {
                    token: "t-dead".into(),
                    owner: "crashed".into(),
                    purpose: "dead".into(),
                    since: "2026-12-25 10:01".into(),
                    kind: ExclusiveKind::Scope,
                    holder: dead,
                },
                Exclusive {
                    token: "t2".into(),
                    owner: "perf-b".into(),
                    purpose: "run 2".into(),
                    since: "2026-12-25 10:02".into(),
                    kind: ExclusiveKind::Game,
                    holder: live_b,
                },
            ],
        });
        m.serving.lock().unwrap().push((pipe_of("h0").unwrap(), 1));
        m.alive_extra.lock().unwrap().extend([live_a.id, live_b.id]);

        status(&m).unwrap();
        let said = m.said();
        assert!(said.contains("cleaned up ended exclusive hold crashed"), "{said}");
        assert!(said.contains("exclusive: draining for perf-a (scope, since 2026-12-25 10:00: run 1) (waiting for h0)"), "{said}");
        assert!(said.contains("#1 perf-b (game, since 2026-12-25 10:02: run 2)"), "{said}");
        assert_eq!(m.state.lock().unwrap().exclusive.len(), 2);

        // A claim whose scope was reaped must no longer show the `[exclusive]` tag.
        let mut orphaned_scope_claim = held("stray");
        orphaned_scope_claim.runner = None;
        orphaned_scope_claim.game = Some(Process { id: 2, started: 2 });
        orphaned_scope_claim.exclusive = Some("t-dead".into());
        let m2 = Recorded::new(State { claims: vec![orphaned_scope_claim], exclusive: Vec::new() });
        m2.serving.lock().unwrap().push((pipe_of("stray").unwrap(), 2));
        status(&m2).unwrap();
        assert!(!m2.said().contains("[exclusive]"), "{}", m2.said());
    }

    /// Exclusive draining waits for shared claims whose `follow.exe` is still
    /// watching a vanilla restart window (game temporarily absent) or whose
    /// release is in progress, and an in-scope launch waits for a finishing
    /// sibling claim instead of failing as a concurrent game.
    #[test]
    fn exclusive_drains_restarting_followers_and_waits_for_finishing_sibling() {
        // 1. Shared claim in vanilla restart window (game absent, follower alive)
        // must finish draining before `acquire_exclusive_scope` proceeds.
        let mut restarting = held("shared-restart");
        restarting.runner = None;
        restarting.follower = Some(FOLLOWER);
        let m = Recorded::new(state(vec![restarting]));
        m.alive_extra.lock().unwrap().push(FOLLOWER.id);
        m.end_while_waiting.lock().unwrap().push(FOLLOWER.id);

        let scope = acquire_exclusive_scope(&m, "bench", "perf", None, &|| false).unwrap();
        assert!(m.did().contains(&Did::Waited));
        assert!(m.said().contains("waiting for 1 running test game(s) to end before exclusive hold begins: shared-restart"), "{}", m.said());

        // 2. Inside the scope, a previous sibling game whose process exited and
        // whose `follow.exe` is still finishing waits rather than failing fast.
        let mut finishing = held("prev");
        finishing.runner = None;
        finishing.follower = Some(FOLLOWER);
        finishing.exclusive = Some(scope.token.clone());
        m.state.lock().unwrap().claims.push(finishing);
        m.alive_extra.lock().unwrap().push(FOLLOWER.id);
        m.end_while_waiting.lock().unwrap().push(FOLLOWER.id);

        let req = Launch {
            owner: "next",
            purpose: "round 2",
            game_dir: game_dir(),
            starting: &Starting::default(),
            wait: Duration::from_secs(300),
            exclusive: LaunchExclusive::InScope(&scope.token),
        };
        launch(&m, &req, &|| false).unwrap();
        assert!(m.state.lock().unwrap().of("next").is_some());
        release_exclusive_scope(&m, &scope).unwrap();
        assert!(m.state.lock().unwrap().claims.is_empty());
        assert!(m.state.lock().unwrap().exclusive.is_empty());
    }

    /// Reentrant inner scope preserves pre-existing outer claims (`pre_existing_folders`)
    /// and `stop_and_release_matching` never stops a newly created external claim
    /// that happens to reuse the same owner name after the scope claim exited.
    #[test]
    fn reentrant_scope_preserves_outer_claims_and_matching_release_avoids_name_toctou() {
        let m = Recorded::new(State::default());
        let outer = acquire_exclusive_scope(&m, "outer", "A/B", None, &|| false).unwrap();
        // Outer creates a runner-held claim (between launches, no running game).
        let outer_run = claim_for_run(&m, "outer-run", "outer step", game_dir(), Some(&outer.token)).unwrap();
        assert_eq!(outer_run.owner, "outer-run");

        // Inner reentrant scope sees `outer-run` in `pre_existing_folders`,
        // launches its own game and leaves it running; inner release cleans up
        // only `inner-game`, preserving both `outer-run` and the outer hold.
        let inner = acquire_exclusive_scope(&m, "inner", "nested", Some(&outer.token), &|| false).unwrap();
        assert!(!inner.owned);
        assert_eq!(inner.pre_existing_folders.len(), 1);
        let req_inner = Launch {
            owner: "inner-game",
            purpose: "nested",
            game_dir: game_dir(),
            starting: &Starting::default(),
            wait: Duration::from_secs(300),
            exclusive: LaunchExclusive::InScope(&inner.token),
        };
        launch(&m, &req_inner, &|| false).unwrap();
        release_exclusive_scope(&m, &inner).unwrap();
        assert!(m.state.lock().unwrap().of("inner-game").is_none());
        assert!(m.state.lock().unwrap().of("outer-run").is_some(), "inner release must not stop pre-existing outer claim");
        assert_eq!(m.state.lock().unwrap().exclusive.len(), 1);

        // Simulate TOCTOU: `outer-run` was replaced by an external shared claim
        // with the same owner name but different folder and `exclusive: None`.
        let old_folder = m.state.lock().unwrap().of("outer-run").unwrap().folder.clone();
        {
            let mut st = m.state.lock().unwrap();
            let c = st.of_mut("outer-run").unwrap();
            c.folder = "C:\\claims\\outer-run-external".into();
            c.exclusive = None;
            c.runner = None;
            c.game = Some(Process { id: 55, started: 5 });
        }
        m.serving.lock().unwrap().push((pipe_of("outer-run").unwrap(), 55));
        let err = stop_and_release_matching(&m, "outer-run", Some(&old_folder), Some(&outer.token)).unwrap_err();
        assert!(err.contains("has no active test game"), "{err}");
        assert!(m.state.lock().unwrap().of("outer-run").is_some(), "external replacement claim must stay untouched");

        release_exclusive_scope(&m, &outer).unwrap();
        assert!(m.state.lock().unwrap().exclusive.is_empty());
        assert!(m.state.lock().unwrap().of("outer-run").is_some());
    }

    /// Covers stopping a game-bound exclusive hold, reaping an orphaned
    /// game-bound exclusive hold, cancelling a waiting scope, stopping a claim
    /// after its scope holder dies, `within_exclusive_scope` cleanup on error
    /// and panic, mixed FIFO ordering (`Game` then `Scope`), and refusing to
    /// stop a claim still being set up (`!ready`).
    #[test]
    fn exclusive_lifecycle_edge_cases_cleanup_and_guards() {
        // 1. Explicit `stop_and_release` on `LaunchExclusive::Game` drops hold.
        let m = Recorded::new(State::default());
        let req = Launch {
            owner: "ex-game",
            purpose: "bench",
            game_dir: game_dir(),
            starting: &Starting::default(),
            wait: Duration::from_secs(300),
            exclusive: LaunchExclusive::Game,
        };
        launch(&m, &req, &|| false).unwrap();
        assert_eq!(m.state.lock().unwrap().exclusive.len(), 1);
        stop_and_release(&m, "ex-game", None).unwrap();
        assert!(m.state.lock().unwrap().claims.is_empty());
        assert!(m.state.lock().unwrap().exclusive.is_empty());

        // 2. Orphaned `ExclusiveKind::Game` claim is reaped together with its hold.
        let mut orphan = held("orphan-ex");
        orphan.runner = None;
        orphan.game = Some(Process { id: 91, started: 9 });
        orphan.follower = Some(Process { id: 92, started: 9 });
        orphan.exclusive = Some("tok-orphan".into());
        let ex_orphan = Exclusive {
            token: "tok-orphan".into(),
            owner: "orphan-ex".into(),
            purpose: "".into(),
            since: "2026-12-25 10:00".into(),
            kind: ExclusiveKind::Game,
            holder: Process { id: 93, started: 9 },
        };
        let m_orphan = Recorded::new(State { claims: vec![orphan], exclusive: vec![ex_orphan] });
        reap_stale(&m_orphan, None).unwrap();
        assert!(m_orphan.state.lock().unwrap().claims.is_empty());
        assert!(m_orphan.state.lock().unwrap().exclusive.is_empty());

        // 3. `acquire_exclusive_scope` cancelled while waiting withdraws its entry.
        let m_cancel = four_running([1, 2, 3, 4]);
        let wait_count = std::cell::Cell::new(0usize);
        let cancel_after_one = || {
            let n = wait_count.get();
            wait_count.set(n + 1);
            n >= 2
        };
        let err = acquire_exclusive_scope(&m_cancel, "cancel-me", "bench", None, &cancel_after_one).unwrap_err();
        assert!(err.contains("given up waiting for exclusive hold"), "{err}");
        assert!(m_cancel.state.lock().unwrap().exclusive.is_empty());

        // 4. After a scope holder dies, external `stop_and_release` can stop its leftover game.
        let mut leftover = held("after-crash");
        leftover.runner = None;
        leftover.game = Some(Process { id: 44, started: 4 });
        leftover.exclusive = Some("tok-dead-scope".into());
        let dead_scope = Exclusive {
            token: "tok-dead-scope".into(),
            owner: "dead-holder".into(),
            purpose: "".into(),
            since: "2026-12-25 10:00".into(),
            kind: ExclusiveKind::Scope,
            holder: Process { id: 999, started: 99 },
        };
        let m_dead = Recorded::new(State { claims: vec![leftover], exclusive: vec![dead_scope] });
        m_dead.serving.lock().unwrap().push((pipe_of("after-crash").unwrap(), 44));
        stop_and_release(&m_dead, "after-crash", None).unwrap();
        assert!(m_dead.state.lock().unwrap().claims.is_empty());
        assert!(m_dead.state.lock().unwrap().exclusive.is_empty());

        // 5. `within_exclusive_scope` cleans up leftover games and releases hold on Err and panic.
        let m_err = Recorded::new(State::default());
        let res: Result<()> = within_exclusive_scope(&m_err, "scope-err", "test", None, &|| false, |scope| {
            launch(
                &m_err,
                &Launch {
                    owner: "in-err",
                    purpose: "run",
                    game_dir: game_dir(),
                    starting: &Starting::default(),
                    wait: Duration::from_secs(300),
                    exclusive: LaunchExclusive::InScope(&scope.token),
                },
                &|| false,
            )?;
            Err("script failed".into())
        });
        assert_eq!(res.unwrap_err(), "script failed");
        assert!(m_err.state.lock().unwrap().claims.is_empty());
        assert!(m_err.state.lock().unwrap().exclusive.is_empty());

        let m_panic = Recorded::new(State::default());
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _: Result<()> = within_exclusive_scope(&m_panic, "scope-panic", "test", None, &|| false, |scope| {
                launch(
                    &m_panic,
                    &Launch {
                        owner: "in-panic",
                        purpose: "run",
                        game_dir: game_dir(),
                        starting: &Starting::default(),
                        wait: Duration::from_secs(300),
                        exclusive: LaunchExclusive::InScope(&scope.token),
                    },
                    &|| false,
                )?;
                panic!("boom");
            });
        }));
        assert!(panicked.is_err());
        assert!(m_panic.state.lock().unwrap().claims.is_empty());
        assert!(m_panic.state.lock().unwrap().exclusive.is_empty());

        // 6. Mixed FIFO queue (`Game` #1 then `Scope` #2) blocks shared start until both finish.
        let g_holder = Process { id: 70, started: 7 };
        let s_holder = Process { id: 71, started: 7 };
        let m_fifo = Recorded::new(State {
            claims: Vec::new(),
            exclusive: vec![
                Exclusive { token: "t-g".into(), owner: "g1".into(), purpose: "game".into(), since: "".into(), kind: ExclusiveKind::Game, holder: g_holder },
                Exclusive { token: "t-s".into(), owner: "s2".into(), purpose: "scope".into(), since: "".into(), kind: ExclusiveKind::Scope, holder: s_holder },
            ],
        });
        m_fifo.alive_extra.lock().unwrap().extend([g_holder.id, s_holder.id]);
        m_fifo.end_while_waiting.lock().unwrap().extend([g_holder.id, s_holder.id]);
        shared_launch(&m_fifo, "shared-after", "smoke", &Starting::default(), &|| false).unwrap();
        assert_eq!(m_fifo.did().iter().filter(|d| matches!(d, Did::Waited)).count(), 2);
        assert!(m_fifo.state.lock().unwrap().exclusive.is_empty());

        // 7. `stop_and_release` refuses a claim still being set up (`!ready`) by another live process.
        let mut making = held("making");
        making.ready = false;
        making.runner = None;
        making.maker = Some(Process { id: 81, started: 8 });
        let m_making = Recorded::new(state(vec![making]));
        m_making.alive_extra.lock().unwrap().push(81);
        let err = stop_and_release(&m_making, "making", None).unwrap_err();
        assert!(err.contains("is being set up by process 81"), "{err}");
    }
}
