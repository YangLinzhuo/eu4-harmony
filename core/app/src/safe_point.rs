//! The safe points (GLOSSARY) where extensions and remote control run, on the
//! game's main thread, and what they hear there, in one order:
//!
//! * In a game, after the map manager's frame, also while paused
//!   (`game::signals`): extensions hear what happened, then remote control
//!   keeps it and runs.
//! * Just before the main thread presents a frame (`framework_ui::hook`), when
//!   remote control did not run at a game frame since the last one. It runs
//!   there what needs no game. In the main menu, every page of it (`ui`'s
//!   main menu frame), it answers what needs a game, unless a game is being
//!   started from it (`game::menu::starting`): a save read, the single
//!   player setup's start made, the game's start accepted, its idler switch
//!   pending. Then, and elsewhere, such as while a game is being set up or
//!   not ready, that waits for a game frame.
//!
//! While a save loads the main thread does neither, so nothing runs. The
//! world (`objects::campaign::globals::WORLD`) is no sign of a game: the main
//! menu has one too.
//!
//! A game's frame that cannot be read counts as one the player cannot play
//! (observing, say) only once the game's frames have been so for
//! `sessions::UNPLAYABLE_AFTER`; until then what needs a game waits, as at a
//! frame that is not ready. What begins and ends a session, and where the
//! safe point is, is told to the sessions (`eu4_harmony_core_session::sessions`).
//!
//! The extensions (`eu4_harmony_core_lua`) and remote control (`eu4_harmony_core_remote`) are the
//! two [`Listener`]s of [`Listeners`], which says in one place what they hear
//! and in what order:
//!
//! - A session's end, as the sessions tell it, while its state is still the
//!   game's: remote control first, which keeps it as a signal, and its
//!   requests sent from then on belong to the next session; then the
//!   extensions, whose handlers may change the game. A listener that cannot
//!   hear it then, an extension inside a call of its own (a console command
//!   it ran loaded a save, say), hears it at the next point it is called from,
//!   the start or the end of its part of a game's safe frame: so a session
//!   always ends before the next begins.
//! - A game's safe frame: what happened since the last one, in its order
//!   (`game::Frame::heard`), first to the extensions, then to remote control,
//!   which keeps what they just heard and runs.
use eu4_harmony_core_capabilities::game::{self, Heard};
use eu4_harmony_core_lua as lua;
use eu4_harmony_core_remote as remote;
use eu4_harmony_core_repairs as repairs;
use eu4_harmony_core_session::sessions::{self, At, End};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Mutex,
};

/// What hears the sessions' ends and the game's safe frames: the extensions
/// and remote control, each through an adapter of its own (`lua::Extensions`,
/// `remote::Remote`).
pub trait Listener {
    /// Named in the log.
    fn name(&self) -> &'static str;

    /// Whether it can hear a session's end now: not while it is inside a
    /// call of its own, which would run inside itself.
    fn can_hear(&self) -> bool {
        true
    }

    /// The session going on ended, for `end`.
    fn ended(&self, end: End);

    /// A game's safe frame of the session `session`: what happened since the
    /// last one, in order.
    fn frame(&self, session: u64, heard: &[Heard]);
}

/// One listener, with the ends it could not hear when they came.
struct Ear<L> {
    listener: L,
    missed: Mutex<Vec<End>>,
}

impl<L: Listener> Ear<L> {
    const fn new(listener: L) -> Self {
        Self { listener, missed: Mutex::new(Vec::new()) }
    }

    fn ended(&self, end: End) {
        if !self.listener.can_hear() {
            log!("{}: the session's end ({end:?}) is heard once the call it ended in is done", self.listener.name());
            self.missed.lock().unwrap_or_else(|e| e.into_inner()).push(end);
            return;
        }
        self.catch_up();
        self.listener.ended(end);
    }

    /// Tells the ends it could not hear, in order. The lock is let go first:
    /// what the listener does may end another session.
    fn catch_up(&self) {
        let missed = std::mem::take(&mut *self.missed.lock().unwrap_or_else(|e| e.into_inner()));
        for end in missed {
            self.listener.ended(end);
        }
    }

    fn frame(&self, session: u64, heard: &[Heard]) {
        self.catch_up();
        self.listener.frame(session, heard);
        self.catch_up();
    }
}

