//! The player's files: installed into the game folder as last built, and
//! packed for players.
use crate::{built, built_package, cargo, repo, run, Args, Result};
use eu4_harmony_analysis::{ExceptionTable, PeImage};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

static RETIRE_SEQ: AtomicU64 = AtomicU64::new(0);

/// The files the release build makes that the game loads: each one's name in
/// the build output, and its path in the game folder. `install` puts these
/// into the game folder. Never include an `.exe` here (ADR
/// the-framework-ships-on-the-workshop).
pub(super) const GAME_FILES: [(&str, &str); 2] = [
    // The proxy, which loads the core into eu4.exe
    // (ADR version-proxy-injection).
    ("version.dll", "version.dll"),
    ("eu4_harmony_core.dll", "eu4-harmony\\eu4_harmony_core.dll"),
];

/// Default fonts and third-party font licenses bundled beside the core: each
/// file's name in `fonts/` and its path in the game folder and packages.
pub(super) const BUNDLED_FONTS: [(&str, &str); 9] = [
    ("simp_chinese_default_body.ttf", "eu4-harmony\\fonts\\simp_chinese_default_body.ttf"),
    ("simp_chinese_default_heading.ttf", "eu4-harmony\\fonts\\simp_chinese_default_heading.ttf"),
    ("simp_chinese_default_map.ttf", "eu4-harmony\\fonts\\simp_chinese_default_map.ttf"),
    ("japanese_default_body.otf", "eu4-harmony\\fonts\\japanese_default_body.otf"),
    ("japanese_default_heading.otf", "eu4-harmony\\fonts\\japanese_default_heading.otf"),
    ("korean_default_body.ttf", "eu4-harmony\\fonts\\korean_default_body.ttf"),
    ("korean_default_heading.ttf", "eu4-harmony\\fonts\\korean_default_heading.ttf"),
    ("LICENSE-SourceHanSerif.txt", "eu4-harmony\\fonts\\LICENSE-SourceHanSerif.txt"),
    ("LICENSE-Godo.txt", "eu4-harmony\\fonts\\LICENSE-Godo.txt"),
];

/// The repository's `fonts/` directory, holding the bundled default fonts.
pub(super) fn fonts_dir() -> PathBuf {
    repo().join("fonts")
}

/// Distributed separately from the framework installation. `install`
/// leaves it out: a developer runs the one in `target\` or the CLI ZIP.
const TOOL: (&str, &str) = ("eu4-harmony.exe", "eu4-harmony.exe");

/// The developer build's options, copied from the repository.
const DEV_OPTIONS: &str = "eu4-harmony\\dev.toml";
/// Where a `version.dll` not ours, found in the game folder, is kept aside.
const KEPT_PROXY: &str = "eu4-harmony\\backup\\version.dll";
/// How our replaced `version.dll` is named while a game still has it loaded:
/// Windows lets a loaded DLL be renamed but not removed, so it waits in the
/// game folder for a later startup or install to remove it.
const OLD_PROXY: &str = eu4_harmony_folders::OLD_PROXY_PREFIX;

/// The packages that build them.
const PLAYER_PACKAGES: [&str; 3] = ["eu4-harmony-proxy", "eu4-harmony-core", "eu4-harmony-cli"];

/// The Cargo profile the player package is built in: the release build in
/// one unit, which the release build is not (Cargo.toml).
pub const PACKAGE_PROFILE: &str = "player";

/// Whether `path` is our proxy (matching Harmony's `ProductName` or legacy
/// bootstrap export).
fn ours(path: &Path) -> bool {
    eu4_harmony_folders::peer_loaders::is_harmony_proxy_file(path)
}

pub fn install(args: &Args) -> Result<()> {
    let root = args.game_dir()?;
    if !root.join("eu4.exe").is_file() {
        return Err(format!("no eu4.exe in {}", root.display()));
    }
    // The player's game, which loads every file installed here, is closed
    // while installing: the user sees to that. The test games load only
    // version.dll from here (docs/dev-tools.md#test-games), which is replaced
    // only when it differs and moved aside while loaded.
    remove_old_proxies(&root);

    if args.flag("uninstall") {
        let harmony = root.join("eu4-harmony");
        eu4_harmony_folders::windows_crash_callback::forget(&harmony)?;
        uninstall_in(&root)?;
        println!("logs, reports and extension save data stay in the user folder's eu4-harmony\\");
        return Ok(());
    }

    install_built(&root)
}

/// Removes Harmony's installed files from `root` (`version.dll` if ours, any
/// `version.dll.harmony` backup if ours, and `eu4-harmony\`), leaving any other
/// loader's active or backed-up files untouched.
fn uninstall_in(root: &Path) -> Result<()> {
    let harmony = root.join("eu4-harmony");
    let proxy = root.join("version.dll");
    let harmony_backup = root.join(eu4_harmony_folders::peer_loaders::HARMONY_BACKUP_NAME);
    let legacy_backup = root.join(KEPT_PROXY);
    if ours(&proxy) {
        retire(&proxy, root)?;
        println!("removed {}", proxy.display());
    } else if proxy.exists() {
        println!("left {} alone: not ours", proxy.display());
    }
    if ours(&harmony_backup) {
        retire(&harmony_backup, root)?;
        println!("removed {}", harmony_backup.display());
    } else if harmony_backup.exists() {
        println!("left {} alone: not ours", harmony_backup.display());
    }
    if legacy_backup.exists() {
        if proxy.exists() {
            return Err(format!("cannot restore {}: {} still exists", legacy_backup.display(), proxy.display()));
        }
        rename(&legacy_backup, &proxy)?;
        println!("restored the backed-up version.dll to {}", proxy.display());
    }
    // Everything else under eu4-harmony\ is ours: the core, dev.toml, a
    // command line tool installed before, and the logs the proxy, and the core when it
    // cannot find the user folder, write there.
    if harmony.exists() {
        fs::remove_dir_all(&harmony).map_err(|e| format!("cannot remove {}: {e}", harmony.display()))?;
        println!("removed {}", harmony.display());
    }
    Ok(())
}

