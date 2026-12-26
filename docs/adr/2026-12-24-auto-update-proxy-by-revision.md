# Auto-update the Workshop proxy only when its independent revision rises

`version.dll` now carries its own independent `FileVersion`/`ProductVersion` and monotonic `ProxyRevision` string inside `VS_VERSION_INFO` (managed in `proxy/build.rs`), decoupled from the workspace's core release version. On startup, `core/app/src/proxy.rs` compares the `ProxyRevision` of `<workshop_item>\version.dll` against `<game>\version.dll` (treating older Harmony proxies without `ProxyRevision` as revision `0`) and triggers the on-disk swap and restart **only when the Workshop proxy's `ProxyRevision` is strictly higher**. This supersedes the byte-equality trigger in [ADR auto-update-workshop-proxy](2026-11-25-auto-update-workshop-proxy.md), while preserving its swap mechanics, shutdown guards, restart-loop guard, and foreign-loader refusals.

In parallel, `proxy/` removes avoidable heuristic triggers from `version.dll` (replacing 17 hand-written `global_asm!` forwarding stubs with standard typed Rust wrappers, moving `DllMain` to a non-exported C translation unit so `DllMain` never appears in the PE export table, and switching cold-path `MessageBoxW` dialogs from manual `LoadLibraryExW`/`GetProcAddress` to `/DELAYLOAD:user32.dll`), and public Steam Workshop uploads (`cargo xtask workshop-pack-release` + `cargo xtask workshop-upload`) unpack the exact published GitHub Release framework ZIP instead of rebuilding locally so both channels ship byte-identical binaries.

## Considered Options

- **Keep byte-for-byte comparison in `core/app/src/proxy.rs`**: every core-only patch bumps `workspace.package.version` inside `version.dll` and changes its link timestamp, forcing all Workshop players to rename a running system-named DLL, write a fresh unsigned `version.dll`, and respawn `eu4.exe` on every patch—repeatedly resetting antivirus/SmartScreen reputation and triggering behavioral heuristics.
- **Give `eu4-harmony-proxy` a separate `Cargo.toml` package version**: breaks `xtask`'s uniform internal-package lockfile version check and still leaves `version.dll` vulnerable to link-timestamp churn unless sync ignores byte identity.
- **Continue building locally for public Steam Workshop uploads**: produces different PE hashes between GitHub Releases and Steam Workshop for the same tag, splits antivirus reputation across two binaries, and conflicts with CI-only code signing pipelines.

## Consequences

- Core-only releases never rewrite `<game>\version.dll` or restart `eu4.exe` on player machines; players upgrading from 1.4.2 or earlier (`ProxyRevision = 0`) receive one automatic update to the hardened proxy (`ProxyRevision = 2`), and later patches leave `version.dll` untouched unless `PROXY_REVISION` is explicitly bumped in `proxy/build.rs`.
- `cargo xtask verify-binaries` enforces `version.dll`'s exact 18 exports (the 17 `System32\version.dll` ordinals plus `eu4_harmony_proxy_interface`, never `DllMain`), `ProductName = "Harmony"`, and `ProxyRevision >= 2`.
- Public Steam Workshop updates default to requiring a folder packed from the published GitHub Release ZIP (`cargo xtask workshop-pack-release`, verified against the tagged commit and PE invariants); `--allow-local-build` remains as an explicit override, and the Beta channel continues packing local builds.
