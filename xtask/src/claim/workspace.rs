//! Local-substitutable test-game workspace module (`TestGameFolder`).
//!
//! Owns every filesystem operation inside a claim's directory: synthetic user
//! folder creation (using `core/base::settings::Settings` as the single source
//! of truth for default framework settings), `prepare_start` staging of core
//! binaries/fonts/options/player settings/saves/mods, `CLAIM_MODS_MARKER`
//! safety checks, log/crash archival on release, leftover detection, and old
//! `kept\` expiration. All external paths arrive explicitly via
//! [`WorkspaceSources`] so the entire workflow is verified end-to-end against
//! real temporary directories.
use super::course::Starting;
use super::machine::Kept;
use super::record::{GameEnd, Process, State};
use crate::Result;
use eu4_harmony_core_base::lang::Language;
use eu4_harmony_core_base::settings::Settings;
use eu4_harmony_folders::UserFolder;
use eu4_harmony_manifest::{Descriptor, Playset};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Minimal clean game settings for isolated test games (1920x1080 borderless
/// English with compressed autosaves; never fullscreen so hidden starts work).
const CLEAN_GAME_SETTINGS: &str = "\
force_pow2_textures=no
language=\"l_english\"
compress_autosave=yes
graphics={
\tsize={
\t\tx=1920
\t\ty=1080
\t}
\tmin_gui={
\t\tx=1280
\t\ty=720
\t}
\trefreshRate=60
\tfullScreen=no
\tborderless=yes
}
";

/// A `kept\` older than this goes at the next claim.
const KEEP_DAYS: u64 = 7;
/// The record of how a claim's games ended, a line each.
pub(super) const ENDS: &str = "game-ends.tsv";
/// What the release leaves for `follow.exe`, which ends when it sees it.
pub(super) const RELEASED: &str = "released";
/// What `follow.exe` leaves once it holds the game it follows.
pub(super) const FOLLOWING: &str = "following";
/// How long directory removal retries after a game exits if Windows or
/// antivirus briefly holds a handle on a just-closed file.
const REMOVE_RETRY: Duration = Duration::from_secs(5);
/// Ownership marker inside a claim's private `user\mod` directory, so removal
/// refuses any non-claim `mod` folder that is not an older claim's junction.
const CLAIM_MODS_MARKER: &str = ".harmony-claim-mods";
/// The folder of a claim's test mods, beside its user folder.
const TEST_MODS: &str = "test-mods";
/// Optional game settings companion files copied alongside `settings.txt`
/// when `--player-settings` is given.
const PLAYER_GAME_SETTINGS_EXTRAS: [&str; 4] = ["gameplaysettings.txt", "messagetypes_custom.txt", "shortcuts.txt", "pdx_settings.txt"];

/// External source paths supplied to [`TestGameFolder::prepare_start`].
pub(super) struct WorkspaceSources {
    pub(super) built: PathBuf,
    pub(super) fonts: PathBuf,
    pub(super) repo_dev_toml: PathBuf,
    pub(super) dev_saves: PathBuf,
    pub(super) player_user: Option<UserFolder>,
}

/// One claim's on-disk workspace (`<claims>/<stamp>-<owner>/`).
pub(super) struct TestGameFolder {
    folder: PathBuf,
}

impl TestGameFolder {
    pub(super) fn new(folder: impl Into<PathBuf>) -> Self {
        Self { folder: folder.into() }
    }

    #[cfg(test)]
    pub(super) fn path(&self) -> &Path {
        &self.folder
    }

    /// Creates a pure synthetic `user/` folder with clean game settings,
    /// current default framework settings from `core/base`, an empty playset,
    /// and a marked private `mod/` folder.
    pub(super) fn init_synthetic(&self, claims_root: Option<&Path>) -> Result<()> {
        if let Some(claims) = claims_root {
            forget_old(claims);
        }
        make_user_folder(&self.folder.join("user"))
    }

    /// Stages the core DLL (or corrupt-core probe payload), optional crash-dump
    /// helper, bundled fonts, `dev.toml`, optional player settings/playset,
    /// saves, and test mods inside this claim's folder; returns the core path.
    pub(super) fn prepare_start(&self, sources: &WorkspaceSources, starting: &Starting, mut say: impl FnMut(&str)) -> Result<PathBuf> {
        let core = self.folder.join("core");
        fs::create_dir_all(&core).map_err(|e| format!("cannot make {}: {e}", core.display()))?;
        let build = starting.build.as_deref().unwrap_or(&sources.built);
        let corrupt = core.join("corrupt_eu4_harmony_core.dll");
        let dll = if starting.corrupt_core {
            // Non-PE payload carrying the client preflight marker strings so
            // `eu4.exe` launches and `version.dll` exercises its live
            // LoadLibraryExW failure + unattended exit path.
            fs::write(&corrupt, b"QA_CORRUPT_CORE serving the test game's own pipe -harmony_hidden -harmony_mute\n")
                .map_err(|e| format!("cannot write {}: {e}", corrupt.display()))?;
            corrupt
        } else {
            remove_file(&corrupt)?;
            let dll = core.join("eu4_harmony_core.dll");
            copy(&build.join("eu4_harmony_core.dll"), &dll)?;
            dll
        };
        remove_file(&core.join("eu4_harmony_crash_dumps.dll"))?;
        remove_file(&core.join("eu4-harmony-dump-writer.exe"))?;
        let core_fonts = core.join("fonts");
        fs::create_dir_all(&core_fonts).map_err(|e| format!("cannot make {}: {e}", core_fonts.display()))?;
        for (name, _) in crate::files::BUNDLED_FONTS {
            copy(&sources.fonts.join(name), &core_fonts.join(name))?;
        }
        if let Some(text) = &starting.options {
            fs::write(core.join("dev.toml"), text).map_err(|e| format!("cannot write {}: {e}", core.join("dev.toml").display()))?;
        } else if sources.repo_dev_toml.is_file() {
            copy(&sources.repo_dev_toml, &core.join("dev.toml"))?;
        } else {
            remove_file(&core.join("dev.toml"))?;
        }
        let test_user = UserFolder::new(self.folder.join("user"));
        let need_player_playset = starting.player_playset && !starting.preserve_dlc_load;
        if starting.player_settings {
            let player = sources.player_user.as_ref().ok_or("player user folder not resolved for --player-settings")?;
            apply_player_game_settings(player, &test_user, !starting.visible)?;
        } else if !starting.preserve_settings {
            write_clean_game_settings(&test_user)?;
        }
        if starting.player_framework_settings {
            let player = sources.player_user.as_ref().ok_or("player user folder not resolved for --player-framework-settings")?;
            apply_player_framework_settings(player, &test_user)?;
        } else if !starting.preserve_settings {
            write_clean_framework_settings(&test_user)?;
        }
        copy_saves(&sources.dev_saves, &test_user.save_games(), &starting.saves)?;
        if !starting.preserve_dlc_load {
            let player_playset =
                if need_player_playset { Some(sources.player_user.as_ref().ok_or("player user folder not resolved for --player-playset")?) } else { None };
            place_mods(&self.folder, player_playset, &starting.mods, &mut say)?;
        }
        Ok(dll)
    }

    pub(super) fn mark_released(&self) {
        let _ = fs::write(self.folder.join(RELEASED), "");
    }

    pub(super) fn ends(&self) -> Vec<GameEnd> {
        fs::read_to_string(self.folder.join(ENDS)).map(|text| text.lines().filter_map(GameEnd::from_line).collect()).unwrap_or_default()
    }

    pub(super) fn record_end(&self, game: Process, seen: String, code: u32) {
        let end = GameEnd { game, seen, code };
        use std::io::Write;
        if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(self.folder.join(ENDS)) {
            let _ = writeln!(file, "{}", end.to_line());
        }
    }

    /// Archives logs, crashes, and exit records into `kept\` and deletes the
    /// remaining runtime directories/files; removes the whole folder when
    /// nothing was kept.
    pub(super) fn keep_and_remove(&self) -> Result<Kept> {
        let crashed = keep(&self.folder);
        self.remove_rest()?;
        let any = self.folder.join("kept").is_dir();
        if !any {
            let _ = fs::remove_dir(&self.folder);
        }
        Ok(Kept { any, crashed })
    }

    /// Removes the entire claim folder (verifying `user\mod` ownership first).
    pub(super) fn remove_all(&self) -> Result<()> {
        if !self.folder.exists() {
            return Ok(());
        }
        eu4_harmony_folders::windows_crash_callback::forget(&self.folder.join("core"))?;
        unlink_mods(&self.folder.join("user"))?;
        remove_dir_all_retrying(&self.folder)
    }

    fn remove_rest(&self) -> Result<()> {
        let user = self.folder.join("user");
        eu4_harmony_folders::windows_crash_callback::forget(&self.folder.join("core"))?;
        unlink_mods(&user)?;
        for dir in [user, self.folder.join("core"), self.folder.join(TEST_MODS)] {
            if dir.exists() {
                remove_dir_all_retrying(&dir)?;
            }
        }
        for file in ["follow.exe", RELEASED, ENDS, FOLLOWING] {
            let _ = fs::remove_file(self.folder.join(file));
        }
        Ok(())
    }
}

/// Removes claims' folders whose `kept\` is older than [`KEEP_DAYS`] and that
/// hold no test game's files, and cleans up any exited `follow.exe` left behind
/// by an auto-release.
pub(super) fn forget_old(claims: &Path) {
    let Ok(entries) = fs::read_dir(claims) else { return };
    let limit = Duration::from_secs(KEEP_DAYS * 24 * 3600);
    for entry in entries.flatten() {
        let path = entry.path();
        let only_kept = path.join("kept").is_dir() && !path.join("user").exists() && !path.join("core").exists();
        if !only_kept {
            continue;
        }
        let old = fs::metadata(path.join("kept")).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > limit);
        if old {
            let _ = fs::remove_dir_all(&path);
        } else {
            let _ = fs::remove_file(path.join("follow.exe"));
        }
    }
}