/// Builds the player's packages, with the core's `feature` for a developer
/// build. Only they are built, so that this command's own program, which
/// runs, is not built again.
pub fn build(feature: Option<&str>) -> Result<()> {
    build_in("release", feature, None)
}

/// Builds the player's packages in the Cargo profile `profile`, with the
/// core's `feature` if there is one and optional short Git `commit` hash
/// embedded only for packaged builds.
fn build_in(profile: &str, feature: Option<&str>, commit: Option<&str>) -> Result<()> {
    let mut build = cargo();
    build.args(["build", "--profile", profile, "--locked"]);
    for package in PLAYER_PACKAGES {
        build.args(["-p", package]);
    }
    if let Some(feature) = feature {
        build.args(["--features", feature]);
    }
    if let Some(commit) = commit.map(str::trim).filter(|s| !s.is_empty()) {
        build.env("EU4_HARMONY_BUILD_COMMIT", commit);
    }
    run(build, &format!("cargo build --profile {profile}"))
}

/// Copies the files as last built into the game folder `root`.
fn install_built(root: &Path) -> Result<()> {
    let installed = install_from(&built(), &fonts_dir(), &repo().join("dev.toml"), root)?;
    println!("installed:");
    installed.iter().for_each(|path| println!("  {}", path.display()));
    Ok(())
}

/// Copies the files the game loads from the build output `out`, the bundled
/// fonts from `fonts`, and the options `options` if there are any, into the
/// game folder `root`, keeping aside a `version.dll` not ours and leaving ours
/// alone when it is as built; the files it installed.
pub fn install_from(out: &Path, fonts: &Path, options: &Path, root: &Path) -> Result<Vec<PathBuf>> {
    let proxy = root.join("version.dll");
    let backup = root.join(KEPT_PROXY);
    for (name, _) in GAME_FILES {
        if !out.join(name).is_file() {
            return Err(format!("missing {}; run cargo build --release", out.join(name).display()));
        }
    }
    for (name, _) in BUNDLED_FONTS {
        if !fonts.join(name).is_file() {
            return Err(format!("missing bundled font {}", fonts.join(name).display()));
        }
    }
    create_dir(&root.join("eu4-harmony").join("fonts"))?;
    if fs::symlink_metadata(&proxy).is_ok() && !ours(&proxy) {
        if let Some((product_name, peer_backup_name)) = eu4_harmony_folders::peer_loaders::backup_target_for_foreign(&proxy) {
            let peer_backup = root.join(&peer_backup_name);
            let mut displaced_peer: Option<PathBuf> = None;
            if fs::symlink_metadata(&peer_backup).is_ok() {
                let same_loader = eu4_harmony_folders::peer_loaders::read_product_name(&peer_backup)
                    .and_then(|n| eu4_harmony_folders::peer_loaders::peer_id(&n))
                    == eu4_harmony_folders::peer_loaders::peer_id(&product_name);
                if !same_loader {
                    return Err(format!("{} already exists with a different ProductName; refusing to overwrite it", peer_backup.display()));
                }
                let temp = unique_old_proxy_path(root);
                rename(&peer_backup, &temp)?;
                displaced_peer = Some(temp);
            }
            if let Err(e) = rename(&proxy, &peer_backup) {
                if let Some(temp) = displaced_peer {
                    let _ = rename(&temp, &peer_backup);
                }
                return Err(e);
            }
            if let Some(temp) = displaced_peer {
                let _ = fs::remove_file(temp);
            }
            println!("moved existing {product_name} version.dll to {}", peer_backup.display());
        } else {
            if fs::symlink_metadata(&backup).is_ok() {
                return Err(format!("both {} and {} exist and neither is ours", proxy.display(), backup.display()));
            }
            create_dir(backup.parent().expect("a file's folder"))?;
            rename(&proxy, &backup)?;
            println!("moved the existing version.dll to {} (kept, never loaded)", backup.display());
        }
    }
    let mut installed = Vec::new();
    for (name, to) in GAME_FILES {
        let from = out.join(name);
        let to = root.join(to);
        // Even the same bytes cannot be written over a loaded DLL.
        if to == proxy && proxy.exists() {
            if fs::read(&from).ok() == fs::read(&proxy).ok() {
                println!("{} is as built, left as it is", proxy.display());
                installed.push(to);
                continue;
            }
            retire(&proxy, root)?;
        }
        copy(&from, &to)?;
        installed.push(to);
    }
    for (name, to) in BUNDLED_FONTS {
        let to = root.join(to);
        copy(&fonts.join(name), &to)?;
        installed.push(to);
    }
    // If Harmony was previously moved aside as version.dll.harmony, retire the
    // stale backup now that the freshly built version.dll is active again.
    let harmony_backup = root.join(eu4_harmony_folders::peer_loaders::HARMONY_BACKUP_NAME);
    if ours(&harmony_backup) {
        retire(&harmony_backup, root)?;
        println!("removed stale {}", harmony_backup.display());
    }
    let obsolete_writer = root.join("eu4-harmony").join("eu4-harmony-dump-writer.exe");
    if obsolete_writer.exists() {
        remove_file(&obsolete_writer)?;
    }
    let obsolete_crash_helper = root.join("eu4-harmony").join("eu4_harmony_crash_dumps.dll");
    if obsolete_crash_helper.exists() {
        remove_file(&obsolete_crash_helper)?;
    }
    let obsolete_license = root.join("eu4-harmony").join("fonts").join("LICENSE-HarmonySerifSC.txt");
    if obsolete_license.exists() {
        remove_file(&obsolete_license)?;
    }
    let options_installed = root.join(DEV_OPTIONS);
    if options.is_file() {
        copy(options, &options_installed)?;
        installed.push(options_installed);
    } else if options_installed.exists() {
        remove_file(&options_installed)?;
        println!("removed {}: the repository has no dev.toml", options_installed.display());
    }
    Ok(installed)
}

