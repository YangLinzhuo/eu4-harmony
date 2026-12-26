# Exclusive mode for isolated test games

Isolated test games support a writer-preference, FIFO exclusive mode alongside the four-game shared pool ([ADR at-most-four-test-games-run-at-once](2026-11-09-at-most-four-test-games-run-at-once.md)), without reintroducing manual claim/release commands ([ADR claim-follows-test-game-lifetime](2026-12-01-claim-follows-test-game-lifetime.md)).

Performance measurements (`cargo xtask scenario perf`, `cargo xtask profile`, and alternating A/B runs) previously relied on `scenario`'s passive 20-minute `alone()` wait, which could not block new shared test games from starting, gave up after 20 minutes and ran beside other games anyway, and did not cover standalone `cargo xtask game start` or multi-launch A/B scripts.

## Decision

Three entry points share one FIFO `exclusive` queue in `%LOCALAPPDATA%\eu4-harmony-dev\claims.json`:

1. **Single-game exclusive hold (`cargo xtask game start --exclusive`)**: creates a game-bound exclusive hold tied to that claim's lifetime — from draining until the game exits and `follow.exe` auto-releases it or `cargo xtask game stop` releases it, including across vanilla return-to-main-menu restarts.
2. **Process-bound exclusive scope (`cargo xtask game exclusive --owner <name> [--purpose <text>] -- <program> [args...]`)**: acquires a scope-bound exclusive hold, drains running test games, propagates its token to the child process tree via `EU4_HARMONY_EXCLUSIVE`, enforces at most one running test game at a time inside the scope, allows reentrant child `game start`/`game stop`/`scenario`/`game exclusive` calls, stops and releases any leftover scope test games on exit (preserving `kept\`), and forwards the child's exit code.
3. **Scenario integration (`cargo xtask scenario`)**: builds all required artifacts first without holding the exclusive queue, runs shared scenarios concurrently as before, then acquires one continuous exclusive scope for all `alone()` scenarios (`perf-early`, `perf-late`) so no shared test game interleaves between them; an explicit `--exclusive` flag runs all requested scenarios sequentially under one exclusive scope and rejects `--jobs > 1`.

Scheduling rules:

- **Writer-preference and FIFO**: once any exclusive hold is queued or active, all new shared starts (including `--visible` launches) wait until the exclusive queue empties; running or starting shared test games finish naturally and are never terminated; multiple exclusive requests proceed in FIFO order.
- **Unbounded interruptible wait**: waiting callers poll every 5 seconds, print who they wait for, and can be cancelled with Ctrl-C; the old 20-minute timeout that ran performance scenarios alongside other test games is removed.
- **Test games only**: non-claim `eu4.exe` processes (such as the player's own game) and non-game development commands (`cargo build`, `disasm`, `decompile`) are not blocked or managed; `scenario` keeps its observational `games_beside` count in reports.
- **Crash and orphan safety**: every exclusive hold is bound to a live process identity (or, for game-bound holds, to its live claim), so crashed processes are reaped automatically and never leave a stale exclusive hold behind. External `game stop` calls cannot terminate test games belonging to another live exclusive scope.

## Considered Options

- **Keep passive `alone()` polling without writer-preference**: starves under parallel sessions and cannot coordinate standalone `game start` or scripted A/B loops.
- **Add manual `game exclusive-begin` / `game exclusive-end` subcommands**: repeats the stale-claim failure mode that [ADR claim-follows-test-game-lifetime](2026-12-01-claim-follows-test-game-lifetime.md) removed whenever a script fails or a session forgets to release the hold.
- **Insert four synthetic placeholder claims in `claims.json` to block older checkouts**: pollutes `status`, orphan reaping, and leftover detection; clean evolution with a new `exclusive` array keeps old and new checkouts JSON-compatible without hacks.
- **Fail fast when a non-claim `eu4.exe` (the player's game) runs**: external `eu4.exe` processes are background machine load like any other application and are left to machine-wide load telemetry rather than blocking test-game coordination.

## Consequences

- `claims.json` gains an optional `exclusive` array and an optional `exclusive` token field on each claim. Older checkouts read `claims.json` without crashing, but any older checkout that writes back to `claims.json` will drop unknown fields (clearing `exclusive`); update active checkouts on the same machine before mixing them with exclusive runs.
- `cargo xtask game status` displays the active/draining exclusive hold, any queued exclusive holds, and marks claims belonging to an exclusive hold.
- Inside an active `EU4_HARMONY_EXCLUSIVE` scope, `scenario` defaults to `--jobs 1` and rejects explicit `--jobs > 1`, and starting a second concurrent test game fails fast rather than deadlocking the script.
