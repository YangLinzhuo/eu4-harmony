//! The claims of test games, as data, and what a claim finds when it looks at
//! them: the decisions, without the files, the mutex or the clock
//! (docs/dev-tools.md#test-games).
//!
//! The record is `claims.json`: each active claim, with its test game's folder,
//! plus an optional FIFO `exclusive` queue for exclusive holds. A standalone
//! test game's claim lives for that game's run (created by `game start` and
//! released automatically when the game ends or by `game stop`); a multi-launch
//! run such as `scenario` keeps its claim while its runner process lives. At
//! most [`AT_ONCE`] shared test games run at once, while an active or queued
//! exclusive hold drains running test games and blocks new shared starts until
//! it finishes.
use serde_json::{json, Value};

/// How many test games run at once at most, counting those being started:
/// a game in 1820 takes 4.2 GB of memory and 1.3 GB of the graphics card's.
pub const AT_ONCE: usize = 4;

/// A process, by its id and when it started: a later process given the same
/// id is not it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Process {
    pub id: u32,
    /// When it started, as Windows counts it.
    pub started: u64,
}

impl Process {
    fn from_json(value: &Value) -> Option<Self> {
        Some(Self { id: u32::try_from(value["id"].as_u64()?).ok()?, started: value["started"].as_u64()? })
    }

    fn to_json(self) -> Value {
        json!({ "id": self.id, "started": self.started })
    }
}

/// How one of a test game's games ended, as the process that followed it
/// saw: when it saw it had ended, and the game's exit code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameEnd {
    pub game: Process,
    /// The local time, `HH:MM:SS`.
    pub seen: String,
    pub code: u32,
}

impl GameEnd {
    /// What the exit code says, and whether it is a crash: the game exits
    /// with 0 when it quits, these commands end it with 1, the framework
    /// after a fatal error, and the proxy when the core it was told to load
    /// does not, with 3; Windows ends a process that faults with the fault's
    /// code, which a fault that bypasses the game's crash handler leaves no
    /// crash folder for.
    pub fn meaning(&self) -> (&'static str, bool) {
        match self.code {
            0 => ("it quit, or restarted", false),
            1 => ("ended by game stop, a release or a run", false),
            3 => ("the framework ended it after a fatal error, which core.log names, or its core did not load (proxy.log)", true),
            0xc000_0005 => ("an access violation", true),
            0xc000_0374 => ("heap corruption", true),
            0xc000_0409 => ("a fast fail: a failed check, or a stack buffer overrun", true),
            0xc000_00fd => ("a stack overflow", true),
            _ => ("an exit code these commands do not know", true),
        }
    }

    pub fn crashed(&self) -> bool {
        self.meaning().1
    }

    /// `eu4.exe 1234 had ended by 03:12:41: heap corruption (exit code
    /// 0xc0000374)`.
    pub fn describe(&self) -> String {
        format!("eu4.exe {} had ended by {}: {} (exit code 0x{:x})", self.game.id, self.seen, self.meaning().0, self.code)
    }

    /// Its line in the test game's record of its games' ends: the process's
    /// id and start, when it was seen ended, and the exit code.
    pub fn to_line(&self) -> String {
        format!("{}\t{}\t{}\t0x{:x}", self.game.id, self.game.started, self.seen, self.code)
    }

    pub fn from_line(line: &str) -> Option<Self> {
        let mut fields = line.split('\t');
        let id = fields.next()?.parse().ok()?;
        let started = fields.next()?.parse().ok()?;
        let seen = fields.next()?.to_string();
        let code = u32::from_str_radix(fields.next()?.trim().trim_start_matches("0x"), 16).ok()?;
        Some(Self { game: Process { id, started }, seen, code })
    }
}

/// What a look knows of the computer besides the record.
pub struct Seen<'a> {
    /// The process that looks.
    pub me: Process,
    /// Whether a process recorded runs still.
    pub alive: Box<dyn Fn(&Process) -> bool + 'a>,
}

/// How an exclusive hold stays alive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExclusiveKind {
    /// Bound to one standalone test game's claim (`game start --exclusive`).
    Game,
    /// Bound to a scope holder process (`game exclusive` or `scenario`).
    Scope,
}