pub fn release(args: &Args) -> Result<()> {
    let out = args.value("out").map_or_else(|| repo().join("target").join("dist"), PathBuf::from);
    let out = std::path::absolute(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    // A profile of its own, without features: a developer build or CI's
    // unoptimized release build is never packed. Embed the short commit hash
    // so beta and release logs identify the exact source commit.
    let commit = crate::release::git(&repo(), &["rev-parse", "--short=8", "HEAD"]).ok();
    build_in(PACKAGE_PROFILE, None, commit.as_deref())?;
    let from = built_package();
    verify_shipped_binaries(&from)?;
    pack_from(&from, &fonts_dir(), &out, env!("CARGO_PKG_VERSION"))?;
    if !args.flag("no-workshop") {
        let channel = crate::workshop::Channel::parse(args.value("channel"))?;
        crate::workshop::pack(&from, channel)?;
    }
    Ok(())
}

/// Checks PE invariants on the built shipped binaries (`cargo xtask verify-binaries`).
pub fn verify_binaries(args: &Args) -> Result<()> {
    let dir = args.value("dir").map_or_else(built, PathBuf::from);
    verify_shipped_binaries(&dir)
}

/// Verifies PE invariants across all three shipped binaries in `dir`:
/// - `version.dll` exports exactly the 17 `System32\version.dll` forwards at
///   ordinals 1..=17 plus `eu4_harmony_proxy_interface` (never `DllMain`), and
///   embeds `ProductName = "Harmony"` with an independent `ProxyRevision >= 2`;
/// - `eu4_harmony_core.dll` exports only `eu4_harmony_bootstrap` (at the end of
///   `.text`, with no unrelated `.pdata` function after it) and `eu4h_jump_stubs`
///   (outside `.text`), so crash stacks without a PDB do not misattribute frames
///   to an exported symbol plus a multi-megabyte offset, and neither statically
///   imports nor delay-loads `dbghelp.dll`;
/// - every shipped binary's CodeView RSDS PDB path (when present) is a bare
///   filename without build-machine directory separators.
pub fn verify_shipped_binaries(dir: &Path) -> Result<()> {
    let shipped = [GAME_FILES[0].0, GAME_FILES[1].0, TOOL.0];
    for name in shipped {
        let path = dir.join(name);
        verify_one_binary(name, &path)?;
    }
    Ok(())
}

/// Verifies PE invariants for the two framework DLLs unpacked in their
/// archive/Workshop layout (`version.dll`, `eu4-harmony\eu4_harmony_core.dll`).
pub fn verify_framework_layout_binaries(root: &Path) -> Result<()> {
    for (name, rel) in GAME_FILES {
        verify_one_binary(name, &root.join(rel))?;
    }
    Ok(())
}

fn verify_one_binary(name: &str, path: &Path) -> Result<()> {
    let bytes = fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let has_proxy_marker = name == "version.dll" && eu4_harmony_folders::is_harmony_proxy(&bytes);
    let image = PeImage::from_file(bytes).ok_or_else(|| format!("{} is not a valid PE64 image", path.display()))?;
    verify_pdb_paths(name, &image)?;
    if name == "version.dll" {
        if !has_proxy_marker {
            return Err(format!("{name}: missing eu4_harmony_bootstrap load path (check .CRT$XCU registration was not stripped)"));
        }
        verify_proxy_image(name, &image)?;
        verify_proxy_version_resource(name, path)?;
    } else if name == "eu4_harmony_core.dll" {
        verify_core_image(name, &image)?;
    }
    Ok(())
}

fn verify_proxy_image(name: &str, image: &PeImage) -> Result<()> {
    const EXPECTED_FORWARDS: [(&str, u32); 17] = [
        ("GetFileVersionInfoA", 1),
        ("GetFileVersionInfoByHandle", 2),
        ("GetFileVersionInfoExA", 3),
        ("GetFileVersionInfoExW", 4),
        ("GetFileVersionInfoSizeA", 5),
        ("GetFileVersionInfoSizeExA", 6),
        ("GetFileVersionInfoSizeExW", 7),
        ("GetFileVersionInfoSizeW", 8),
        ("GetFileVersionInfoW", 9),
        ("VerFindFileA", 10),
        ("VerFindFileW", 11),
        ("VerInstallFileA", 12),
        ("VerInstallFileW", 13),
        ("VerLanguageNameA", 14),
        ("VerLanguageNameW", 15),
        ("VerQueryValueA", 16),
        ("VerQueryValueW", 17),
    ];
    let exports = image.exports();
    if exports.iter().any(|e| e.name.eq_ignore_ascii_case("DllMain")) {
        return Err(format!("{name}: DllMain must not appear in the PE export table"));
    }
    let mut actual: Vec<(&str, u32)> = exports.iter().map(|e| (e.name.as_str(), e.ordinal)).collect();
    actual.sort_by_key(|&(_, ord)| ord);
    let mut expected: Vec<(&str, u32)> = EXPECTED_FORWARDS.to_vec();
    expected.push(("eu4_harmony_proxy_interface", 18));
    if actual != expected {
        return Err(format!("{name}: unexpected exports {actual:?}, expected {expected:?}"));
    }
    Ok(())
}

fn verify_proxy_version_resource(name: &str, path: &Path) -> Result<()> {
    let product = eu4_harmony_folders::peer_loaders::read_product_name(path);
    if product.as_deref() != Some(eu4_harmony_folders::peer_loaders::HARMONY_PRODUCT_NAME) {
        return Err(format!("{name}: VS_VERSION_INFO ProductName is {product:?}, expected {:?}", eu4_harmony_folders::peer_loaders::HARMONY_PRODUCT_NAME));
    }
    let revision = eu4_harmony_folders::peer_loaders::read_proxy_revision(path);
    if !revision.is_some_and(|r| r >= 2) {
        return Err(format!("{name}: VS_VERSION_INFO ProxyRevision is {revision:?}, expected an integer >= 2"));
    }
    Ok(())
}

fn verify_pdb_paths(name: &str, image: &PeImage) -> Result<()> {
    for pdb in image.pdb_paths() {
        if pdb.contains('\\') || pdb.contains('/') {
            return Err(format!("{name}: RSDS PDB path {pdb:?} leaks a directory path (expected bare filename from /PDBALTPATH:%_PDB%)"));
        }
    }
    Ok(())
}

fn verify_core_image(name: &str, image: &PeImage) -> Result<()> {
    const EXPECTED_EXPORTS: [&str; 2] = ["eu4_harmony_bootstrap", "eu4h_jump_stubs"];
    let mut exports: Vec<(String, u32)> = image.exports().into_iter().map(|e| (e.name, e.rva)).collect();
    exports.sort_by(|a, b| a.0.cmp(&b.0));
    let names: Vec<&str> = exports.iter().map(|(n, _)| n.as_str()).collect();
    if names != EXPECTED_EXPORTS {
        return Err(format!("{name}: unexpected exports {names:?}, expected {EXPECTED_EXPORTS:?}"));
    }
    let text = image.section_bounds(b".text").ok_or_else(|| format!("{name}: missing .text section"))?;
    let bootstrap_rva = exports[0].1;
    let stubs_rva = exports[1].1;
    if !text.contains(&bootstrap_rva) {
        return Err(format!("{name}: eu4_harmony_bootstrap ({bootstrap_rva:#x}) is outside .text ({:#x}..{:#x})", text.start, text.end));
    }
    if text.contains(&stubs_rva) {
        return Err(format!("{name}: eu4h_jump_stubs ({stubs_rva:#x}) must not sit inside .text ({:#x}..{:#x})", text.start, text.end));
    }
    let pdata = ExceptionTable::from_image(image).ok_or_else(|| format!("{name}: unreadable .pdata exception table"))?;
    for entry in pdata.entries() {
        if text.contains(&entry.begin) && entry.end > bootstrap_rva && entry.primary != bootstrap_rva {
            return Err(format!(
                "{name}: function {:#x}..{:#x} (primary {:#x}) lies at or after eu4_harmony_bootstrap ({bootstrap_rva:#x})",
                entry.begin, entry.end, entry.primary
            ));
        }
    }
    if image.import_dlls().iter().any(|dll| dll.eq_ignore_ascii_case("dbghelp.dll"))
        || image.delay_import_dlls().iter().any(|dll| dll.eq_ignore_ascii_case("dbghelp.dll"))
    {
        return Err(format!("{name}: must not import or delay-load dbghelp.dll"));
    }
    Ok(())
}

/// The framework package's source paths paired with their paths inside the
/// archive: built binaries from `from` and bundled fonts from `fonts`.
fn framework_entries(from: &Path, fonts: &Path) -> Vec<(PathBuf, &'static str)> {
    GAME_FILES.into_iter().map(|(name, rel)| (from.join(name), rel)).chain(BUNDLED_FONTS.into_iter().map(|(name, rel)| (fonts.join(name), rel))).collect()
}

/// Packs the two independent products. Check all inputs before replacing
/// either output, and leave release.json from release-check alone.
fn pack_from(from: &Path, fonts: &Path, out: &Path, version: &str) -> Result<()> {
    let framework_files = framework_entries(from, fonts);
    let cli_files = [(from.join(TOOL.0), TOOL.1)];
    for (source, _) in framework_files.iter().chain(&cli_files) {
        if !source.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
            return Err(format!("missing or empty {}", source.display()));
        }
    }
    create_dir(out)?;
    let (framework, cli) = crate::release::artifact_names(version);
    pack_archive(&out.join("framework"), &out.join(framework), &framework_files)?;
    pack_archive(&out.join("cli"), &out.join(cli), &cli_files)
}