/// Reports any folder under `claims` not referenced by `state` that still
/// contains runtime test-game files (`user` or `core`).
pub(super) fn leftovers(claims: &Path, state: &State) -> Result<Vec<String>> {
    forget_old(claims);
    let mut lines = Vec::new();
    if let Ok(entries) = fs::read_dir(claims) {
        for entry in entries.flatten() {
            let path = entry.path();
            let held = state.claims.iter().any(|c| Path::new(&c.folder) == path);
            if !held && (path.join("user").exists() || path.join("core").exists()) {
                lines.push(format!("a claim's folder no claim refers to, with a test game's files: {}", path.display()));
            }
        }
    }
    Ok(lines)
}

/// Removes `dir`, retrying briefly if Windows or antivirus still holds a
/// handle on a file from a game process that just exited.
fn remove_dir_all_retrying(dir: &Path) -> Result<()> {
    let began = std::time::Instant::now();
    loop {
        match fs::remove_dir_all(dir) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e)
                if began.elapsed() < REMOVE_RETRY
                    && (matches!(e.kind(), std::io::ErrorKind::PermissionDenied) || matches!(e.raw_os_error(), Some(5 | 32 | 33 | 145))) =>
            {
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(e) => return Err(format!("cannot remove {}: {e}", dir.display())),
        }
    }
}

