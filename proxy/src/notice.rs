//! Native Windows message box prompts shown by `version.dll` when Harmony's
//! core DLL is present but fails to load or lacks its bootstrap export.
//!
//! `user32.dll` is linked via `/DELAYLOAD:user32.dll` (see `build.rs`), so
//! normal startups and non-EU4 hosts never load `user32.dll` while cold-path
//! dialogs avoid manual `LoadLibraryExW` + `GetProcAddress` API resolution.
use eu4_harmony_loc::Language;
use std::path::Path;
use windows_sys::Win32::{
    Globalization::GetUserDefaultUILanguage,
    UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_TOPMOST},
};

/// Win32 error codes that directly indicate Windows or security software
/// blocked loading the core DLL (`ERROR_ACCESS_DENIED`, `ERROR_VIRUS_INFECTED`,
/// `ERROR_VIRUS_DELETED`, `ERROR_SYSTEM_INTEGRITY_POLICY_VIOLATION`).
const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_VIRUS_INFECTED: u32 = 225;
const ERROR_VIRUS_DELETED: u32 = 226;
const ERROR_SYSTEM_INTEGRITY_POLICY_VIOLATION: u32 = 4551;

/// Why the proxy could not hand startup off to a located `eu4_harmony_core.dll`.
pub(crate) enum CoreProblem<'a> {
    /// `LoadLibraryExW` failed on the core DLL at `path`.
    LoadFailed { path: &'a Path, error: u32 },
    /// The DLL at `path` loaded, but did not export `eu4_harmony_bootstrap`.
    MissingBootstrap { path: &'a Path },
}

/// Whether this launch is unattended (`-harmony_hidden` or `-harmony_test_game`)
/// and must never block on a dialog.
pub(crate) fn is_unattended(command_line: &str) -> bool {
    let hidden = eu4_harmony_folders::command_words(command_line).iter().any(|word| eu4_harmony_folders::same_switch(word, "-harmony_hidden"));
    hidden || eu4_harmony_folders::switch_value(command_line, "-harmony_test_game").is_some()
}

/// Shows a localized warning dialog for `problem` unless the launch is
/// unattended. When called from the `DllMain` fallback while the Windows
/// loader lock is still held, defers the dialog to a helper thread so
/// delay-loading `user32.dll` and showing `MessageBoxW` never run under the
/// loader lock.
pub(crate) fn tell(game_dir: &Path, command_line: &str, problem: CoreProblem<'_>, under_loader_lock: bool) {
    if is_unattended(command_line) {
        return;
    }
    let language = player_language(game_dir, command_line);
    let text = format_message(language, &problem);
    if under_loader_lock {
        let _ = std::thread::spawn(move || show_message_box(&text));
    } else {
        show_message_box(&text);
    }
}

fn player_language(game_dir: &Path, command_line: &str) -> Language {
    if let Ok(user_dir) = eu4_harmony_folders::user_dir_of(command_line, Some(game_dir)) {
        if let Ok(settings) = std::fs::read_to_string(user_dir.join(eu4_harmony_folders::HARMONY).join("settings.txt")) {
            if let Some(language) = language_from_settings(&settings) {
                return language;
            }
        }
    }
    let id = unsafe { GetUserDefaultUILanguage() };
    Language::from_windows(id).unwrap_or(Language::English)
}

/// Reads `language="simp_chinese"` (or `l_simp_chinese`) from Harmony's
/// `eu4-harmony/settings.txt` without pulling in `eu4-harmony-manifest`.
fn language_from_settings(text: &str) -> Option<Language> {
    for raw in text.trim_start_matches('\u{feff}').lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        let Some((key, value)) = line.split_once('=') else { continue };
        if key.trim() != "language" {
            continue;
        }
        let value = value.trim();
        let unquoted = value.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(value).trim();
        let id = unquoted.strip_prefix("l_").unwrap_or(unquoted);
        if let Some(language) = Language::from_id(id) {
            return Some(language);
        }
    }
    None
}

fn format_message(language: Language, problem: &CoreProblem<'_>) -> String {
    match problem {
        CoreProblem::LoadFailed { path, error } => load_failed_message(language, &path.display().to_string(), *error),
        CoreProblem::MissingBootstrap { path } => missing_bootstrap_message(language, &path.display().to_string()),
    }
}

