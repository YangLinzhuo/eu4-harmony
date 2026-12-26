---
name: game-analysis
description: Analyze eu4.exe, game DLLs, and crash reports/minidumps: inspect dumps (crash-dump), look up known addresses (what), decompile functions to read logic (decompile), and search callers, strings, vtables, or exact bytes (disasm). Use before reading game code, triaging troubleshooting zips or minidumps, finding dependency points, or calling external decompilers on eu4.exe.
---

# Analyzing the game binary

Use the repository's own tools (`what`, `decompile`, `disasm`) to study `eu4.exe` and the DLLs in the game folder. They keep all addresses in RVAs, share `docs/game/addresses.toml`, and cache Ghidra's analysis locally instead of repeating cold imports.

Do **not** open `eu4.exe` through REA's ephemeral Ghidra session: REA runs a fresh `-import -deleteProject` with full auto-analysis each session and hits its 330-second startup timeout. Use `cargo xtask decompile` instead.

## Tool split

- **Default to `decompile` for reading function logic** (control flow, field reads/writes, callee interactions, and state ownership). Batch related RVAs (e.g., a crash stack or call chain) into a single `cargo xtask decompile` invocation rather than spawning separate calls one by one.
- **Switch to `disasm` for binary search and exact instruction ground truth**: strings, callers/callees, vtables (`vtable:`/`slots:`), data dumps, dependency-point bytes (`bytes:`/`uses:`/`chain:`), observer/hook register liveness and stack layout (`mid_hook!`/`replace_hook!`/`args:`), short leaf/thunk functions, and verifying exact instructions whenever pseudocode shows packed-value/bitfield/SIMD artifacts (`CONCAT44`/`SUB84`, such as 8-byte `Tag` values) or ambiguous argument counts.

## Workflow

0. **Triage crash reports and minidumps first (`crash-dump`)**:
   - In a troubleshooting zip, read `about.txt` and the `crash:` lines in `harmony-logs/core.log` / `core.prev.log` first (exact `eu4.exe` RVAs and `eu4_harmony_core.dll` offsets).
   - Inspect `minidump.dmp` with `cargo xtask crash-dump <dump> <log> '.ecxr' 'r' 'kn 30' '~*k 10'` (uses Windows `dbgeng.dll` with local build + Microsoft symbols, no debugger install needed) instead of parsing MDMP bytes by hand.
   - Map the entire crash stack in one call with `cargo xtask what --brief <rva1> <rva2> ...`, then decompile the faulting function and callers.
1. **Check prior knowledge first (`what`)**:
   - By RVA(s): `cargo xtask what 0x8fa80` (full notes + code references) or `cargo xtask what --brief 0x12e0f37 0x12db339 0x10a5c03` (compact containing-function & doc summary for a whole stack in one invocation).
   - By keywords: `cargo xtask what color fill` or `cargo xtask what advisor` — case-insensitive AND search over `name` and `notes` in `docs/game/addresses.toml`. Single hits expand automatically unless `--brief` is passed.
2. **Locate addresses, callers, vtables, and strings (`disasm`)**:
   - Use pure-Rust lookup (`--module <file>` switches from `eu4.exe` to another game DLL such as `pops_api.dll`; non-`eu4.exe` modules do not apply `eu4.exe` names; `--no-stack` omits `[rsp/rbp+offset]` stack-slot hits in `refs:`):
     - `str:TEXT` / `stri:TEXT` / `wstr:TEXT`: ASCII, case-insensitive ASCII, and UTF-16LE string searches with code references.
     - `callers:RVA[:N]` / `callees:RVA[:depth]`: direct callers/vtables and outgoing call trees (default depth 1, max 5).
     - `vtable:RVA[:N]` / `slots:VTABLE:OFF...`: inspect vtable slots (auto-stops at non-code pointers or the next code-referenced table, capped at 128).
     - `data:RVA[:N]`: hex/ASCII dump with relocated image pointers and string previews.
     - `refs:VALUE[:N]`, `chain:GLOBAL:OFFSET[:N]`: instruction scans for globals, vtables, struct offsets (pair `refs:` with `--no-stack` for field offsets), and pointer chains.
   - Once you have a target function RVA, switch to `decompile` to read its logic.