fn remove_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("cannot remove {}: {e}", path.display())),
        _ => Ok(()),
    }
}

pub(super) fn copy(from: &Path, to: &Path) -> Result<()> {
    fs::copy(from, to).map(drop).map_err(|e| format!("cannot copy {} to {}: {e}", from.display(), to.display()))
}

const PLAYER_FRAMEWORK_SETTINGS_EXTRAS: [&str; 2] = ["music.txt", "music-loudness.txt"];

fn write_clean_game_settings(target: &UserFolder) -> Result<()> {
    fs::create_dir_all(target.path()).map_err(|e| format!("cannot make {}: {e}", target.path().display()))?;
    let to = target.path().join("settings.txt");
    fs::write(&to, CLEAN_GAME_SETTINGS).map_err(|e| format!("cannot write {}: {e}", to.display()))?;
    for name in PLAYER_GAME_SETTINGS_EXTRAS {
        remove_file(&target.path().join(name))?;
    }
    Ok(())
}

fn write_clean_framework_settings(target: &UserFolder) -> Result<()> {
    let harmony = target.harmony();
    fs::create_dir_all(&harmony).map_err(|e| format!("cannot make {}: {e}", harmony.display()))?;
    let clean_harmony = Settings::default_for(Language::English).render();
    let to = harmony.join("settings.txt");
    fs::write(&to, clean_harmony).map_err(|e| format!("cannot write {}: {e}", to.display()))?;
    for name in PLAYER_FRAMEWORK_SETTINGS_EXTRAS {
        remove_file(&harmony.join(name))?;
    }
    Ok(())
}

/// Resets both synthetic game settings and synthetic framework settings under
/// `target` to clean defaults and clears any leftover player companion files.
pub(crate) fn reset_synthetic_settings(target: &UserFolder) -> Result<()> {
    write_clean_game_settings(target)?;
    write_clean_framework_settings(target)
}

fn make_user_folder(user: &Path) -> Result<()> {
    reset_synthetic_settings(&UserFolder::new(user.to_path_buf()))?;
    Playset::default().write(&user.join("dlc_load.json"))?;
    init_private_mods(&user.join("mod"))?;
    Ok(())
}

fn init_private_mods(mods: &Path) -> Result<PathBuf> {
    fs::create_dir_all(mods).map_err(|e| format!("cannot make {}: {e}", mods.display()))?;
    let marker = mods.join(CLAIM_MODS_MARKER);
    fs::write(&marker, "").map_err(|e| format!("cannot write {}: {e}", marker.display()))?;
    Ok(mods.to_path_buf())
}

fn plain_path(path: &Path) -> PathBuf {
    match path.canonicalize() {
        Ok(full) => {
            let text = full.to_string_lossy();
            PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text).to_string())
        }
        Err(_) => path.to_path_buf(),
    }
}

fn unlink_mods(user: &Path) -> Result<()> {
    let link = user.join("mod");
    match fs::symlink_metadata(&link) {
        Ok(m) if m.file_type().is_symlink() || is_junction(&link) => {
            fs::remove_dir(&link).map_err(|e| format!("cannot remove the junction {}: {e}", link.display()))
        }
        Ok(_) if link.join(CLAIM_MODS_MARKER).is_file() => Ok(()),
        Ok(_) => Err(format!("{} is no junction or claim mod folder; nothing of the claim's folder was removed", link.display())),
        Err(_) => Ok(()),
    }
}

