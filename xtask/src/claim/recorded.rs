//! A computer for the claim's tests, scripted and recorded: what the claim
//! did to it, in order, with a clock that moves only when the claim waits.
//! The claim's course and the scenario runner's game are tested over it.
use super::course::Starting;
use super::machine::{Kept, Machine, ProxyStatus};
use super::record::{Claim, GameEnd, Process, State};
use crate::Result;
use eu4_harmony_client::start::{Ended, Failed, Start};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

/// What the claim did to the computer, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Did {
    /// The record written: each claim's owner, `?` after one not ready.
    Wrote(String),
    MakeFolder(String),
    RemoveFolder(String),
    Prepare,
    Start,
    Follow(u32, bool),
    MarkReleased,
    StopFollowing,
    End(u32),
    /// A game's end recorded by its start: its exit code.
    RecordEnd(u32),
    Keep(String),
    Waited,
}

pub(crate) const ME: Process = Process { id: 10, started: 1 };
pub(crate) const GAME: Process = Process { id: 40, started: 4 };
pub(crate) const FOLLOWER: Process = Process { id: 50, started: 5 };
pub(crate) const GAME_DIR: &str = "E:\\game";

/// The computer, scripted and recorded: its clock moves only when the
/// claim waits, the games serving pipes are those in `serving`.
pub(crate) struct Recorded {
    pub(crate) state: Mutex<State>,
    pub(crate) did: Mutex<Vec<Did>>,
    pub(crate) now: Mutex<u64>,
    pub(crate) serving: Mutex<Vec<(String, u32)>>,
    /// Extra non-game process ids treated as alive (starters, runners,
    /// followers, releasers).
    pub(crate) alive_extra: Mutex<Vec<u32>>,
    pub(crate) proxy: ProxyStatus,
    pub(crate) fail_folder: bool,
    pub(crate) fail_prepare: bool,
    pub(crate) said: Mutex<Vec<String>>,
    /// How the claim's games ended, as its record has it.
    pub(crate) ended: Mutex<Vec<GameEnd>>,
    /// The exit code a started game ends with before its main menu.
    pub(crate) ends_before_menu: Option<u32>,
    /// Start failure without an ended game process (for example Steam closed).
    pub(crate) fail_start: Option<String>,
    /// The games (or extra processes) that end while the claim waits, one a wait.
    pub(crate) end_while_waiting: Mutex<Vec<u32>>,
    /// The `Start` options passed to each `start_game` call, in order.
    pub(crate) starts: Mutex<Vec<Start>>,
    /// The `Starting` options passed to each `prepare_start` call, in order.
    pub(crate) prepared: Mutex<Vec<Starting>>,
}