pub(super) fn tar() -> std::process::Command {
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("System32");
    std::process::Command::new(system.join("tar.exe"))
}

fn pack_archive(folder: &Path, zip: &Path, files: &[(PathBuf, &str)]) -> Result<()> {
    if folder.exists() {
        fs::remove_dir_all(folder).map_err(|e| format!("cannot remove {}: {e}", folder.display()))?;
    }
    if zip.exists() {
        remove_file(zip)?;
    }
    for (source, relative) in files {
        let to = folder.join(relative);
        create_dir(to.parent().expect("a file's folder"))?;
        copy(source, &to)?;
    }
    let mut archive = tar();
    archive.arg("-a").arg("-c").arg("-f").arg(zip).arg("-C").arg(folder);
    // Explicit file names prevent an unrelated file or an old CLI from
    // being included through a recursively archived folder.
    archive.args(files.iter().map(|(_, relative)| *relative));
    run(archive, "tar")?;
    verify_archive(zip, files)?;
    println!("packed: {}", zip.display());
    Ok(())
}

/// Check the actual archive's file set and bytes, not just the staging
/// folder. This is local validation, not a published checksum deliverable.
fn verify_archive(zip: &Path, files: &[(PathBuf, &str)]) -> Result<()> {
    let listing = tar().arg("-t").arg("-f").arg(zip).output().map_err(|e| format!("cannot list {}: {e}", zip.display()))?;
    if !listing.status.success() {
        return Err(format!("cannot list {}: {}", zip.display(), String::from_utf8_lossy(&listing.stderr).trim()));
    }
    let mut actual: Vec<String> = String::from_utf8_lossy(&listing.stdout).lines().map(|line| line.replace('\\', "/")).collect();
    let mut expected: Vec<String> = files.iter().map(|(_, relative)| relative.replace('\\', "/")).collect();
    actual.sort();
    expected.sort();
    if actual != expected {
        return Err(format!("{} has unexpected contents: {actual:?}, expected {expected:?}", zip.display()));
    }
    for (source, relative) in files {
        let extracted = tar()
            .arg("-x")
            .arg("-O")
            .arg("-f")
            .arg(zip)
            .arg(relative.replace('\\', "/"))
            .output()
            .map_err(|e| format!("cannot check {relative} in {}: {e}", zip.display()))?;
        let original = fs::read(source).map_err(|e| format!("cannot read {}: {e}", source.display()))?;
        if !extracted.status.success() || extracted.stdout != original {
            return Err(format!("{relative} in {} differs from the player build", zip.display()));
        }
    }
    Ok(())
}