fn is_junction(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    fs::symlink_metadata(path).is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

fn copy_saves(dev_saves: &Path, to: &Path, saves: &[String]) -> Result<()> {
    if saves.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(to).map_err(|e| format!("cannot make {}: {e}", to.display()))?;
    for spec in saves {
        let file = crate::saves::resolve_save(spec, dev_saves)?;
        let name = file.file_name().ok_or_else(|| format!("{} names no file", file.display()))?;
        copy(&file, &to.join(name))?;
    }
    Ok(())
}

fn private_mods(folder: &Path) -> Result<PathBuf> {
    let user = folder.join("user");
    let mods = user.join("mod");
    match fs::symlink_metadata(&mods) {
        Ok(m) if m.file_type().is_symlink() || is_junction(&mods) => {
            let original = plain_path(&mods);
            let parent = original.parent().ok_or("the original mod registry has no user folder")?.to_path_buf();
            let mut copied = Vec::new();
            for entry in fs::read_dir(&original).map_err(|e| format!("cannot read the original mod registry: {e}"))? {
                let entry = entry.map_err(|e| e.to_string())?;
                if entry.path().extension().is_some_and(|e| e.eq_ignore_ascii_case("mod")) && entry.file_type().is_ok_and(|t| t.is_file()) {
                    let text = fs::read_to_string(entry.path()).map_err(|e| format!("cannot read {}: {e}", entry.path().display()))?;
                    copied.push((entry.file_name(), Descriptor::relocate(&text, &parent)?));
                }
            }
            fs::remove_dir(&mods).map_err(|e| format!("cannot remove the junction {}: {e}", mods.display()))?;
            init_private_mods(&mods)?;
            for (name, relocated) in copied {
                fs::write(mods.join(name), relocated).map_err(|e| format!("cannot copy a private mod descriptor: {e}"))?;
            }
            Ok(mods)
        }
        Ok(_) if mods.join(CLAIM_MODS_MARKER).is_file() => Ok(mods),
        Ok(_) => Err(format!("{} is no claim mod folder; its registry was not changed", mods.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => init_private_mods(&mods),
        Err(e) => Err(format!("cannot inspect {}: {e}", mods.display())),
    }
}

fn apply_player_game_settings(player: &UserFolder, target: &UserFolder, hidden: bool) -> Result<()> {
    let from = player.path().join("settings.txt");
    let text = fs::read_to_string(&from).map_err(|e| format!("cannot read player game settings {}: {e}", from.display()))?;
    let written = if hidden { disable_fullscreen_for_hidden(&text) } else { text };
    let to = target.path().join("settings.txt");
    fs::write(&to, written).map_err(|e| format!("cannot write {}: {e}", to.display()))?;
    for name in PLAYER_GAME_SETTINGS_EXTRAS {
        let extra = player.path().join(name);
        if extra.is_file() {
            copy(&extra, &target.path().join(name))?;
        }
    }
    Ok(())
}

fn disable_fullscreen_for_hidden(text: &str) -> String {
    let has_fullscreen =
        text.lines().any(|line| eu4_harmony_manifest::line_entry(line).is_some_and(|(k, v)| k == "fullScreen" && v.eq_ignore_ascii_case("yes")));
    if !has_fullscreen {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    for chunk in text.split_inclusive('\n') {
        let (body, ending) = match chunk.strip_suffix("\r\n") {
            Some(stripped) => (stripped, "\r\n"),
            None => match chunk.strip_suffix('\n') {
                Some(stripped) => (stripped, "\n"),
                None => (chunk, ""),
            },
        };
        let indent_len = body.len() - body.trim_start_matches([' ', '\t']).len();
        let indent = &body[..indent_len];
        match eu4_harmony_manifest::line_entry(body) {
            Some(("fullScreen", v)) if v.eq_ignore_ascii_case("yes") => {
                out.push_str(indent);
                out.push_str("fullScreen=no");
            }
            Some(("borderless", v)) if v.eq_ignore_ascii_case("no") => {
                out.push_str(indent);
                out.push_str("borderless=yes");
            }
            _ => out.push_str(body),
        }
        out.push_str(ending);
    }
    out
}

fn apply_player_framework_settings(player: &UserFolder, target: &UserFolder) -> Result<()> {
    let harmony = target.harmony();
    fs::create_dir_all(&harmony).map_err(|e| format!("cannot make {}: {e}", harmony.display()))?;
    for name in ["settings.txt", "music.txt", "music-loudness.txt"] {
        let from = player.harmony().join(name);
        if from.is_file() {
            copy(&from, &harmony.join(name))?;
        }
    }
    Ok(())
}

fn mod_descriptor_subpath(entry: &str) -> Result<PathBuf> {
    use std::path::Component;
    let normalized = entry.trim().replace('\\', "/");
    let mut components = Path::new(&normalized).components();
    let Some(Component::Normal(first)) = components.next() else {
        return Err(format!("player playset entry {entry:?} is not under mod/"));
    };
    if !first.eq_ignore_ascii_case("mod") {
        return Err(format!("player playset entry {entry:?} is not under mod/"));
    }
    let mut subpath = PathBuf::new();
    for component in components {
        match component {
            Component::Normal(part) => subpath.push(part),
            _ => return Err(format!("player playset entry {entry:?} has an unsafe path")),
        }
    }
    if subpath.as_os_str().is_empty() || !subpath.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("mod")) {
        return Err(format!("player playset entry {entry:?} is not a .mod descriptor"));
    }
    Ok(subpath)
}

fn clear_mod_descriptors(dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir).map_err(|e| format!("cannot read the private mod folder: {e}"))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|e| e.to_string())?;
        if file_type.is_dir() {
            clear_mod_descriptors(&path)?;
            let _ = fs::remove_dir(&path);
        } else if file_type.is_file() && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("mod")) {
            remove_file(&path)?;
        }
    }
    Ok(())
}