fn load_failed_message(language: Language, path: &str, error: u32) -> String {
    if matches!(error, ERROR_ACCESS_DENIED | ERROR_VIRUS_INFECTED | ERROR_VIRUS_DELETED | ERROR_SYSTEM_INTEGRITY_POLICY_VIOLATION) {
        return load_blocked_message(language, path, error);
    }
    match language {
        Language::SimpChinese => format!(
            "无法加载 Harmony 核心文件（Windows 错误码 {error}），通常是因为安全软件拦截了该文件或下载不完整。本次未加载 Harmony，游戏将以原版运行（基于 Harmony 的 Mod 不会生效）。\n\n\
             文件位置：{path}\n\n\
             请将该文件加入安全软件排除项或重新下载 Harmony 后重试；详情见游戏用户目录下的 eu4-harmony\\logs\\proxy.log。"
        ),
        Language::TradChinese => format!(
            "無法載入 Harmony 核心檔案（Windows 錯誤碼 {error}），通常是因為防毒軟體攔截了該檔案或下載不完整。本次未載入 Harmony，遊戲將以原版執行（基於 Harmony 的 Mod 不會生效）。\n\n\
             檔案位置：{path}\n\n\
             請將該檔案加入防毒軟體排除項目或重新下載 Harmony 後重試；詳情請見遊戲使用者資料夾下的 eu4-harmony\\logs\\proxy.log。"
        ),
        Language::Japanese => format!(
            "Harmony のコアファイルを読み込めませんでした（Windows エラー {error}）。通常、セキュリティソフトによるブロックやダウンロードの不完全さが原因です。Harmony は読み込まれず、ゲームは通常版として起動します（Harmony 対応 Mod は有効になりません）。\n\n\
             パス：{path}\n\n\
             セキュリティソフトの除外設定に追加するか Harmony を再ダウンロードして再度お試しください。詳細はゲームのユーザーフォルダ内の eu4-harmony\\logs\\proxy.log に記録されています。"
        ),
        Language::Korean => format!(
            "Harmony 핵심 파일을 불러오지 못했습니다(Windows 오류 {error}). 보통 보안 프로그램의 차단이나 불완전한 다운로드가 원인입니다. Harmony는 로드되지 않으며 게임은 기본 상태로 실행됩니다(Harmony 기반 모드는 적용되지 않습니다).\n\n\
             경로: {path}\n\n\
             보안 프로그램 예외에 추가하거나 Harmony를 다시 다운로드한 뒤 다시 시도해 주세요. 자세한 내용은 게임 사용자 폴더의 eu4-harmony\\logs\\proxy.log에서 확인할 수 있습니다."
        ),
        Language::French => format!(
            "Windows n'a pas pu charger le fichier principal de Harmony (erreur Windows {error}), généralement à cause d'un blocage par l'antivirus ou d'un téléchargement incomplet. Harmony n'a pas été chargé et le jeu va se lancer sans modification (les mods basés sur Harmony seront inactifs).\n\n\
             Chemin : {path}\n\n\
             Ajoutez ce fichier aux exclusions de votre antivirus ou retéléchargez Harmony, puis réessayez. Les détails figurent dans eu4-harmony\\logs\\proxy.log dans le dossier utilisateur du jeu."
        ),
        Language::German => format!(
            "Windows konnte die Kerndatei von Harmony nicht laden (Windows-Fehler {error}), meist wegen einer Blockierung durch Sicherheitssoftware oder eines unvollständigen Downloads. Harmony wurde nicht geladen und das Spiel läuft unverändert (Mods, die auf Harmony aufbauen, sind inaktiv).\n\n\
             Pfad: {path}\n\n\
             Fügen Sie die Datei zu den Ausnahmen Ihrer Antivirensoftware hinzu oder laden Sie Harmony erneut herunter, und versuchen Sie es erneut. Einzelheiten stehen in eu4-harmony\\logs\\proxy.log im Benutzerordner des Spiels."
        ),
        Language::Spanish => format!(
            "Windows no pudo cargar el archivo principal de Harmony (error de Windows {error}), normalmente debido a un bloqueo del antivirus o a una descarga incompleta. Harmony no se cargó y el juego se ejecutará sin cambios (los mods que dependen de Harmony permanecerán inactivos).\n\n\
             Ruta: {path}\n\n\
             Añade este archivo a las exclusiones de tu antivirus o vuelve a descargar Harmony e inténtalo de nuevo. Los detalles están en eu4-harmony\\logs\\proxy.log en la carpeta de usuario del juego."
        ),
        _ => format!(
            "Windows could not load Harmony's core file (Windows error {error}), usually due to antivirus blocking or an incomplete download. Harmony was not loaded and the game will run unmodified (mods built on Harmony will be inactive).\n\n\
             Path: {path}\n\n\
             Add this file to your antivirus exclusions or redownload Harmony, then try again. Details are in eu4-harmony\\logs\\proxy.log in the game's user folder."
        ),
    }
}

