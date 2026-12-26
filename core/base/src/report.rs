//! The startup report, `report.txt` next to the logs: what the core found and
//! loaded, hardware inventory, runtime load summary, and how long each
//! extension's handlers have taken so far. It is rewritten at startup, at every
//! session start/end, before troubleshooting archive packing, and on shutdown.
use super::log;
use crate::telemetry::ReportSections;
use std::{
    fs,
    path::PathBuf,
    sync::{Mutex, OnceLock},
};

struct Report {
    path: Option<PathBuf>,
    lines: Vec<String>,
}

struct SectionProviders {
    timing: fn() -> Vec<String>,
    speed_checks: fn() -> Vec<String>,
}

static REPORT: Mutex<Report> = Mutex::new(Report { path: None, lines: Vec::new() });
static PROVIDERS: OnceLock<SectionProviders> = OnceLock::new();

pub fn set_providers(timing: fn() -> Vec<String>, speed_checks: fn() -> Vec<String>) {
    let _ = PROVIDERS.set(SectionProviders { timing, speed_checks });
}

pub fn open(path: PathBuf) {
    log::rotate(&path);
    REPORT.lock().unwrap_or_else(|e| e.into_inner()).path = Some(path);
}

/// Detaches the report file path so a dying process cannot overwrite a
/// freshly spawned replacement process's `report.txt` during restart teardown.
pub fn close() {
    REPORT.lock().unwrap_or_else(|e| e.into_inner()).path = None;
}

pub fn line(text: impl Into<String>) {
    REPORT.lock().unwrap_or_else(|e| e.into_inner()).lines.push(text.into());
}

fn format_report(header: &[String], sections: &ReportSections, timing: &[String], checks: &[String], now: &str) -> String {
    let mut text = header.join("\n");
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    if !sections.hardware.is_empty() {
        text.push_str("\nHardware:\n");
        for line in &sections.hardware {
            text.push_str(&format!("  {line}\n"));
        }
    }
    if !sections.load.is_empty() {
        text.push_str(&format!("\nSystem load (as of {now}):\n"));
        for line in &sections.load {
            text.push_str(&format!("  {line}\n"));
        }
    }
    text.push_str(&format!("\nExtension handlers (as of {now}):\n"));
    if timing.is_empty() {
        text.push_str("  none loaded\n");
    }
    for line in timing {
        text.push_str(&format!("  {line}\n"));
    }
    if !checks.is_empty() {
        text.push_str(&format!("\nSpeed-ups checked against the game (as of {now}):\n"));
        for line in checks {
            text.push_str(&format!("  {line}\n"));
        }
    }
    text
}

/// Writes the report with hardware inventory, runtime load summary, and
/// extension timing.
pub fn write() {
    let timing = PROVIDERS.get().map_or_else(Vec::new, |p| (p.timing)());
    let checks = PROVIDERS.get().map_or_else(Vec::new, |p| (p.speed_checks)());
    // Hold `REPORT` across `telemetry::report_sections()` and `fs::write` so a
    // concurrent startup write cannot overwrite a newer hardware snapshot with
    // an older empty one. Lock order is strictly `REPORT -> telemetry::STATE`.
    let report = REPORT.lock().unwrap_or_else(|e| e.into_inner());
    let Some(path) = &report.path else { return };
    let sections = crate::telemetry::report_sections();
    let text = format_report(&report.lines, &sections, &timing, &checks, &log::now());
    if let Err(e) = fs::write(path, text) {
        log!("report: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_report_uses_single_blank_line_between_every_section() {
        let header = vec!["Harmony 1.4.2".to_string(), "game: C:\\EU4".to_string()];
        let full = format_report(
            &header,
            &ReportSections { hardware: vec!["OS: Windows 11".into()], load: vec!["Samples: 12 over 1m 0s".into()] },
            &["alpha: 1.0 ms".into()],
            &["fast_lexer: ok".into()],
            "2026-12-24 12:00:00.000",
        );
        assert!(!full.contains("\n\n\n"), "must not emit double blank lines:\n{full}");
        assert!(full.contains("game: C:\\EU4\n\nHardware:\n  OS: Windows 11\n\nSystem load (as of 2026-12-24 12:00:00.000):\n"));
        assert!(full.contains("  Samples: 12 over 1m 0s\n\nExtension handlers (as of 2026-12-24 12:00:00.000):\n"));
        assert!(full.contains("  alpha: 1.0 ms\n\nSpeed-ups checked against the game (as of 2026-12-24 12:00:00.000):\n"));

        let load_only =
            format_report(&header, &ReportSections { hardware: Vec::new(), load: vec!["Samples: 1 over 5s".into()] }, &[], &[], "2026-12-24 12:00:00.000");
        assert!(!load_only.contains("\n\n\n"), "must not emit double blank lines:\n{load_only}");
        assert!(load_only.contains("game: C:\\EU4\n\nSystem load (as of 2026-12-24 12:00:00.000):\n"));
        assert!(load_only.contains("  Samples: 1 over 5s\n\nExtension handlers (as of 2026-12-24 12:00:00.000):\n  none loaded\n"));
    }

    #[test]
    fn close_prevents_further_writes_to_previous_report_path() {
        let dir = std::env::temp_dir().join(format!("eu4h-report-close-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("report.txt");

        open(path.clone());
        line("first run");
        write();
        assert!(path.is_file());
        close();

        fs::write(&path, "new process report").unwrap();
        write();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new process report");

        let _ = fs::remove_dir_all(&dir);
    }
}