fn place_mods(folder: &Path, player: Option<&UserFolder>, mods: &[PathBuf], mut say: impl FnMut(&str)) -> Result<()> {
    let dir = folder.join(TEST_MODS);
    let user = folder.join("user");
    let registry = if player.is_some() || !mods.is_empty() || user.join("mod").exists() { Some(private_mods(folder)?) } else { None };
    const PREFIX: &str = "eu4harmony-test-";
    if let Some(registry) = &registry {
        clear_mod_descriptors(registry)?;
    }
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|e| format!("cannot remove {}: {e}", dir.display()))?;
    }
    let playset_path = user.join("dlc_load.json");
    let mut playset = match player {
        Some(player_user) => {
            let source_path = player_user.path().join("dlc_load.json");
            let mut inherited = if source_path.is_file() { Playset::read(&source_path)? } else { Playset::default() };
            let enabled = inherited.enabled();
            inherited.retain(|_| false);
            let registry = registry.as_ref().expect("player playset has a private mod folder");
            for entry in enabled {
                let subpath = mod_descriptor_subpath(&entry)?;
                let source_descriptor = player_user.path().join("mod").join(&subpath);
                let text = match fs::read_to_string(&source_descriptor) {
                    Ok(text) => text,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        say(&format!("skipping missing player mod descriptor: {entry}"));
                        continue;
                    }
                    Err(e) => return Err(format!("cannot read player mod descriptor {}: {e}", source_descriptor.display())),
                };
                let relocated = Descriptor::relocate(&text, player_user.path())?;
                let target = registry.join(&subpath);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).map_err(|e| format!("cannot make {}: {e}", parent.display()))?;
                }
                fs::write(&target, relocated).map_err(|e| format!("cannot write {}: {e}", target.display()))?;
                inherited.enable(entry);
            }
            inherited
        }
        None => {
            let mut clean = Playset::read_if_exists(&playset_path)?;
            clean.retain(|_| false);
            clean
        }
    };
    for source in mods {
        let name = source.file_name().ok_or_else(|| format!("{} names no folder", source.display()))?;
        let to = dir.join(name);
        copy_tree(source, &to).map_err(|e| format!("cannot copy the test mod {} to {}: {e}", source.display(), to.display()))?;
        let own = fs::read_to_string(source.join("descriptor.mod")).map_err(|e| format!("the test mod {} has no descriptor.mod: {e}", source.display()))?;
        let descriptor_name = format!("{PREFIX}{}.mod", name.to_string_lossy());
        let descriptor = registry.as_ref().expect("test mods have a private mod folder").join(&descriptor_name);
        let text = Descriptor::with_path(&own, &plain_path(&to));
        fs::write(&descriptor, text).map_err(|e| format!("cannot write {}: {e}", descriptor.display()))?;
        playset.enable(format!("mod/{descriptor_name}"));
    }
    playset.write(&playset_path)
}