fn load_blocked_message(language: Language, path: &str, error: u32) -> String {
    match language {
        Language::SimpChinese => format!(
            "Windows 或安全软件阻止加载 Harmony 核心文件（错误码 {error}），本次未加载 Harmony，游戏将以原版运行（基于 Harmony 的 Mod 不会生效）。\n\n\
             文件位置：{path}\n\n\
             请将该文件加入安全软件的信任/排除列表（或检查文件夹访问权限）后重新启动游戏；详情见游戏用户目录下的 eu4-harmony\\logs\\proxy.log。"
        ),
        Language::TradChinese => format!(
            "Windows 或防毒軟體阻止載入 Harmony 核心檔案（錯誤碼 {error}），本次未載入 Harmony，遊戲將以原版執行（基於 Harmony 的 Mod 不會生效）。\n\n\
             檔案位置：{path}\n\n\
             請將該檔案加入防毒軟體的信任／排除清單（或檢查資料夾存取權限）後重新啟動遊戲；詳情請見遊戲使用者資料夾下的 eu4-harmony\\logs\\proxy.log。"
        ),
        Language::Japanese => format!(
            "Windows またはセキュリティソフトによって Harmony のコアファイルの読み込みがブロックされました（エラー {error}）。Harmony は読み込まれず、ゲームは通常版として起動します（Harmony 対応 Mod は有効になりません）。\n\n\
             パス：{path}\n\n\
             このファイルをセキュリティソフトの除外リストに追加するか、フォルダのアクセス権限を確認してからゲームを再起動してください。詳細はゲームのユーザーフォルダ内の eu4-harmony\\logs\\proxy.log に記録されています。"
        ),
        Language::Korean => format!(
            "Windows 또는 보안 프로그램이 Harmony 핵심 파일의 로드를 차단했습니다(오류 {error}). Harmony는 로드되지 않으며 게임은 기본 상태로 실행됩니다(Harmony 기반 모드는 적용되지 않습니다).\n\n\
             경로: {path}\n\n\
             이 파일을 보안 프로그램 예외 목록에 추가하거나 폴더 접근 권한을 확인한 뒤 게임을 다시 시작해 주세요. 자세한 내용은 게임 사용자 폴더의 eu4-harmony\\logs\\proxy.log에서 확인할 수 있습니다."
        ),
        Language::French => format!(
            "Windows ou un logiciel de sécurité a empêché le chargement du fichier principal de Harmony (erreur Windows {error}). Harmony n'a pas été chargé et le jeu va se lancer sans modification (les mods basés sur Harmony seront inactifs).\n\n\
             Chemin : {path}\n\n\
             Ajoutez ce fichier aux exclusions de votre antivirus (ou vérifiez les autorisations du dossier) puis relancez le jeu. Les détails figurent dans eu4-harmony\\logs\\proxy.log dans le dossier utilisateur du jeu."
        ),
        Language::German => format!(
            "Windows oder Sicherheitssoftware hat das Laden der Kerndatei von Harmony blockiert (Windows-Fehler {error}). Harmony wurde nicht geladen und das Spiel läuft unverändert (Mods, die auf Harmony aufbauen, sind inaktiv).\n\n\
             Pfad: {path}\n\n\
             Fügen Sie diese Datei zu den Ausnahmen Ihrer Antivirensoftware hinzu (oder prüfen Sie die Ordnerberechtigungen) und starten Sie das Spiel erneut. Einzelheiten stehen in eu4-harmony\\logs\\proxy.log im Benutzerordner des Spiels."
        ),
        Language::Spanish => format!(
            "Windows o un software de seguridad impidió cargar el archivo principal de Harmony (error de Windows {error}). Harmony no se cargó y el juego se ejecutará sin cambios (los mods que dependen de Harmony permanecerán inactivos).\n\n\
             Ruta: {path}\n\n\
             Añade este archivo a las exclusiones de tu antivirus (o revisa los permisos de la carpeta) y vuelve a iniciar el juego. Los detalles están en eu4-harmony\\logs\\proxy.log en la carpeta de usuario del juego."
        ),
        _ => format!(
            "Windows or security software blocked Harmony's core file from loading (Windows error {error}), so Harmony was not loaded and the game will run unmodified (mods built on Harmony will be inactive).\n\n\
             Path: {path}\n\n\
             Add this file to your antivirus exclusions (or check folder permissions) and start the game again. Details are in eu4-harmony\\logs\\proxy.log in the game's user folder."
        ),
    }
}

