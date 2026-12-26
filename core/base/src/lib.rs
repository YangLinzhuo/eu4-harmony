//! Process-level foundation for `eu4-harmony-core` with zero dependencies on
//! game-specific modules or `eu4-harmony-remote`: logging, paths, settings
//! persistence, localisation, mod discovery, notices, troubleshooting archive
//! collection, zip utilities, and core runtime primitives.

#[macro_use]
pub mod log;
pub mod cost;
pub mod heap;
pub mod icu;
pub mod lang;
pub mod loc;
pub mod mods;
pub mod notice;
pub mod paths;
pub mod power;
pub mod report;
pub mod runtime;
pub mod settings;
pub mod stack;
pub mod switches;
pub mod telemetry;
pub mod threads;
pub mod troubleshooting;
pub mod zip;

pub use eu4_harmony_manifest::{hosts, pdx};
pub use runtime::{
    api_version, broken_invariant, called_by_game, fatal, game_dir, game_window, guarded, is_hidden, log_panics, mark_bootstrap, open_fallback_log, open_logs,
    reopen_log, set_api_version, set_game_dir, set_game_window, set_hidden, set_panic_on_broken_invariant, set_session_number, set_unattended, since_bootstrap,
    swap_hidden, unattended, Result,
};
pub use threads::{
    current_thread_role, is_main_thread, is_sim_thread, main_thread, set_sim_thread, sim_thread, thread_id, ThreadRole, WorkSetDomain, MAIN_THREAD, SIM_THREAD,
};

/// Lock-free registry of live framework worker-pool OS thread IDs so
/// `dev::write_watch` can leave framework workers running without depending on
/// `speed` or taking a mutex while suspending threads.
mod workers {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Condvar, Mutex};
    use std::time::{Duration, Instant};

    const SLOTS: usize = 64;
    static IDS: [AtomicU32; SLOTS] = [const { AtomicU32::new(0) }; SLOTS];

    pub struct WorkerThreadGuard(Option<usize>);

    impl WorkerThreadGuard {
        pub fn register(tid: u32) -> Self {
            if tid == 0 {
                return Self(None);
            }
            for (index, slot) in IDS.iter().enumerate() {
                if slot.compare_exchange(0, tid, Ordering::Release, Ordering::Relaxed).is_ok() {
                    return Self(Some(index));
                }
            }
            log_once!("workers: thread registry full ({SLOTS} slots); worker tid {tid} will not be tracked");
            Self(None)
        }
    }

    impl Drop for WorkerThreadGuard {
        fn drop(&mut self) {
            if let Some(index) = self.0 {
                IDS[index].store(0, Ordering::Release);
            }
        }
    }

    pub fn is_worker_thread(tid: u32) -> bool {
        tid != 0 && IDS.iter().any(|slot| slot.load(Ordering::Acquire) == tid)
    }

    /// Coordinates background worker activities against process shutdown so no
    /// worker enters after teardown begins and shutdown can wait via condvar
    /// (with a bounded timeout) for in-flight work to drop its [`ActivityLease`].
    pub struct ShutdownGate {
        shutting_down: AtomicBool,
        active: Mutex<usize>,
        idle: Condvar,
    }

    /// RAII lease representing one in-flight background activity tracked by a
    /// [`ShutdownGate`]. Dropping the last lease wakes any shutdown waiter.
    pub struct ActivityLease<'a>(&'a ShutdownGate);

    impl Drop for ActivityLease<'_> {
        fn drop(&mut self) {
            let mut active = self.0.active.lock().unwrap_or_else(|e| e.into_inner());
            *active = active.saturating_sub(1);
            if *active == 0 {
                self.0.idle.notify_all();
            }
        }
    }

    impl Default for ShutdownGate {
        fn default() -> Self {
            Self::new()
        }
    }

    impl ShutdownGate {
        pub const fn new() -> Self {
            Self { shutting_down: AtomicBool::new(false), active: Mutex::new(0), idle: Condvar::new() }
        }

        pub fn is_shutting_down(&self) -> bool {
            self.shutting_down.load(Ordering::Acquire)
        }

        pub fn is_idle(&self) -> bool {
            *self.active.lock().unwrap_or_else(|e| e.into_inner()) == 0
        }

        pub fn try_enter(&self) -> Option<ActivityLease<'_>> {
            let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
            if self.shutting_down.load(Ordering::Acquire) {
                return None;
            }
            *active += 1;
            Some(ActivityLease(self))
        }

        pub fn begin_shutdown(&self) {
            // Serialize under `active` so no concurrent `try_enter` can slip
            // past the flag check and increment after `begin_shutdown` returns.
            let _active = self.active.lock().unwrap_or_else(|e| e.into_inner());
            self.shutting_down.store(true, Ordering::Release);
        }

        pub fn shutdown_and_wait(&self, limit: Duration) -> bool {
            let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
            self.shutting_down.store(true, Ordering::Release);
            if *active == 0 {
                return true;
            }
            let deadline = Instant::now() + limit;
            while *active > 0 {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return false;
                }
                let (guard, wait) = self.idle.wait_timeout(active, remaining).unwrap_or_else(|e| e.into_inner());
                active = guard;
                if wait.timed_out() && *active > 0 {
                    return false;
                }
            }
            true
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn worker_thread_guard_registers_and_clears_on_drop() {
            let sentinel = u32::MAX - 17;
            assert!(!is_worker_thread(sentinel));
            {
                let _guard = WorkerThreadGuard::register(sentinel);
                assert!(is_worker_thread(sentinel));
            }
            assert!(!is_worker_thread(sentinel));
        }

        #[test]
        fn shutdown_gate_blocks_new_entries_wakes_waiter_and_times_out() {
            let gate = ShutdownGate::new();
            assert!(gate.is_idle());
            assert!(!gate.is_shutting_down());

            let lease = gate.try_enter().expect("active before shutdown");
            assert!(!gate.is_idle());
            std::thread::scope(|s| {
                s.spawn(move || {
                    std::thread::sleep(Duration::from_millis(15));
                    drop(lease);
                });
                assert!(gate.shutdown_and_wait(Duration::from_secs(1)));
            });
            assert!(gate.is_idle());
            assert!(gate.is_shutting_down());
            assert!(gate.try_enter().is_none());

            let stuck = ShutdownGate::new();
            let held = stuck.try_enter().expect("active before shutdown");
            stuck.begin_shutdown();
            assert!(stuck.is_shutting_down());
            assert!(stuck.try_enter().is_none());
            assert!(!stuck.shutdown_and_wait(Duration::from_millis(10)));
            drop(held);
            assert!(stuck.is_idle());
            assert!(stuck.shutdown_and_wait(Duration::from_millis(10)));
        }
    }
}

pub use workers::{is_worker_thread, ActivityLease, ShutdownGate, WorkerThreadGuard};