fn keep(folder: &Path) -> bool {
    let (user, kept) = (UserFolder::new(folder.join("user")), folder.join("kept"));
    let _ = copy_tree(&user.logs(), &kept.join("eu4-harmony-logs"));
    let _ = copy_tree(&user.game_logs(), &kept.join("game-logs"));
    let _ = copy_tree(&user.crashes(), &kept.join("crashes"));
    if folder.join(ENDS).is_file() {
        let _ = fs::create_dir_all(&kept).and_then(|()| fs::copy(folder.join(ENDS), kept.join(ENDS)));
    }
    user.crash_folders().is_ok_and(|crashes| !crashes.is_empty())
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    if !from.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            copy_tree(&path, &to.join(entry.file_name()))?;
        } else {
            fs::copy(&path, to.join(entry.file_name()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("eu4h-xtask-ws-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, path: &str, text: &str) -> PathBuf {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        }

        fn sources(&self, with_player: bool) -> WorkspaceSources {
            self.write("built\\eu4_harmony_core.dll", "real-core");
            for (name, _) in crate::files::BUNDLED_FONTS {
                self.write(&format!("fonts\\{name}"), "font-bytes");
            }
            self.write("dev_saves\\observer-1700.1.1.eu4", "a developer's save");
            WorkspaceSources {
                built: self.0.join("built"),
                fonts: self.0.join("fonts"),
                repo_dev_toml: self.0.join("repo\\dev.toml"),
                dev_saves: self.0.join("dev_saves"),
                player_user: with_player.then(|| UserFolder::new(self.0.join("player"))),
            }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = unlink_mods(&self.0.join("claim").join("user"));
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn read_json(path: &Path) -> serde_json::Value {
        let text = fs::read_to_string(path).unwrap();
        serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap()
    }

    #[test]
    fn init_synthetic_writes_exact_core_base_default_framework_settings() {
        let s = Scratch::new("synthetic-defaults");
        let ws = TestGameFolder::new(s.0.join("claim"));
        ws.init_synthetic(None).unwrap();

        let text = fs::read_to_string(ws.path().join("user\\eu4-harmony\\settings.txt")).unwrap();
        let expected = Settings::default_for(Language::English);
        assert_eq!(text, expected.render());
        assert_eq!(eu4_harmony_core_base::settings::read(&ws.path().join("user")), expected);
        assert!(text.contains("language=\"english\""), "{text}");
        assert!(text.contains("remote_control=no"), "{text}");
        assert!(text.contains("game_speed_5="), "{text}");
        assert!(ws.path().join("user\\mod").join(CLAIM_MODS_MARKER).is_file());
    }

    #[test]
    fn prepare_start_stages_core_fonts_options_corrupt_core_saves_and_preserves_dlc_load() {
        let s = Scratch::new("prepare-start-full");
        let ws = TestGameFolder::new(s.0.join("claim"));
        ws.init_synthetic(None).unwrap();
        let sources = s.sources(false);
        s.write("repo\\dev.toml", "[performance]\nenabled = true\n");
        s.write("claim\\core\\eu4_harmony_crash_dumps.dll", "stale-helper");
        s.write("claim\\core\\eu4-harmony-dump-writer.exe", "stale-writer");
        let explicit_save = s.write("outside\\custom.eu4", "explicit-save");
        s.write("mods\\qa-steady\\descriptor.mod", "\u{feff}name=\"QA steady\"\npath=\"old\"\narchive=\"old.zip\"\n");
        s.write("mods\\qa-steady\\eu4-harmony\\manifest.toml", "id = \"qa-steady\"");

        // 1. Normal start with repo dev.toml, explicit + dev saves, and a test mod.
        let starting = Starting {
            saves: vec![explicit_save.display().to_string(), "observer-1700.1.1".into()],
            mods: vec![s.0.join("mods\\qa-steady")],
            ..Starting::default()
        };
        let dll = ws.prepare_start(&sources, &starting, |_| {}).unwrap();
        assert_eq!(dll, ws.path().join("core\\eu4_harmony_core.dll"));
        assert_eq!(fs::read_to_string(&dll).unwrap(), "real-core");
        assert!(!ws.path().join("core\\eu4_harmony_crash_dumps.dll").exists(), "stale crash helper must be removed");
        assert!(!ws.path().join("core\\eu4-harmony-dump-writer.exe").exists());
        for (name, _) in crate::files::BUNDLED_FONTS {
            assert!(ws.path().join("core\\fonts").join(name).is_file());
        }
        assert_eq!(fs::read_to_string(ws.path().join("core\\dev.toml")).unwrap(), "[performance]\nenabled = true\n");
        assert_eq!(fs::read_to_string(ws.path().join("user\\save games\\custom.eu4")).unwrap(), "explicit-save");
        assert_eq!(fs::read_to_string(ws.path().join("user\\save games\\observer-1700.1.1.eu4")).unwrap(), "a developer's save");
        assert_eq!(read_json(&ws.path().join("user\\dlc_load.json"))["enabled_mods"], serde_json::json!(["mod/eu4harmony-test-qa-steady.mod"]));

        // 2. Custom build + inline options + preserve_dlc_load keeps existing playset.
        s.write("alt_build\\eu4_harmony_core.dll", "alt-core");
        let custom = Starting {
            build: Some(s.0.join("alt_build")),
            options: Some("[command-log]\nenabled = true\n".into()),
            preserve_dlc_load: true,
            ..Starting::default()
        };
        let dll = ws.prepare_start(&sources, &custom, |_| {}).unwrap();
        assert_eq!(fs::read_to_string(&dll).unwrap(), "alt-core");
        assert_eq!(fs::read_to_string(ws.path().join("core\\dev.toml")).unwrap(), "[command-log]\nenabled = true\n");
        assert_eq!(
            read_json(&ws.path().join("user\\dlc_load.json"))["enabled_mods"],
            serde_json::json!(["mod/eu4harmony-test-qa-steady.mod"]),
            "preserve_dlc_load must leave existing playset intact"
        );

        // 3. Corrupt-core probe writes marker payload; subsequent clean start removes it and removes dev.toml when absent.
        let corrupt = ws.prepare_start(&sources, &Starting { corrupt_core: true, ..Starting::default() }, |_| {}).unwrap();
        assert_eq!(corrupt, ws.path().join("core\\corrupt_eu4_harmony_core.dll"));
        assert!(fs::read_to_string(&corrupt).unwrap().contains("QA_CORRUPT_CORE"));

        fs::remove_file(&sources.repo_dev_toml).unwrap();
        let restored = ws.prepare_start(&sources, &Starting::default(), |_| {}).unwrap();
        assert_eq!(restored, ws.path().join("core\\eu4_harmony_core.dll"));
        assert!(!corrupt.exists());
        assert!(!ws.path().join("core\\dev.toml").exists());
        assert_eq!(read_json(&ws.path().join("user\\dlc_load.json"))["enabled_mods"], serde_json::json!([]));

        // 4. Missing save points developers at `cargo xtask saves fetch`.
        let err = ws.prepare_start(&sources, &Starting { saves: vec!["test-regular-1444".into()], ..Starting::default() }, |_| {}).unwrap_err();
        assert!(err.contains("cargo xtask saves fetch"), "{err}");
    }

    #[test]
    fn prepare_start_applies_player_settings_framework_settings_and_playset() {
        let s = Scratch::new("prepare-player");
        let ws = TestGameFolder::new(s.0.join("claim"));
        ws.init_synthetic(None).unwrap();
        let sources = s.sources(true);

        s.write("player\\settings.txt", "language=\"l_english\"\r\ngraphics={\r\n\tfullScreen=yes\r\n\tborderless=no\r\n}\r\n");
        s.write("player\\gameplaysettings.txt", "gameplaysettings={}\n");
        s.write("player\\shortcuts.txt", "menu_load={}\n");
        s.write("player\\eu4-harmony\\settings.txt", "language=\"simp_chinese\"\nbody_font=\"MyFont\"\n");
        s.write("player\\eu4-harmony\\music.txt", "track.ogg -14.0\n");
        s.write("player\\eu4-harmony\\music-loudness.txt", "file\t1\t2\t-\t-10.9\tE:\\eu4\tmusic/maintheme.ogg\n");
        s.write("player\\dlc_load.json", r#"{"enabled_mods":["mod/ugc_1.mod","mod/local.mod","mod/missing.mod"],"disabled_dlcs":["dlc/d2.dlc"]}"#);
        s.write("player\\mod\\ugc_1.mod", "name=\"Workshop\"\npath=\"E:/Steam/workshop/1\"\n");
        s.write("player\\mod\\local.mod", "name=\"Local\"\npath=\"mod/local_dir\"\narchive=\"mod/local.zip\"\n");
        s.write("mods\\qa-extra\\descriptor.mod", "name=\"QA extra\"\n");

        // Visible start keeps fullScreen=yes; copies extras, framework settings, relocated playset + test mod.
        let mut messages = Vec::new();
        let visible = Starting {
            visible: true,
            player_settings: true,
            player_framework_settings: true,
            player_playset: true,
            mods: vec![s.0.join("mods\\qa-extra")],
            ..Starting::default()
        };
        ws.prepare_start(&sources, &visible, |m| messages.push(m.to_string())).unwrap();
        assert_eq!(messages, ["skipping missing player mod descriptor: mod/missing.mod"]);
        let game_txt = fs::read_to_string(ws.path().join("user\\settings.txt")).unwrap();
        assert!(game_txt.contains("\tfullScreen=yes\r\n") && game_txt.contains("\tborderless=no\r\n"), "{game_txt}");
        assert_eq!(fs::read_to_string(ws.path().join("user\\gameplaysettings.txt")).unwrap(), "gameplaysettings={}\n");
        assert_eq!(fs::read_to_string(ws.path().join("user\\eu4-harmony\\settings.txt")).unwrap(), "language=\"simp_chinese\"\nbody_font=\"MyFont\"\n");
        assert_eq!(fs::read_to_string(ws.path().join("user\\eu4-harmony\\music.txt")).unwrap(), "track.ogg -14.0\n");
        assert_eq!(
            fs::read_to_string(ws.path().join("user\\eu4-harmony\\music-loudness.txt")).unwrap(),
            "file\t1\t2\t-\t-10.9\tE:\\eu4\tmusic/maintheme.ogg\n"
        );
        let loaded = read_json(&ws.path().join("user\\dlc_load.json"));
        assert_eq!(loaded["enabled_mods"], serde_json::json!(["mod/ugc_1.mod", "mod/local.mod", "mod/eu4harmony-test-qa-extra.mod"]));
        assert_eq!(loaded["disabled_dlcs"], serde_json::json!(["dlc/d2.dlc"]));

        // Hidden start rewrites fullScreen=yes -> fullScreen=no + borderless=yes,
        // and resets framework settings (and companion music files) when
        // player_framework_settings is false.
        let hidden = Starting { visible: false, player_settings: true, ..Starting::default() };
        ws.prepare_start(&sources, &hidden, |_| {}).unwrap();
        let hidden_txt = fs::read_to_string(ws.path().join("user\\settings.txt")).unwrap();
        assert!(hidden_txt.contains("\tfullScreen=no\r\n") && hidden_txt.contains("\tborderless=yes\r\n"), "{hidden_txt}");
        assert!(!ws.path().join("user\\mod\\ugc_1.mod").exists(), "clean start clears previously inherited player descriptors");
        assert_eq!(
            fs::read_to_string(ws.path().join("user\\eu4-harmony\\settings.txt")).unwrap(),
            Settings::default_for(Language::English).render(),
            "omitting player_framework_settings resets synthetic framework settings"
        );
        assert!(!ws.path().join("user\\eu4-harmony\\music.txt").exists());
        assert!(!ws.path().join("user\\eu4-harmony\\music-loudness.txt").exists());

        // Subsequent clean start resets game settings and clears player companion files;
        // preserve_settings keeps explicit scenario edits across restarts.
        ws.prepare_start(&sources, &Starting::default(), |_| {}).unwrap();
        assert_eq!(fs::read_to_string(ws.path().join("user\\settings.txt")).unwrap(), CLEAN_GAME_SETTINGS);
        assert!(!ws.path().join("user\\gameplaysettings.txt").exists());
        assert!(!ws.path().join("user\\shortcuts.txt").exists());

        s.write("claim\\user\\eu4-harmony\\settings.txt", "language=\"japanese\"\n");
        s.write("claim\\user\\settings.txt", "compress_autosave=no\n");
        ws.prepare_start(&sources, &Starting { preserve_settings: true, ..Starting::default() }, |_| {}).unwrap();
        assert_eq!(fs::read_to_string(ws.path().join("user\\eu4-harmony\\settings.txt")).unwrap(), "language=\"japanese\"\n");
        assert_eq!(fs::read_to_string(ws.path().join("user\\settings.txt")).unwrap(), "compress_autosave=no\n");
    }

    #[test]
    fn keep_and_remove_archives_logs_detects_leftovers_and_refuses_unmarked_mod_folder() {
        let s = Scratch::new("keep-remove");
        let ws = TestGameFolder::new(s.0.join("claim"));
        ws.init_synthetic(None).unwrap();
        s.write("claim\\user\\eu4-harmony\\logs\\core.log", "the core's log");
        s.write("claim\\user\\crashes\\eu4_1\\exception.txt", "a crash");
        s.write("claim\\core\\eu4_harmony_core.dll", "the core");
        s.write("claim\\test-mods\\qa-steady\\descriptor.mod", "name=\"QA\"");
        ws.record_end(Process { id: 1, started: 2 }, "03:00:00".into(), 0x1);
        assert_eq!(ws.ends().len(), 1);

        // Unreferenced claim folder is reported as a leftover before cleanup.
        assert_eq!(leftovers(&s.0, &State::default()).unwrap().len(), 1);

        assert_eq!(ws.keep_and_remove().unwrap(), Kept { any: true, crashed: true });
        assert!(!ws.path().join("user").exists() && !ws.path().join("core").exists() && !ws.path().join(TEST_MODS).exists());
        let kept = ws.path().join("kept");
        assert_eq!(fs::read_to_string(kept.join("eu4-harmony-logs\\core.log")).unwrap(), "the core's log");
        assert!(kept.join("crashes\\eu4_1\\exception.txt").is_file());
        assert_eq!(fs::read_to_string(kept.join("game-ends.tsv")).unwrap(), "1\t2\t03:00:00\t0x1\n");

        // `forget_old` cleans leftover `follow.exe` from a recent kept-only folder.
        s.write("claim\\follow.exe", "old follower");
        forget_old(&s.0);
        assert!(!ws.path().join("follow.exe").exists() && kept.is_dir());

        // Empty folder with no logs is removed completely.
        let empty = TestGameFolder::new(s.0.join("empty-claim"));
        empty.init_synthetic(None).unwrap();
        assert_eq!(empty.keep_and_remove().unwrap(), Kept { any: false, crashed: false });
        assert!(!empty.path().exists());

        // Unmarked `mod/` folder is never modified or removed.
        let danger = TestGameFolder::new(s.0.join("danger"));
        s.write("danger\\user\\mod\\a.mod", "a descriptor");
        assert!(danger.remove_all().unwrap_err().contains("no junction or claim mod folder"));
        assert!(s.0.join("danger\\user\\mod\\a.mod").is_file());

        // Unsafe playset paths are refused.
        for bad in ["../escape.mod", "mod/../escape.mod", "C:/abs.mod", "other/x.mod", "mod/not_a_mod.txt"] {
            assert!(mod_descriptor_subpath(bad).is_err(), "{bad}");
        }
    }
}