fn missing_bootstrap_message(language: Language, path: &str) -> String {
    match language {
        Language::SimpChinese => format!(
            "检测到 Harmony 核心文件不完整，或与游戏目录中的 version.dll 版本不匹配，本次未加载 Harmony，游戏将以原版运行（基于 Harmony 的 Mod 不会生效）。\n\n\
             文件位置：{path}\n\n\
             这通常是下载未完成或手动覆盖安装时遗漏文件导致的。请重新下载最新版 Harmony，并确认游戏目录中的 version.dll 与核心文件来自同一版本（缺少入口：eu4_harmony_bootstrap）。"
        ),
        Language::TradChinese => format!(
            "偵測到 Harmony 核心檔案不完整，或與遊戲資料夾中的 version.dll 版本不相符，本次未載入 Harmony，遊戲將以原版執行（基於 Harmony 的 Mod 不會生效）。\n\n\
             檔案位置：{path}\n\n\
             這通常是下載未完成或手動覆蓋安裝時遺漏檔案所致。請重新下載最新版 Harmony，並確認遊戲資料夾中的 version.dll 與核心檔案來自相同版本（缺少進入點：eu4_harmony_bootstrap）。"
        ),
        Language::Japanese => format!(
            "Harmony のコアファイルが不完全であるか、ゲームフォルダ内の version.dll とバージョンが一致しません。Harmony は読み込まれず、ゲームは通常版として起動します（Harmony 対応 Mod は有効になりません）。\n\n\
             パス：{path}\n\n\
             通常、ダウンロードの中断や手動更新時のファイル差し替え漏れが原因です。最新版の Harmony を再ダウンロードし、ゲームフォルダの version.dll と同じバージョンであることを確認してください（eu4_harmony_bootstrap が見つかりません）。"
        ),
        Language::Korean => format!(
            "Harmony 핵심 파일이 불완전하거나 게임 폴더의 version.dll과 버전이 일치하지 않습니다. Harmony는 로드되지 않으며 게임은 기본 상태로 실행됩니다(Harmony 기반 모드는 적용되지 않습니다).\n\n\
             경로: {path}\n\n\
             보통 다운로드가 완료되지 않았거나 수동 업데이트 중 일부 파일이 누락된 경우 발생합니다. 최신 Harmony를 다시 다운로드하고 게임 폴더의 version.dll과 핵심 파일이 같은 버전인지 확인해 주세요(eu4_harmony_bootstrap 누락)."
        ),
        Language::French => format!(
            "Le fichier principal de Harmony semble incomplet ou ne correspond pas à la version de version.dll dans le dossier du jeu. Harmony n'a pas été chargé et le jeu va se lancer sans modification (les mods basés sur Harmony seront inactifs).\n\n\
             Chemin : {path}\n\n\
             Cela arrive généralement après un téléchargement incomplet ou une mise à jour manuelle partielle. Retéléchargez Harmony et vérifiez que version.dll dans le dossier du jeu provient de la même version (export manquant : eu4_harmony_bootstrap)."
        ),
        Language::German => format!(
            "Die Kerndatei von Harmony ist unvollständig oder passt nicht zur version.dll im Spielordner. Harmony wurde nicht geladen und das Spiel läuft unverändert (Mods, die auf Harmony aufbauen, sind inaktiv).\n\n\
             Pfad: {path}\n\n\
             Dies passiert meist nach einem unvollständigen Download oder einem teilweisen manuellen Update. Laden Sie Harmony erneut herunter und stellen Sie sicher, dass version.dll im Spielordner aus derselben Version stammt (Export fehlt: eu4_harmony_bootstrap)."
        ),
        Language::Spanish => format!(
            "El archivo principal de Harmony parece estar incompleto o no coincide con version.dll en la carpeta del juego. Harmony no se cargó y el juego se ejecutará sin cambios (los mods que dependen de Harmony permanecerán inactivos).\n\n\
             Ruta: {path}\n\n\
             Esto suele ocurrir tras una descarga incompleta o una actualización manual parcial. Vuelve a descargar Harmony y comprueba que version.dll en la carpeta del juego corresponda a la misma versión (falta la exportación: eu4_harmony_bootstrap)."
        ),
        _ => format!(
            "Harmony's core file appears incomplete or does not match the version.dll in the game folder, so Harmony was not loaded and the game will run unmodified (mods built on Harmony will be inactive).\n\n\
             Path: {path}\n\n\
             This usually happens after an incomplete download or a partial manual update. Redownload Harmony and make sure version.dll in the game folder comes from the same release (missing export: eu4_harmony_bootstrap)."
        ),
    }
}