impl ExclusiveKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Game => "game",
            Self::Scope => "scope",
        }
    }

    fn from_str(text: &str) -> Option<Self> {
        match text {
            "game" => Some(Self::Game),
            "scope" => Some(Self::Scope),
            _ => None,
        }
    }
}

/// One exclusive hold in the FIFO queue (`claims.json`'s `exclusive`).
///
/// The front entry is the active exclusive hold: once no test games outside its
/// `token` are running or starting, it holds the computer exclusively. Later
/// entries wait behind it in FIFO order, and shared starts wait while the queue
/// is non-empty (writer-preference).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exclusive {
    pub token: String,
    pub owner: String,
    pub purpose: String,
    /// When the hold was requested, `yyyy-MM-dd HH:mm`.
    pub since: String,
    pub kind: ExclusiveKind,
    /// Process that created or owns the hold (`game exclusive` / `scenario` for
    /// [`ExclusiveKind::Scope`], or the `game start` starter process while
    /// waiting/starting for [`ExclusiveKind::Game`]).
    pub holder: Process,
}

impl Exclusive {
    pub fn from_json(value: &Value) -> Option<Self> {
        let text = |key: &str| value[key].as_str().map(String::from);
        Some(Self {
            token: text("token")?,
            owner: text("owner")?,
            purpose: text("purpose").unwrap_or_default(),
            since: text("since").unwrap_or_default(),
            kind: ExclusiveKind::from_str(value["kind"].as_str()?)?,
            holder: Process::from_json(&value["holder"])?,
        })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "token": self.token,
            "owner": self.owner,
            "purpose": self.purpose,
            "since": self.since,
            "kind": self.kind.as_str(),
            "holder": self.holder.to_json(),
        })
    }

    /// Whether this exclusive hold is still kept alive by its holder process
    /// (or, for a game-bound hold, by its active claim).
    pub fn alive(&self, seen: &Seen, has_claim: bool) -> bool {
        let holder_alive = self.holder == seen.me || (seen.alive)(&self.holder);
        match self.kind {
            ExclusiveKind::Scope => holder_alive,
            ExclusiveKind::Game => holder_alive || has_claim,
        }
    }

    /// Who holds or queued this exclusive hold and for what, in a line.
    pub fn describe(&self) -> String {
        let kind = self.kind.as_str();
        if self.purpose.is_empty() {
            format!("{} ({kind}, since {})", self.owner, self.since)
        } else {
            format!("{} ({kind}, since {}: {})", self.owner, self.since, self.purpose)
        }
    }
}

/// One claim of a test game.
#[derive(Clone, Debug, PartialEq)]
pub struct Claim {
    pub owner: String,
    pub purpose: String,
    pub checkout: String,
    /// When it was claimed, `yyyy-MM-dd HH:mm`.
    pub since: String,
    /// The claim's folder, with the test game's user folder and core.
    pub folder: String,
    /// The process making the claim's folder while it is not `ready`: a
    /// claim whose process ended before then is made again.
    pub maker: Option<Process>,
    pub ready: bool,
    /// The test game's process, once it is started.
    pub game: Option<Process>,
    /// The process starting the test game, while it does: the start holds
    /// one of the [`AT_ONCE`] places from before its game runs, and gives it
    /// up if its process ends.
    pub starting: Option<Process>,
    /// The runner process holding this claim across starts/restarts (such as
    /// `cargo xtask scenario` or `cargo xtask saves generate`). `None` means
    /// the claim is bound directly to one test game's lifetime and is released
    /// automatically when that game ends.
    pub runner: Option<Process>,
    /// The claim's detached `follow.exe` process while it monitors the game
    /// (including checking for a vanilla restart or auto-releasing).
    pub follower: Option<Process>,
    /// The process currently releasing this claim (copying logs to `kept\`
    /// and removing private runtime files), preventing concurrent release.
    pub releasing: Option<Process>,
    /// Exclusive hold token this test game belongs to, if any.
    pub exclusive: Option<String>,
}