fn unique_old_proxy_path(root: &Path) -> PathBuf {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let seq = RETIRE_SEQ.fetch_add(1, Ordering::Relaxed);
    root.join(format!("{OLD_PROXY}{}-{stamp}-{seq}", std::process::id()))
}

/// Removes our `version.dll` at `proxy` from the game folder `root`, or,
/// while a test game has it loaded, moves it aside for a later install.
fn retire(proxy: &Path, root: &Path) -> Result<()> {
    if fs::remove_file(proxy).is_ok() {
        return Ok(());
    }
    let aside = unique_old_proxy_path(root);
    rename(proxy, &aside)?;
    println!("moved {} to {}: a test game has it loaded; a later install removes it", proxy.display(), aside.display());
    Ok(())
}

/// Removes retired and staged `version.dll` files in the game folder `root`
/// that no game has loaded any more.
fn remove_old_proxies(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if (name.starts_with(OLD_PROXY) || name.starts_with(eu4_harmony_folders::NEW_PROXY_PREFIX)) && fs::remove_file(entry.path()).is_ok() {
            println!("removed {}", entry.path().display());
        }
    }
}

fn create_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    fs::copy(from, to).map(drop).map_err(|e| format!("cannot copy {} to {}: {e}", from.display(), to.display()))
}

fn rename(from: &Path, to: &Path) -> Result<()> {
    fs::rename(from, to).map_err(|e| format!("cannot move {} to {}: {e}", from.display(), to.display()))
}