fn show_message_box(text: &str) {
    let text_w: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let title_w: Vec<u16> = "Harmony\0".encode_utf16().collect();
    unsafe { MessageBoxW(std::ptr::null_mut(), text_w.as_ptr(), title_w.as_ptr(), MB_OK | MB_ICONWARNING | MB_SETFOREGROUND | MB_TOPMOST) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unattended_switches_suppress_dialogs() {
        assert!(!is_unattended("eu4.exe"));
        assert!(!is_unattended("eu4.exe -skiplauncher -harmony_remote"));
        assert!(is_unattended("eu4.exe -harmony_hidden"));
        assert!(is_unattended("eu4.exe --HARMONY_HIDDEN"));
        assert!(is_unattended("eu4.exe -harmony_test_game=qa"));
        assert!(is_unattended(r#"eu4.exe --harmony_test_game="smoke""#));
    }

    #[test]
    fn parses_language_from_harmony_settings() {
        assert_eq!(language_from_settings("\u{feff}language=\"simp_chinese\" # note\n"), Some(Language::SimpChinese));
        assert_eq!(language_from_settings("map_outline=yes\nlanguage=japanese\n"), Some(Language::Japanese));
        assert_eq!(language_from_settings("language=\"l_german\"\n"), Some(Language::German));
        assert_eq!(language_from_settings("# language=\"french\"\nlanguage=\"unknown\"\n"), None);
    }

    #[test]
    fn localized_prompts_cover_all_eight_framework_languages_and_chinese_quote_rules() {
        let path = Path::new(r"D:\SteamLibrary\steamapps\workshop\content\236850\3850559443\eu4-harmony\eu4_harmony_core.dll");
        let languages = [
            Language::English,
            Language::SimpChinese,
            Language::TradChinese,
            Language::Japanese,
            Language::Korean,
            Language::French,
            Language::German,
            Language::Spanish,
        ];
        for lang in languages {
            let failed = format_message(lang, &CoreProblem::LoadFailed { path, error: 126 });
            let blocked_codes = [ERROR_ACCESS_DENIED, ERROR_VIRUS_INFECTED, ERROR_VIRUS_DELETED, ERROR_SYSTEM_INTEGRITY_POLICY_VIOLATION];
            let invalid = format_message(lang, &CoreProblem::MissingBootstrap { path });
            assert!(failed.contains("126") && failed.contains("eu4_harmony_core.dll"), "{lang:?}: {failed}");
            assert!(invalid.contains("eu4_harmony_bootstrap") && invalid.contains("eu4_harmony_core.dll"), "{lang:?}: {invalid}");
            for code in blocked_codes {
                let blocked = format_message(lang, &CoreProblem::LoadFailed { path, error: code });
                assert!(blocked.contains(&code.to_string()) && blocked.contains("eu4_harmony_core.dll") && blocked != failed, "{lang:?} ({code}): {blocked}");
                if matches!(lang, Language::SimpChinese | Language::TradChinese) {
                    assert!(!blocked.contains(['"', '\'', '“', '”', '‘', '’']), "forbidden quote in {lang:?}: {blocked}");
                }
            }
            if matches!(lang, Language::SimpChinese | Language::TradChinese) {
                for text in [&failed, &invalid] {
                    assert!(!text.contains(['"', '\'', '“', '”', '‘', '’']), "forbidden quote in {lang:?}: {text}");
                }
            }
        }
        // Unlisted languages fall back to English.
        assert_eq!(
            format_message(Language::Russian, &CoreProblem::LoadFailed { path, error: 126 }),
            format_message(Language::English, &CoreProblem::LoadFailed { path, error: 126 })
        );
        assert_eq!(
            format_message(Language::Russian, &CoreProblem::LoadFailed { path, error: ERROR_ACCESS_DENIED }),
            format_message(Language::English, &CoreProblem::LoadFailed { path, error: ERROR_ACCESS_DENIED })
        );
        assert_eq!(
            format_message(Language::Russian, &CoreProblem::MissingBootstrap { path }),
            format_message(Language::English, &CoreProblem::MissingBootstrap { path })
        );
    }
}