/// The extensions and remote control, as they hear what the safe points and
/// the sessions tell.
pub struct Listeners<E, R> {
    extensions: Ear<E>,
    remote: Ear<R>,
}

impl<E: Listener, R: Listener> Listeners<E, R> {
    pub const fn new(extensions: E, remote: R) -> Self {
        Self { extensions: Ear::new(extensions), remote: Ear::new(remote) }
    }

    /// The session going on ended, for `end`: remote control hears it first.
    pub fn ended(&self, end: End) {
        self.remote.ended(end);
        self.extensions.ended(end);
    }

    /// A game's safe frame of `session`: the extensions hear what happened,
    /// then remote control.
    pub fn frame(&self, session: u64, heard: &[Heard]) {
        self.extensions.frame(session, heard);
        self.remote.frame(session, heard);
    }
}

struct Extensions;

impl Listener for Extensions {
    fn name(&self) -> &'static str {
        "extensions"
    }

    fn can_hear(&self) -> bool {
        lua::can_hear_end()
    }

    fn ended(&self, end: End) {
        lua::session_ended(end);
    }

    fn frame(&self, _: u64, heard: &[Heard]) {
        lua::safe_frame(heard);
    }
}

struct Remote;

impl Listener for Remote {
    fn name(&self) -> &'static str {
        "remote control"
    }

    fn ended(&self, end: End) {
        remote::session_ended(end.reason());
    }

    fn frame(&self, session: u64, heard: &[Heard]) {
        sessions::set_at(At::Game);
        remote::safe_frame(session, heard);
    }
}

static LISTENERS: Listeners<Extensions, Remote> = Listeners::new(Extensions, Remote);

/// The session going on ended, for `end` (`eu4_harmony_core_session::sessions`).
pub(crate) fn session_ended(end: End) {
    eu4_harmony_core_dev::session_ended();
    LISTENERS.ended(end);
}

/// Remote control ran at a game frame since the last frame was presented.
static GAME_FRAME: AtomicBool = AtomicBool::new(false);
/// The main menu object, when the main menu ran since the last frame was
/// presented; 0 otherwise.
static MAIN_MENU: AtomicUsize = AtomicUsize::new(0);

/// The end of the main menu's frame, on any of its pages: `frontend` is the
/// main menu object. A load or start remote control asked for runs here,
/// where the game's own clicks run.
pub fn main_menu_frame(frontend: usize) {
    MAIN_MENU.store(frontend, Ordering::Relaxed);
    if let Some(m) = eu4_harmony_core_native::memory() {
        sessions::frame_ran();
        repairs::main_menu_shown(m);
        #[cfg(feature = "dev")]
        if eu4_harmony_core_dev::grow_pages_on_menu() {
            static MENU_GROWN: AtomicBool = AtomicBool::new(false);
            if !MENU_GROWN.swap(true, Ordering::AcqRel) {
                log!("test switch grow-pages-on-menu: every font page grows");
                eu4_harmony_core_text::unicode::want_room_everywhere();
            }
        }
        eu4_harmony_core_session::transition::main_menu_frame(m, frontend);
    }
}

/// After the map manager's frame.
pub fn game_frame() {
    let Some(m) = eu4_harmony_core_native::memory().copied() else { return };
    if eu4_harmony_core_base::thread_id() != eu4_harmony_core_base::main_thread() {
        return;
    }
    eu4_harmony_core_base::log::poll();
    // An in-game load remote control asked for takes the frame: the next
    // one is the new session's.
    if eu4_harmony_core_session::transition::game_frame(&m) {
        GAME_FRAME.store(true, Ordering::Relaxed);
        return;
    }
    match game::begin_frame(&m) {
        Ok(frame) => {
            eu4_harmony_core_speed::on_game_frame();
            sessions::frame_ran();
            eu4_harmony_core_script::frame(&m, frame.world());
            if frame.new_session() {
                eu4_harmony_core_dev::new_session();
                #[cfg(feature = "dev")]
                if eu4_harmony_core_dev::grow_pages() {
                    log!("test switch grow-pages: every font page grows");
                    eu4_harmony_core_text::unicode::want_room_everywhere();
                }
            }
            let mut heard = game::signal_costs::SIGNALS.time(|| frame.heard());
            // The pop-ups extensions showed since the last frame.
            heard.extend(
                eu4_harmony_core_interface::windows::take_shown()
                    .into_iter()
                    .map(|(popup, from)| game::Heard { signal: eu4_harmony_remote::signals::Signal::Popup { popup, from }, seen: true }),
            );
            eu4_harmony_core_dev::frame_tick();
            LISTENERS.frame(frame.session(), &heard);
            eu4_harmony_core_dev::frame_tick();
        }
        // A frame the game is not ready in comes and goes: the frame's
        // presenting decides.
        Err(fail) if fail.status == game::Status::NotReady => return,
        // No game to play (observing, say), once it lasts.
        Err(fail) => {
            eu4_harmony_core_speed::on_game_frame();
            sessions::set_at(At::Game);
            if sessions::frame_failed() {
                remote::run_unplayable(fail);
            } else {
                remote::run_outside(None);
            }
        }
    }
    GAME_FRAME.store(true, Ordering::Relaxed);
}