impl Claim {
    pub fn from_json(value: &Value) -> Option<Self> {
        let text = |key: &str| value[key].as_str().map(String::from);
        Some(Self {
            owner: text("owner")?,
            purpose: text("purpose").unwrap_or_default(),
            checkout: text("checkout").unwrap_or_default(),
            since: text("since").unwrap_or_default(),
            folder: text("folder")?,
            maker: Process::from_json(&value["maker"]),
            ready: value["ready"].as_bool().unwrap_or(false),
            game: Process::from_json(&value["game"]),
            starting: Process::from_json(&value["starting"]),
            runner: Process::from_json(&value["runner"]),
            follower: Process::from_json(&value["follower"]),
            releasing: Process::from_json(&value["releasing"]),
            exclusive: text("exclusive"),
        })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "owner": self.owner,
            "purpose": self.purpose,
            "checkout": self.checkout,
            "since": self.since,
            "folder": self.folder,
            "maker": self.maker.map(Process::to_json),
            "ready": self.ready,
            "game": self.game.map(Process::to_json),
            "starting": self.starting.map(Process::to_json),
            "runner": self.runner.map(Process::to_json),
            "follower": self.follower.map(Process::to_json),
            "releasing": self.releasing.map(Process::to_json),
            "exclusive": self.exclusive,
        })
    }

    /// A claim cut short while its folder was made: its process has ended.
    pub fn cut_short(&self, seen: &Seen) -> bool {
        !self.ready && self.maker.is_none_or(|p| p != seen.me && !(seen.alive)(&p))
    }

    /// Whether no live process (maker, starter, runner, follower, releaser or
    /// the game itself) keeps this ready claim alive anymore.
    pub fn orphaned(&self, seen: &Seen, game_running: bool) -> bool {
        if !self.ready || game_running {
            return false;
        }
        let live = |p: Option<Process>| p.is_some_and(|p| p == seen.me || (seen.alive)(&p));
        !live(self.maker) && !live(self.starting) && !live(self.runner) && !live(self.follower) && !live(self.releasing)
    }

    /// Whether another live process is currently releasing this claim.
    pub fn releasing_by_other(&self, seen: &Seen) -> bool {
        self.releasing.is_some_and(|p| p != seen.me && (seen.alive)(&p))
    }

    /// Whether this ready claim's game has ended and another process
    /// (`follow.exe` or a concurrent `stop`) is still finishing its release or
    /// checking for a vanilla restart.
    pub fn finishing(&self, seen: &Seen, game_running: bool) -> bool {
        if !self.ready || game_running {
            return false;
        }
        let live_other = |p: Option<Process>| p.is_some_and(|p| p != seen.me && (seen.alive)(&p));
        let live = |p: Option<Process>| p.is_some_and(|p| p == seen.me || (seen.alive)(&p));
        live_other(self.releasing) || (!live(self.runner) && !live(self.maker) && !live(self.starting) && live_other(self.follower))
    }

    /// Who holds the test game and for what, in a line.
    pub fn describe(&self) -> String {
        if self.purpose.is_empty() {
            format!("{} since {}", self.owner, self.since)
        } else {
            format!("{} since {} ({})", self.owner, self.since, self.purpose)
        }
    }
}

/// The claims and the FIFO exclusive queue.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub claims: Vec<Claim>,
    pub exclusive: Vec<Exclusive>,
}

impl State {
    pub fn from_json(value: &Value) -> Self {
        let list = |key: &str| value[key].as_array().cloned().unwrap_or_default();
        Self {
            claims: list("claims").iter().filter_map(Claim::from_json).collect(),
            exclusive: list("exclusive").iter().filter_map(Exclusive::from_json).collect(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "claims": self.claims.iter().map(Claim::to_json).collect::<Vec<_>>(),
            "exclusive": self.exclusive.iter().map(Exclusive::to_json).collect::<Vec<_>>(),
        })
    }

    pub fn of(&self, owner: &str) -> Option<&Claim> {
        self.claims.iter().find(|c| c.owner == owner)
    }

    pub fn of_mut(&mut self, owner: &str) -> Option<&mut Claim> {
        self.claims.iter_mut().find(|c| c.owner == owner)
    }

    pub fn exclusive_head(&self) -> Option<&Exclusive> {
        self.exclusive.first()
    }

    pub fn exclusive_position(&self, token: &str) -> Option<usize> {
        self.exclusive.iter().position(|e| e.token == token)
    }

    pub fn remove_exclusive(&mut self, token: &str) {
        self.exclusive.retain(|e| e.token != token);
    }

    /// Removes a game-bound exclusive hold matching `token`, leaving scope-bound
    /// holds untouched.
    pub fn remove_game_exclusive(&mut self, token: &str) {
        self.exclusive.retain(|e| !(e.kind == ExclusiveKind::Game && e.token == token));
    }