3. **Read function logic (`decompile` — default)**:
   - Query one or more RVAs (function starts or interior addresses, including `eu4+0x...` / `eu4.exe+0x...` pasted directly from crash records, `dbgeng`, or `profile`):
     ```powershell
     cargo xtask decompile 0x8fa80 0x8f450
     cargo xtask decompile --addrs --context 25 eu4.exe+0x14484ef
     cargo xtask decompile --lines 120..220 0x758430
     cargo xtask decompile --type param_1=Unit* --type param_2=Province* 0xd447d0
     cargo xtask decompile --sig "bool(Unit* unit, Province* prov)" 0xd447d0
     cargo xtask decompile --module pops_api.dll 0x6bd70
     ```
   - For `eu4.exe`, verified structs, globals, and function signatures in `docs/game/types.toml` are applied in memory automatically so Ghidra propagates field names (e.g. `unit->exiled`, `province->controller`) without mutating the cached `.gpr` project; pass `--no-types` to compare against raw untyped pseudocode. When exploring an unannotated function, probe parameter/return types temporarily with `--type` (`param_1=Unit*`, `param_2=Province*:prov`, `return=bool`) or `--sig` (rolled back after the query), then promote confirmed layouts/signatures into `docs/game/types.toml`.
   - Interior RVAs automatically highlight matching C line(s) with `>>>` and `<== RVA (+offset)`. Use `--addrs` to display per-line minimum RVAs (making it trivial to jump to exact `disasm RVA:N` / `bytes:` sites), `--context <n>` to slice large functions around crash/hook/write-watch sites, and `--lines <start..end>` to page through very large functions without truncating output.
   - Queries run against an auto-started read-only warm Ghidra server on `127.0.0.1` (15-minute idle exit, auto-restarting if the bridge script changes), so consecutive queries finish in under a second.
   - Ghidra default symbols (`FUN_14...`, `thunk_FUN_14...`, `DAT_14...`, `LAB_14...`, `PTR_..._14...`) and bare module-VA hex literals are rewritten to RVAs for every module; for `eu4.exe`, `docs/game/addresses.toml` names/notes and RVAs for symbols renamed by `docs/game/types.toml` are overlaid live (scoped to displayed lines when sliced).
4. **Verify exact instructions and dependency-point bytes (`disasm`)**:
   - Extract bytes and confirm calling conventions or hook sites with `uses:RVA:VALUE...`, `bytes:RVA:N`, `args:RVA`, or targeted disassembly `RVA:N` (note the colon, e.g. `0x8fa80:24`).
5. **Record what you establish**:
   - Document verified behavior, RVAs, callers, state ownership, and limits in the relevant topic under `docs/game/`.
   - Run `cargo xtask addresses` to refresh `docs/game/addresses.toml`, and fill in learned `name` entries by hand.
   - Add newly verified high-value struct fields, globals, or function signatures to `docs/game/types.toml` (checked by `cargo test -p xtask`).

## Setup and server management

- **First-time initialization** (only if `decompile` reports no analyzed project for that binary SHA-256, stored under `%LOCALAPPDATA%\eu4-harmony-dev\ghidra\` or `EU4_HARMONY_DEV_DIR`):
  ```powershell
  cargo xtask decompile --init
  cargo xtask decompile --init --module pops_api.dll
  ```
- **Server options**: `--oneshot` avoids leaving a warm server running, `--timeout <seconds>` overrides the 60-second per-function limit, `--status` inspects cached projects and live servers, `--stop [--module <file>]` stops warm servers, and `--rebuild` re-runs full auto-analysis.
- **Toolchain configuration** (if `decompile` reports Ghidra missing): configure `GHIDRA_INSTALL_DIR` and `JAVA_HOME` (or `PATH`), or `%LOCALAPPDATA%\eu4-harmony-dev\ghidra.toml` (outside the repository) with `ghidra_dir`, optional `java_home`, and optional `max_mem` (otherwise `GHIDRA_HEADLESS_MAXMEM`, `GHIDRA_MAXMEM`, or half of physical RAM clamped to `2G..=8G`).