/// Decision for [`presented`] based on daily-update nesting and pending frame flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PresentedAction {
    /// Inside a nested frame rendered during `CWorld::DailyUpdate`: defer
    /// without consuming `MAIN_MENU` or `GAME_FRAME`.
    SkipInDay,
    /// A game frame ran since the previous present; nothing to run outside.
    GameFrameRan,
    /// The main menu ran since the previous present.
    MainMenu(usize),
    /// Neither a game frame nor the main menu ran (e.g. loading screen).
    Elsewhere,
}

fn decide_presented(in_day: bool, game_frame: &AtomicBool, main_menu: &AtomicUsize) -> PresentedAction {
    if in_day {
        return PresentedAction::SkipInDay;
    }
    let frontend = main_menu.swap(0, Ordering::Relaxed);
    if game_frame.swap(false, Ordering::Relaxed) {
        return PresentedAction::GameFrameRan;
    }
    if frontend != 0 {
        PresentedAction::MainMenu(frontend)
    } else {
        PresentedAction::Elsewhere
    }
}

/// Just before the main thread presents a frame.
pub fn presented() {
    eu4_harmony_core_base::log::poll();
    // Nested frames rendered inside a daily update (`0x769ea0` ->
    // `0x14c25a0(app, 0)`) leave `CWorld::DailyUpdate` live on the stack:
    // wait for the enclosing normal frame instead of running remote requests
    // or flipping `sessions::at` mid-day.
    match decide_presented(eu4_harmony_core_session::day::in_day(), &GAME_FRAME, &MAIN_MENU) {
        PresentedAction::SkipInDay | PresentedAction::GameFrameRan => {}
        PresentedAction::MainMenu(frontend) => {
            let Some(m) = eu4_harmony_core_native::memory() else { return };
            sessions::set_at(At::MainMenu(frontend));
            let open = !eu4_harmony_core_session::transition::starting(m, frontend);
            remote::run_outside(open.then(|| game::Fail { status: game::Status::NotInGame, message: "the main menu is open".into() }));
        }
        PresentedAction::Elsewhere => {
            if eu4_harmony_core_native::memory().is_none() {
                return;
            }
            sessions::set_at(At::Elsewhere);
            remote::run_outside(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eu4_harmony_remote::signals::Signal;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    type Log = Rc<RefCell<Vec<String>>>;

    /// A listener that writes down what it hears; while `busy`, it is inside
    /// a call of its own; `during_frame` runs inside its frame, as a handler.
    struct Recorded {
        name: &'static str,
        log: Log,
        busy: Rc<Cell<bool>>,
        during_frame: RefCell<Option<Box<dyn Fn()>>>,
    }

    impl Recorded {
        fn new(name: &'static str, log: &Log) -> Self {
            Self { name, log: log.clone(), busy: Rc::default(), during_frame: RefCell::new(None) }
        }
    }

    impl Listener for Recorded {
        fn name(&self) -> &'static str {
            self.name
        }

        fn can_hear(&self) -> bool {
            !self.busy.get()
        }

        fn ended(&self, end: End) {
            self.log.borrow_mut().push(format!("{} ended {end:?}", self.name));
        }

        fn frame(&self, session: u64, heard: &[Heard]) {
            let signals: Vec<String> = heard.iter().map(|h| h.signal.kind().to_string()).collect();
            self.log.borrow_mut().push(format!("{} frame {session} [{}]", self.name, signals.join(" ")));
            if let Some(during) = self.during_frame.borrow().as_ref() {
                during();
            }
        }
    }

    fn listeners(log: &Log) -> &'static Listeners<Recorded, Recorded> {
        Box::leak(Box::new(Listeners::new(Recorded::new("extensions", log), Recorded::new("remote", log))))
    }

    fn began(session: u64) -> Vec<Heard> {
        vec![Heard { signal: Signal::Session { session }, seen: true }]
    }

    #[test]
    fn remote_control_hears_an_end_first_and_the_extensions_a_frame_first() {
        let log = Log::default();
        let l = listeners(&log);
        l.ended(End::Return);
        l.frame(2, &began(2));
        assert_eq!(*log.borrow(), ["remote ended Return", "extensions ended Return", "extensions frame 2 [session]", "remote frame 2 [session]"]);
    }

    #[test]
    fn an_end_inside_an_extensions_call_is_heard_before_the_next_session_begins() {
        let log = Log::default();
        let l = listeners(&log);
        // A console command an extension ran loaded a save.
        l.extensions.listener.busy.set(true);
        l.ended(End::Load);
        l.extensions.listener.busy.set(false);
        assert_eq!(*log.borrow(), ["remote ended Load"]);
        l.frame(3, &began(3));
        assert_eq!(*log.borrow(), ["remote ended Load", "extensions ended Load", "extensions frame 3 [session]", "remote frame 3 [session]"]);
    }

    #[test]
    fn an_end_inside_the_extensions_frame_is_heard_at_its_end() {
        let log = Log::default();
        let l = listeners(&log);
        // A handler of the frame left the session, as `on_frame` running the
        // game console's `tag` would.
        let busy = l.extensions.listener.busy.clone();
        *l.extensions.listener.during_frame.borrow_mut() = Some(Box::new(move || {
            busy.set(true);
            l.ended(End::Country);
            busy.set(false);
        }));
        l.frame(4, &[]);
        assert_eq!(*log.borrow(), ["extensions frame 4 []", "remote ended Country", "extensions ended Country", "remote frame 4 []"]);
    }

    #[test]
    fn ends_missed_are_heard_in_order_before_the_next() {
        let log = Log::default();
        let l = listeners(&log);
        l.extensions.listener.busy.set(true);
        l.ended(End::Load);
        l.extensions.listener.busy.set(false);
        l.ended(End::Return);
        assert_eq!(*log.borrow(), ["remote ended Load", "remote ended Return", "extensions ended Load", "extensions ended Return"]);
    }

    #[test]
    fn presented_skips_nested_daily_update_frames_without_consuming_pending_flags() {
        let game_frame = AtomicBool::new(false);
        let main_menu = AtomicUsize::new(0x1234);

        // Nested frame inside CWorld::DailyUpdate must not run or consume flags.
        assert_eq!(decide_presented(true, &game_frame, &main_menu), PresentedAction::SkipInDay);
        assert_eq!(main_menu.load(Ordering::Relaxed), 0x1234);
        assert!(!game_frame.load(Ordering::Relaxed));

        // Top-level frame after the daily update consumes MAIN_MENU and runs.
        assert_eq!(decide_presented(false, &game_frame, &main_menu), PresentedAction::MainMenu(0x1234));
        assert_eq!(main_menu.load(Ordering::Relaxed), 0);
        assert_eq!(decide_presented(false, &game_frame, &main_menu), PresentedAction::Elsewhere);

        // A game frame suppresses MainMenu/Elsewhere and clears both flags.
        game_frame.store(true, Ordering::Relaxed);
        main_menu.store(0x5678, Ordering::Relaxed);
        assert_eq!(decide_presented(true, &game_frame, &main_menu), PresentedAction::SkipInDay);
        assert!(game_frame.load(Ordering::Relaxed));
        assert_eq!(decide_presented(false, &game_frame, &main_menu), PresentedAction::GameFrameRan);
        assert!(!game_frame.load(Ordering::Relaxed));
        assert_eq!(main_menu.load(Ordering::Relaxed), 0);
    }
}