    /// Removes dead exclusive entries (a dead scope holder, or a game-bound hold
    /// whose starter is dead and whose claim is gone), returning those removed.
    pub fn prune_exclusive(&mut self, seen: &Seen) -> Vec<Exclusive> {
        let claims = &self.claims;
        let (kept, gone): (Vec<Exclusive>, Vec<Exclusive>) =
            self.exclusive.drain(..).partition(|ex| ex.alive(seen, claims.iter().any(|c| c.exclusive.as_deref() == Some(ex.token.as_str()))));
        self.exclusive = kept;
        gone
    }
}

/// What a claim of `owner`'s finds.
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    /// It holds a test game already.
    Held,
    /// Its claim is being made by another process.
    BeingMade(String),
    /// A test game is its, to make.
    Free,
}

/// What a claim of `owner`'s finds, the record as it is; takes out the
/// claims cut short while they were made, which it returns for their
/// folders to be removed.
pub fn look(owner: &str, state: &mut State, seen: &Seen) -> (Found, Vec<Claim>) {
    let (cut, kept): (Vec<Claim>, Vec<Claim>) = state.claims.drain(..).partition(|c| c.cut_short(seen));
    state.claims = kept;
    let found = match state.of(owner) {
        Some(own) if !own.ready => Found::BeingMade(format!("{}'s claim is being made by process {}", own.owner, own.maker.map_or(0, |p| p.id))),
        Some(_) => Found::Held,
        None => Found::Free,
    };
    (found, cut)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: Process = Process { id: 10, started: 1 };
    const OTHER: Process = Process { id: 20, started: 2 };
    const GONE: Process = Process { id: 30, started: 3 };

    fn seen() -> Seen<'static> {
        Seen { me: ME, alive: Box::new(|p| *p != GONE) }
    }

    fn claim(owner: &str) -> Claim {
        Claim {
            owner: owner.into(),
            purpose: "a run".into(),
            checkout: "D:\\c".into(),
            since: "2026-11-08 10:00".into(),
            folder: format!("C:\\claims\\{owner}"),
            maker: None,
            ready: true,
            game: None,
            starting: None,
            runner: None,
            follower: None,
            releasing: None,
            exclusive: None,
        }
    }

    fn state(claims: Vec<Claim>) -> State {
        State { claims, exclusive: Vec::new() }
    }

    #[test]
    fn a_game_end_says_its_exit_code_and_whether_it_crashed() {
        let end = |code| GameEnd { game: Process { id: 1234, started: 99 }, seen: "03:12:41".into(), code };
        assert_eq!(end(0xc000_0374).describe(), "eu4.exe 1234 had ended by 03:12:41: heap corruption (exit code 0xc0000374)");
        assert!(end(0xc000_0374).crashed() && end(3).crashed() && end(0x1234).crashed());
        assert!(!end(0).crashed() && !end(1).crashed());
        assert_eq!(GameEnd::from_line(&end(0xc000_0005).to_line()), Some(end(0xc000_0005)));
        assert_eq!(GameEnd::from_line("not a line"), None);
    }

    #[test]
    fn the_record_reads_as_it_is_written() {
        let mut held = claim("a");
        held.game = Some(OTHER);
        held.maker = Some(ME);
        held.starting = Some(ME);
        held.runner = Some(ME);
        held.follower = Some(OTHER);
        held.releasing = Some(GONE);
        held.exclusive = Some("tok-1".into());
        let ex = Exclusive {
            token: "tok-1".into(),
            owner: "a".into(),
            purpose: "perf".into(),
            since: "2026-11-08 10:00".into(),
            kind: ExclusiveKind::Scope,
            holder: ME,
        };
        let s = State { claims: vec![held], exclusive: vec![ex] };
        assert_eq!(State::from_json(&s.to_json()), s);
        let older = json!({ "claims": [{ "owner": "b", "folder": "C:\\b", "renewed": 5, "leaseMinutes": 30, "ready": true }], "waiting": [] });
        let parsed = State::from_json(&older);
        assert_eq!(parsed.claims.len(), 1);
        assert!(parsed.claims[0].runner.is_none() && parsed.claims[0].follower.is_none() && parsed.claims[0].releasing.is_none());
        assert!(parsed.claims[0].exclusive.is_none() && parsed.exclusive.is_empty());
    }

    #[test]
    fn exclusive_pruning_keeps_live_scopes_and_game_holds_with_live_claims() {
        let s = seen();
        let mut live_claim = claim("game-live");
        live_claim.exclusive = Some("tok-game-live".into());
        let mut st = State {
            claims: vec![live_claim],
            exclusive: vec![
                Exclusive {
                    token: "tok-scope-live".into(),
                    owner: "s1".into(),
                    purpose: "".into(),
                    since: "".into(),
                    kind: ExclusiveKind::Scope,
                    holder: OTHER,
                },
                Exclusive {
                    token: "tok-scope-dead".into(),
                    owner: "s2".into(),
                    purpose: "".into(),
                    since: "".into(),
                    kind: ExclusiveKind::Scope,
                    holder: GONE,
                },
                Exclusive { token: "tok-game-live".into(), owner: "g1".into(), purpose: "".into(), since: "".into(), kind: ExclusiveKind::Game, holder: GONE },
                Exclusive { token: "tok-game-dead".into(), owner: "g2".into(), purpose: "".into(), since: "".into(), kind: ExclusiveKind::Game, holder: GONE },
            ],
        };
        let gone = st.prune_exclusive(&s);
        assert_eq!(gone.iter().map(|e| e.token.as_str()).collect::<Vec<_>>(), ["tok-scope-dead", "tok-game-dead"]);
        assert_eq!(st.exclusive.iter().map(|e| e.token.as_str()).collect::<Vec<_>>(), ["tok-scope-live", "tok-game-live"]);
        st.remove_game_exclusive("tok-scope-live");
        assert_eq!(st.exclusive.len(), 2, "remove_game_exclusive must never drop a scope");
        st.remove_game_exclusive("tok-game-live");
        assert_eq!(st.exclusive.iter().map(|e| e.token.as_str()).collect::<Vec<_>>(), ["tok-scope-live"]);
    }

    #[test]
    fn orphaned_and_finishing_reflect_live_process_ownership() {
        let s = seen();
        let mut c = claim("a");
        assert!(c.orphaned(&s, false));
        assert!(!c.orphaned(&s, true));
        assert!(!c.finishing(&s, false));

        c.runner = Some(OTHER);
        assert!(!c.orphaned(&s, false) && !c.finishing(&s, false));
        c.runner = Some(GONE);
        assert!(c.orphaned(&s, false));

        c.runner = None;
        c.follower = Some(OTHER);
        assert!(!c.orphaned(&s, false) && c.finishing(&s, false) && !c.finishing(&s, true));
        c.follower = Some(GONE);
        assert!(c.orphaned(&s, false) && !c.finishing(&s, false));

        c.releasing = Some(OTHER);
        assert!(!c.orphaned(&s, false) && c.releasing_by_other(&s) && c.finishing(&s, false));
        c.releasing = Some(GONE);
        assert!(c.orphaned(&s, false) && !c.releasing_by_other(&s));
    }

    /// A test game goes to whoever asks, however many are held already.
    #[test]
    fn a_test_game_goes_to_whoever_asks() {
        let mut s = state((0..10).map(|i| claim(&format!("h{i}"))).collect());
        assert_eq!(look("a", &mut s, &seen()).0, Found::Free);
        s.claims.push(claim("a"));
        assert_eq!(look("a", &mut s, &seen()).0, Found::Held);
        assert_eq!(look("b", &mut s, &seen()).0, Found::Free);
    }

    /// A claim whose process ended before its folder was made goes, and its
    /// folder is to be removed; one whose process still makes it is its
    /// owner's to wait for.
    #[test]
    fn a_claim_cut_short_while_it_was_made_goes() {
        let mut making = claim("a");
        (making.ready, making.maker) = (false, Some(OTHER));
        let mut cut = claim("b");
        (cut.ready, cut.maker) = (false, Some(GONE));
        let mut s = state(vec![making, cut]);
        let (found, gone) = look("a", &mut s, &seen());
        assert!(matches!(found, Found::BeingMade(why) if why.contains("being made by process 20")));
        assert_eq!(gone.iter().map(|c| c.owner.as_str()).collect::<Vec<_>>(), ["b"]);
        assert_eq!(s.claims.len(), 1);
    }
}