fn remove_file(path: &Path) -> Result<()> {
    fs::remove_file(path).map_err(|e| format!("cannot remove {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::{
        Foundation::FreeLibrary,
        System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_AS_IMAGE_RESOURCE},
    };

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("eu4h-install-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A build output whose proxy is Windows' own `version.dll` with
    /// `extra` and our mark after its image, so that it loads and is ours.
    fn build_output(dir: &Path, extra: &[u8]) {
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("version.dll");
        let mut proxy = fs::read(system).unwrap();
        proxy.extend_from_slice(extra);
        proxy.extend_from_slice(b"eu4_harmony_bootstrap");
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("version.dll"), proxy).unwrap();
        fs::write(dir.join("eu4_harmony_core.dll"), extra).unwrap();
        fs::write(dir.join("eu4-harmony.exe"), extra).unwrap();
    }

    /// The game folder's `version.dll` mapped as a loaded DLL is, as a test
    /// game holds it.
    fn load(path: &Path) -> *mut std::ffi::c_void {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let module = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_AS_IMAGE_RESOURCE) };
        assert!(!module.is_null(), "cannot load {}", path.display());
        module
    }

    fn bundled_fonts(dir: &Path, tag: &[u8]) {
        fs::create_dir_all(dir).unwrap();
        for (name, _) in BUNDLED_FONTS {
            let mut bytes = tag.to_vec();
            bytes.extend_from_slice(name.as_bytes());
            fs::write(dir.join(name), bytes).unwrap();
        }
    }

    #[test]
    fn packages_keep_framework_and_cli_separate_and_preserve_release_metadata() {
        let dir = scratch("packages");
        let from = dir.join("build");
        let fonts = dir.join("fonts");
        let out = dir.join("dist");
        build_output(&from, b"release bytes");
        bundled_fonts(&fonts, b"font:");
        create_dir(&out.join("framework")).unwrap();
        fs::write(out.join("framework").join("dev.toml"), "obsolete").unwrap();
        fs::write(out.join("release.json"), "metadata").unwrap();
        pack_from(&from, &fonts, &out, "0.2.0").unwrap();
        assert!(!out.join("framework").join("dev.toml").exists());
        assert!(!out.join("framework").join("eu4-harmony.exe").exists());
        assert!(!out.join("framework").join("eu4-harmony").join("eu4-harmony.exe").exists());
        assert!(!out.join("cli").join("version.dll").exists());
        assert!(!out.join("cli").join("eu4-harmony").exists());
        assert_eq!(fs::read(out.join("cli").join("eu4-harmony.exe")).unwrap(), b"release bytes");
        assert_eq!(fs::read_to_string(out.join("release.json")).unwrap(), "metadata");
        let (framework, cli) = crate::release::artifact_names("0.2.0");
        let fw_entries = framework_entries(&from, &fonts);
        assert!(
            fw_entries.iter().all(|(_, rel)| !rel.to_ascii_lowercase().ends_with(".exe")),
            "the framework package and Workshop item must hold no executable"
        );
        let cli_entries = [(from.join(TOOL.0), TOOL.1)];
        verify_archive(&out.join(&framework), &fw_entries).unwrap();
        verify_archive(&out.join(&cli), &cli_entries).unwrap();
        fs::write(from.join("eu4-harmony.exe"), b"changed").unwrap();
        assert!(verify_archive(&out.join(cli), &cli_entries).unwrap_err().contains("differs from"));
        fs::remove_file(from.join("eu4-harmony.exe")).unwrap();
        assert!(pack_from(&from, &fonts, &out, "0.2.0").unwrap_err().contains("missing or empty"));
        assert!(out.join(&framework).is_file(), "missing input does not delete a previous package");
        fs::write(from.join("eu4-harmony.exe"), b"release bytes").unwrap();
        fs::remove_file(fonts.join(BUNDLED_FONTS[0].0)).unwrap();
        assert!(pack_from(&from, &fonts, &out, "0.2.0").unwrap_err().contains("missing or empty"));
        fs::remove_dir_all(dir).unwrap();
    }

    /// While a test game has the proxy loaded, an install of the same proxy
    /// leaves it alone, one of another moves it aside, and a later install
    /// removes it once no game has it.
    #[test]
    fn installs_beside_a_loaded_proxy() {
        let dir = scratch("loaded");
        let (first, second, fonts, root) = (dir.join("first"), dir.join("second"), dir.join("fonts"), dir.join("game"));
        build_output(&first, b"first");
        build_output(&second, b"second");
        bundled_fonts(&fonts, b"ttf:");
        fs::create_dir_all(root.join("eu4-harmony").join("fonts")).unwrap();
        let obsolete_license = root.join("eu4-harmony").join("fonts").join("LICENSE-HarmonySerifSC.txt");
        fs::write(&obsolete_license, b"obsolete").unwrap();
        let obsolete_crash_helper = root.join("eu4-harmony").join("eu4_harmony_crash_dumps.dll");
        fs::write(&obsolete_crash_helper, b"obsolete").unwrap();
        let options = dir.join("no-dev.toml");
        install_from(&first, &fonts, &options, &root).unwrap();
        assert!(!obsolete_license.exists(), "obsolete HarmonySerifSC license is removed on install");
        assert!(!obsolete_crash_helper.exists(), "obsolete crash helper DLL is removed on install");
        for (name, to) in BUNDLED_FONTS {
            assert_eq!(fs::read(root.join(to)).unwrap(), fs::read(fonts.join(name)).unwrap());
        }

        let module = load(&root.join("version.dll"));
        assert!(fs::remove_file(root.join("version.dll")).is_err(), "a loaded DLL cannot be removed");
        install_from(&first, &fonts, &options, &root).unwrap();
        install_from(&second, &fonts, &options, &root).unwrap();
        assert_eq!(fs::read(root.join("version.dll")).unwrap(), fs::read(second.join("version.dll")).unwrap());
        assert_eq!(fs::read(root.join("eu4-harmony").join("eu4_harmony_core.dll")).unwrap(), b"second");
        let old = || fs::read_dir(&root).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(OLD_PROXY)).count();
        assert_eq!(old(), 1, "the loaded proxy waits aside");
        remove_old_proxies(&root);
        assert_eq!(old(), 1, "it stays while loaded");

        unsafe { FreeLibrary(module) };
        remove_old_proxies(&root);
        assert_eq!(old(), 0, "a later install removes it");
        assert!(!root.join(KEPT_PROXY).exists(), "our own proxy is not kept as a foreign one");
        assert!(!root.join(TOOL.1).exists(), "the command line tool is not installed");
        let _ = fs::remove_dir_all(dir);
    }

    /// Patches the UTF-16LE `ProductName` inside a copy of System32's
    /// `version.dll` for testing peer-loader coexistence during install/uninstall.
    fn peer_dll(product_name: &str, tag: &[u8]) -> Vec<u8> {
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("version.dll");
        let mut bytes = fs::read(&system).unwrap();
        let original = eu4_harmony_folders::peer_loaders::read_product_name(&system).unwrap();
        let orig_u16: Vec<u16> = original.encode_utf16().collect();
        let orig_bytes: Vec<u8> = orig_u16.iter().flat_map(|u| u.to_le_bytes()).collect();
        let new_u16: Vec<u16> = product_name.encode_utf16().collect();
        let pos = bytes.windows(orig_bytes.len()).position(|w| w == orig_bytes.as_slice()).unwrap();
        for i in 0..orig_u16.len() {
            let unit = new_u16.get(i).copied().unwrap_or(0);
            bytes[pos + i * 2..pos + i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
        }
        bytes.extend_from_slice(tag);
        bytes
    }

    #[test]
    fn install_renames_peer_loader_by_product_name_and_uninstall_cleans_only_harmony() {
        let dir = scratch("peer-coexist");
        let (out, fonts, root) = (dir.join("out"), dir.join("fonts"), dir.join("game"));
        build_output(&out, b"harmony");
        bundled_fonts(&fonts, b"ttf:");
        fs::create_dir_all(&root).unwrap();
        let options = dir.join("no-dev.toml");

        // Pre-existing peer loader with ProductName "Alpha" is renamed to version.dll.alpha.
        let alpha_v1 = peer_dll("Alpha", b"v1");
        fs::write(root.join("version.dll"), &alpha_v1).unwrap();
        install_from(&out, &fonts, &options, &root).unwrap();
        assert_eq!(fs::read(root.join("version.dll.alpha")).unwrap(), alpha_v1);
        assert!(ours(&root.join("version.dll")));
        assert!(!root.join(KEPT_PROXY).exists());

        // Switching back to Alpha v2 and re-installing replaces the older version.dll.alpha.
        let alpha_v2 = peer_dll("Alpha", b"v2");
        fs::write(root.join("version.dll"), &alpha_v2).unwrap();
        install_from(&out, &fonts, &options, &root).unwrap();
        assert_eq!(fs::read(root.join("version.dll.alpha")).unwrap(), alpha_v2);

        // When Alpha is active and Harmony is renamed to version.dll.harmony,
        // uninstall removes Harmony's backup and folder while leaving Alpha intact.
        let peer = eu4_harmony_folders::peer_loaders::discover(&root).pop().unwrap();
        eu4_harmony_folders::peer_loaders::swap_to_peer(&root, &peer).unwrap();
        assert!(root.join("version.dll.harmony").is_file());
        uninstall_in(&root).unwrap();
        assert!(!root.join("version.dll.harmony").exists());
        assert!(!root.join("eu4-harmony").exists());
        assert_eq!(fs::read(root.join("version.dll")).unwrap(), alpha_v2);
        let _ = fs::remove_dir_all(dir);
    }

    fn synthetic_core_pe(exports: &[(&str, u32)], pdata: &[(u32, u32)], pdb_path: Option<&str>, static_dll: Option<&str>, delay_dll: Option<&str>) -> PeImage {
        let write_u16 = |buf: &mut [u8], at: usize, v: u16| buf[at..at + 2].copy_from_slice(&v.to_le_bytes());
        let write_u32 = |buf: &mut [u8], at: usize, v: u32| buf[at..at + 4].copy_from_slice(&v.to_le_bytes());
        let mut file = vec![0u8; 0x2000];
        file[0..2].copy_from_slice(b"MZ");
        let pe = 0x80usize;
        write_u32(&mut file, 0x3c, pe as u32);
        file[pe..pe + 4].copy_from_slice(b"PE\0\0");
        write_u16(&mut file, pe + 4, 0x8664);
        write_u16(&mut file, pe + 6, 5);
        write_u16(&mut file, pe + 20, 0xf0);
        let opt = pe + 24;
        write_u16(&mut file, opt, 0x20b);
        write_u32(&mut file, opt + 56, 0x6000);
        write_u32(&mut file, opt + 60, 0x400);
        write_u32(&mut file, opt + 108, 16);
        write_u32(&mut file, opt + 112, 0x4000);
        write_u32(&mut file, opt + 116, 0xa00);
        if static_dll.is_some() {
            write_u32(&mut file, opt + 112 + 8, 0x2100);
            write_u32(&mut file, opt + 116 + 8, 40);
        }
        write_u32(&mut file, opt + 112 + 3 * 8, 0x3000);
        write_u32(&mut file, opt + 116 + 3 * 8, (pdata.len() * 12) as u32);
        if pdb_path.is_some() {
            write_u32(&mut file, opt + 112 + 6 * 8, 0x2080);
            write_u32(&mut file, opt + 116 + 6 * 8, 28);
        }
        if delay_dll.is_some() {
            write_u32(&mut file, opt + 112 + 13 * 8, 0x2130);
            write_u32(&mut file, opt + 116 + 13 * 8, 64);
        }
        let sections: [([u8; 8], u32, u32, u32, u32); 5] = [
            (*b".text\0\0\0", 0x400, 0x1000, 0x200, 0x400),
            (*b".rdata\0\0", 0x200, 0x2000, 0x200, 0x600),
            (*b".pdata\0\0", 0x100, 0x3000, 0x200, 0x800),
            (*b".edata\0\0", 0xa00, 0x4000, 0xa00, 0xa00),
            (*b".data\0\0\0", 0x200, 0x5000, 0x200, 0x1400),
        ];
        for (i, (name, vsize, rva, rsize, raw)) in sections.into_iter().enumerate() {
            let s = opt + 0xf0 + 40 * i;
            file[s..s + 8].copy_from_slice(&name);
            write_u32(&mut file, s + 8, vsize);
            write_u32(&mut file, s + 12, rva);
            write_u32(&mut file, s + 16, rsize);
            write_u32(&mut file, s + 20, raw);
        }
        // Minimal non-chained UNWIND_INFO at .rdata RVA 0x2000 (file 0x600).
        file[0x600..0x604].copy_from_slice(&[1, 0, 0, 0]);
        for (i, &(begin, end)) in pdata.iter().enumerate() {
            let o = 0x800 + 12 * i;
            write_u32(&mut file, o, begin);
            write_u32(&mut file, o + 4, end);
            write_u32(&mut file, o + 8, 0x2000);
        }
        let n = exports.len() as u32;
        write_u32(&mut file, 0xa00 + 16, 1);
        write_u32(&mut file, 0xa00 + 20, n);
        write_u32(&mut file, 0xa00 + 24, n);
        write_u32(&mut file, 0xa00 + 28, 0x4040);
        write_u32(&mut file, 0xa00 + 32, 0x4100);
        write_u32(&mut file, 0xa00 + 36, 0x41c0);
        let mut str_off = 0x240usize;
        for (i, &(name, rva)) in exports.iter().enumerate() {
            write_u32(&mut file, 0xa40 + 4 * i, rva);
            write_u32(&mut file, 0xb00 + 4 * i, 0x4000 + str_off as u32);
            write_u16(&mut file, 0xbc0 + 2 * i, i as u16);
            file[0xa00 + str_off..0xa00 + str_off + name.len()].copy_from_slice(name.as_bytes());
            str_off += name.len() + 1;
        }
        if let Some(pdb) = pdb_path {
            let bytes = pdb.as_bytes();
            write_u32(&mut file, 0x680 + 12, 2);
            write_u32(&mut file, 0x680 + 16, (24 + bytes.len() + 1) as u32);
            write_u32(&mut file, 0x680 + 20, 0x20b0);
            write_u32(&mut file, 0x680 + 24, 0x6b0);
            file[0x6b0..0x6b4].copy_from_slice(b"RSDS");
            file[0x6b0 + 24..0x6b0 + 24 + bytes.len()].copy_from_slice(bytes);
        }
        if let Some(dll) = static_dll {
            write_u32(&mut file, 0x700 + 12, 0x2180);
            file[0x780..0x780 + dll.len()].copy_from_slice(dll.as_bytes());
        }
        if let Some(dll) = delay_dll {
            write_u32(&mut file, 0x730 + 4, 0x21b0);
            file[0x7b0..0x7b0 + dll.len()].copy_from_slice(dll.as_bytes());
        }
        PeImage::from_file(file).unwrap()
    }

    #[test]
    fn verify_core_image_and_pdb_paths_enforce_export_tail_no_dbghelp_and_rsds_invariants() {
        let valid_exports = [("eu4_harmony_bootstrap", 0x1300), ("eu4h_jump_stubs", 0x5010)];
        let valid_pdata = [(0x1000, 0x1200), (0x1300, 0x1320)];
        let valid = synthetic_core_pe(&valid_exports, &valid_pdata, Some("eu4_harmony_core.pdb"), Some("kernel32.dll"), None);
        verify_core_image("eu4_harmony_core.dll", &valid).unwrap();
        verify_pdb_paths("eu4_harmony_core.dll", &valid).unwrap();

        let extra_export = synthetic_core_pe(
            &[("eu4_harmony_bootstrap", 0x1300), ("eu4h_jump_stubs", 0x5010), ("eu4h_resolve_stub", 0x1100)],
            &valid_pdata,
            None,
            Some("kernel32.dll"),
            None,
        );
        assert!(verify_core_image("eu4_harmony_core.dll", &extra_export).unwrap_err().contains("unexpected exports"));

        let code_after_bootstrap = synthetic_core_pe(
            &[("eu4_harmony_bootstrap", 0x1200), ("eu4h_jump_stubs", 0x5010)],
            &[(0x1000, 0x1100), (0x1200, 0x1220), (0x1280, 0x1300)],
            None,
            Some("kernel32.dll"),
            None,
        );
        assert!(verify_core_image("eu4_harmony_core.dll", &code_after_bootstrap).unwrap_err().contains("lies at or after eu4_harmony_bootstrap"));

        let static_dbghelp = synthetic_core_pe(&valid_exports, &valid_pdata, None, Some("dbghelp.dll"), None);
        assert!(verify_core_image("eu4_harmony_core.dll", &static_dbghelp).unwrap_err().contains("must not import or delay-load dbghelp.dll"));

        let delay_dbghelp = synthetic_core_pe(&valid_exports, &valid_pdata, None, Some("kernel32.dll"), Some("dbghelp.dll"));
        assert!(verify_core_image("eu4_harmony_core.dll", &delay_dbghelp).unwrap_err().contains("must not import or delay-load dbghelp.dll"));

        let leaked_pdb = synthetic_core_pe(&valid_exports, &[(0x1000, 0x1200)], Some(r"C:\Users\dev\target\eu4_harmony_core.pdb"), Some("kernel32.dll"), None);
        assert!(verify_pdb_paths("eu4_harmony_core.dll", &leaked_pdb).unwrap_err().contains("leaks a directory path"));
    }

    #[test]
    fn verify_proxy_image_rejects_dllmain_and_enforces_exact_exports() {
        let valid_exports: Vec<(&str, u32)> = [
            "GetFileVersionInfoA",
            "GetFileVersionInfoByHandle",
            "GetFileVersionInfoExA",
            "GetFileVersionInfoExW",
            "GetFileVersionInfoSizeA",
            "GetFileVersionInfoSizeExA",
            "GetFileVersionInfoSizeExW",
            "GetFileVersionInfoSizeW",
            "GetFileVersionInfoW",
            "VerFindFileA",
            "VerFindFileW",
            "VerInstallFileA",
            "VerInstallFileW",
            "VerLanguageNameA",
            "VerLanguageNameW",
            "VerQueryValueA",
            "VerQueryValueW",
            "eu4_harmony_proxy_interface",
        ]
        .into_iter()
        .enumerate()
        .map(|(i, name)| (name, 0x1000 + (i as u32) * 0x10))
        .collect();
        let valid = synthetic_core_pe(&valid_exports, &[(0x1000, 0x1200)], Some("version.pdb"), None, None);
        verify_proxy_image("version.dll", &valid).unwrap();

        let mut with_dllmain = valid_exports.clone();
        with_dllmain.push(("DllMain", 0x1200));
        let bad_dllmain = synthetic_core_pe(&with_dllmain, &[(0x1000, 0x1200)], None, None, None);
        assert!(verify_proxy_image("version.dll", &bad_dllmain).unwrap_err().contains("DllMain"));

        let missing = synthetic_core_pe(&valid_exports[..17], &[(0x1000, 0x1200)], None, None, None);
        assert!(verify_proxy_image("version.dll", &missing).unwrap_err().contains("unexpected exports"));
    }
}