impl Recorded {
    pub(crate) fn new(state: State) -> Self {
        Self {
            state: Mutex::new(state),
            did: Mutex::new(Vec::new()),
            now: Mutex::new(1000),
            serving: Mutex::new(Vec::new()),
            alive_extra: Mutex::new(Vec::new()),
            proxy: ProxyStatus::Ready,
            fail_folder: false,
            fail_prepare: false,
            said: Mutex::new(Vec::new()),
            ended: Mutex::new(Vec::new()),
            ends_before_menu: None,
            fail_start: None,
            end_while_waiting: Mutex::new(Vec::new()),
            starts: Mutex::new(Vec::new()),
            prepared: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn did(&self) -> Vec<Did> {
        self.did.lock().unwrap().clone()
    }

    pub(crate) fn push(&self, did: Did) {
        self.did.lock().unwrap().push(did);
    }

    pub(crate) fn said(&self) -> String {
        self.said.lock().unwrap().join("\n")
    }
}

pub(crate) fn described(state: &State) -> String {
    state.claims.iter().map(|c| format!("{}{}", c.owner, if c.ready { "" } else { "?" })).collect::<Vec<_>>().join(",")
}

impl Machine for Recorded {
    type Started = Process;

    fn locked<T>(&self, action: impl FnOnce(&mut State) -> T) -> Result<T> {
        let mut state = self.state.lock().unwrap();
        let before = described(&state);
        let value = action(&mut state);
        let after = described(&state);
        if after != before {
            self.push(Did::Wrote(after));
        }
        Ok(value)
    }
    fn claims(&self) -> Result<PathBuf> {
        Ok(PathBuf::from("C:\\claims"))
    }
    fn stamps(&self) -> (String, String) {
        ("2026-11-08 10:00".into(), format!("{}", *self.now.lock().unwrap()))
    }
    fn wait(&self, time: Duration) {
        *self.now.lock().unwrap() += time.as_secs();
        self.push(Did::Waited);
        let mut ending = self.end_while_waiting.lock().unwrap();
        if !ending.is_empty() {
            let id = ending.remove(0);
            self.serving.lock().unwrap().retain(|(_, g)| *g != id);
            self.alive_extra.lock().unwrap().retain(|g| *g != id);
        }
    }
    fn me(&self) -> Process {
        ME
    }
    fn alive(&self, p: &Process) -> bool {
        *p == ME || self.serving.lock().unwrap().iter().any(|(_, id)| *id == p.id) || self.alive_extra.lock().unwrap().contains(&p.id)
    }
    fn games(&self) -> Result<Vec<u32>> {
        Ok(self.serving.lock().unwrap().iter().map(|(_, id)| *id).collect())
    }
    fn serving(&self, name: &str) -> Option<u32> {
        self.serving.lock().unwrap().iter().find(|(pipe, _)| pipe == name).map(|(_, id)| *id)
    }
    fn end_game(&self, id: u32) -> Result<()> {
        self.serving.lock().unwrap().retain(|(_, g)| *g != id);
        self.push(Did::End(id));
        Ok(())
    }
    fn proxy_status(&self, _: &Path) -> ProxyStatus {
        self.proxy
    }
    fn make_folder(&self, folder: &Path) -> Result<()> {
        self.push(Did::MakeFolder(folder.display().to_string()));
        if self.fail_folder {
            return Err("the disk is full".into());
        }
        Ok(())
    }
    fn prepare_start(&self, folder: &Path, _: &Path, starting: &Starting) -> Result<PathBuf> {
        self.push(Did::Prepare);
        self.prepared.lock().unwrap().push(starting.clone());
        if self.fail_prepare {
            return Err("missing core dll".into());
        }
        Ok(folder.join("core").join("eu4_harmony_core.dll"))
    }
    fn start_game(&self, _: &Path, _: &Path, start: &Start, _: Duration) -> std::result::Result<(Process, f64), Failed> {
        self.push(Did::Start);
        self.starts.lock().unwrap().push(start.clone());
        if let Some(message) = &self.fail_start {
            return Err(Failed { message: message.clone(), ended: None });
        }
        if let Some(code) = self.ends_before_menu {
            let ended = Ended { id: GAME.id, started: GAME.started, code };
            return Err(Failed { message: format!("the game ended (exit code {code}) before its main menu"), ended: Some(ended) });
        }
        self.serving.lock().unwrap().push((start.pipe()?, GAME.id));
        Ok((GAME, 30.0))
    }
    fn follow(&self, _: &Path, _: &str, started: Process, _: &str, auto_release: bool) -> Result<Option<Process>> {
        self.push(Did::Follow(started.id, auto_release));
        self.alive_extra.lock().unwrap().push(FOLLOWER.id);
        Ok(Some(FOLLOWER))
    }
    fn mark_released(&self, _: &Path) {
        self.push(Did::MarkReleased);
    }
    fn stop_following(&self, _: &Path) {
        self.alive_extra.lock().unwrap().retain(|id| *id != FOLLOWER.id);
        self.push(Did::StopFollowing);
    }
    fn ends(&self, _: &Path) -> Vec<GameEnd> {
        self.ended.lock().unwrap().clone()
    }
    fn record_end(&self, _: &Path, game: Process, code: u32) {
        self.push(Did::RecordEnd(code));
        self.ended.lock().unwrap().push(GameEnd { game, seen: "10:00:00".into(), code });
    }
    fn keep_and_remove(&self, folder: &Path) -> Result<Kept> {
        self.push(Did::Keep(folder.display().to_string()));
        Ok(Kept { any: !self.ended.lock().unwrap().is_empty(), crashed: false })
    }
    fn remove_folder(&self, folder: &Path) -> Result<()> {
        self.push(Did::RemoveFolder(folder.display().to_string()));
        Ok(())
    }
    fn leftovers(&self, _: &State) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
    fn say(&self, line: &str) {
        self.said.lock().unwrap().push(line.to_string());
    }
}

pub(crate) fn held(owner: &str) -> Claim {
    Claim {
        owner: owner.into(),
        purpose: "a run".into(),
        checkout: String::new(),
        since: "2026-11-08 09:00".into(),
        folder: format!("C:\\claims\\{owner}-1"),
        maker: None,
        ready: true,
        game: None,
        starting: None,
        runner: Some(ME),
        follower: None,
        releasing: None,
        exclusive: None,
    }
}

pub(crate) fn game_dir() -> &'static Path {
    Path::new(GAME_DIR)
}

/// The record with `claims` and no queue.
pub(crate) fn state(claims: Vec<Claim>) -> State {
    State { claims, exclusive: Vec::new() }
}
