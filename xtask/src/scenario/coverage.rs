//! Anti-drift coverage registry tests.
//!
//! Ensures that whenever a framework setting, checkable speed-up, native
//! repair, or remote capability group is added to the repository, `cargo test`
//! fails until it is explicitly mapped to a `release` scenario (or an audited
//! exemption with a documented reason).
#[cfg(test)]
mod tests {
    use crate::scenario::{expanded, find};

    /// Scenarios planned for the `release` set that are not yet wired into
    /// `SETS["release"]`. Currently empty because all release scenarios are active.
    const PENDING_SCENARIOS: &[&str] = &[];

    #[derive(Clone, Copy)]
    enum Target {
        /// Covered by this scenario in the `release` set.
        Scenario(&'static str),
        /// Intentionally covered outside automated hidden `release` scenarios.
        Exempt(&'static str),
    }

    fn assert_valid_target(item: &str, target: Target, release: &[String]) {
        match target {
            Target::Scenario(name) => {
                let in_release = release.iter().any(|s| s == name);
                let pending = PENDING_SCENARIOS.contains(&name);
                assert!(in_release || pending, "{item} targets scenario {name:?}, which is neither in `release` ({release:?}) nor in PENDING_SCENARIOS");
                if in_release {
                    assert!(find(name).is_some(), "release scenario {name:?} is not registered in all()");
                }
            }
            Target::Exempt(reason) => {
                assert!(!reason.trim().is_empty(), "{item} exemption must state a reason");
            }
        }
    }

    /// Collects every persisted setting key from `eu4_harmony_core_base::settings::Settings`
    /// and `SETTINGS` with compile-time exhaustive destructuring so adding or
    /// removing a field on `Settings` fails to compile until mapped here.
    fn declared_settings() -> Vec<&'static str> {
        use eu4_harmony_core_base::settings::{Settings, SETTINGS};

        // Compile-time guard: adding/removing/renaming any field on `Settings`
        // fails compilation here and forces updating the list & REGISTRY below.
        let Settings {
            language: _,
            body_font: _,
            heading_font: _,
            map_font: _,
            console_font: _,
            body_size: _,
            heading_size: _,
            map_size: _,
            console_size: _,
            map_outline: _,
            return_without_restart: _,
            save_ironman_before_load: _,
            game_speed_1: _,
            game_speed_2: _,
            game_speed_3: _,
            game_speed_4: _,
            game_speed_5: _,
            achievements_outside_ironman: _,
            achievements_with_changed_checksum: _,
            frame_rate_limit: _,
            vsync: _,
            zoom_smoothing: _,
            zoom_step: _,
            zoom_in_center: _,
            zoom_out_center: _,
            responsive_ui: _,
            clamp_popups: _,
            hd_ui_textures: _,
            music_loudness: _,
            music_leveling: _,
            remote_control: _,
        } = Settings::default();

        let mut keys = vec![
            "language",
            "body_font",
            "heading_font",
            "map_font",
            "console_font",
            "body_size",
            "heading_size",
            "map_size",
            "console_size",
            "map_outline",
            "return_without_restart",
            "save_ironman_before_load",
            "game_speed_1",
            "game_speed_2",
            "game_speed_3",
            "game_speed_4",
            "game_speed_5",
            "achievements_outside_ironman",
            "achievements_with_changed_checksum",
            "frame_rate_limit",
            "vsync",
            "zoom_smoothing",
            "zoom_step",
            "zoom_in_center",
            "zoom_out_center",
            "responsive_ui",
            "clamp_popups",
            "hd_ui_textures",
            "music_loudness",
            "music_leveling",
            "remote_control",
        ];
        for s in &SETTINGS {
            if !keys.contains(&s.key) {
                keys.push(s.key);
            }
        }
        keys
    }

    /// Every declared native repair exported directly by `eu4-harmony-core-repairs`.
    fn declared_repairs() -> Vec<&'static str> {
        eu4_harmony_core_repairs::repair_names().collect()
    }

    /// Every checkable speed-up exported directly by `eu4-harmony-core-speed`.
    fn declared_checkable_speedups() -> Vec<&'static str> {
        eu4_harmony_core_speed::ALL.iter().filter(|s| s.checkable).map(|s| s.name).collect()
    }

    #[test]
    fn every_framework_setting_is_mapped_in_release_coverage() {
        const REGISTRY: &[(&str, Target)] = &[
            ("language", Target::Scenario("text")),
            ("body_font", Target::Scenario("text")),
            ("heading_font", Target::Scenario("text")),
            ("map_font", Target::Scenario("text")),
            ("console_font", Target::Scenario("text")),
            ("body_size", Target::Scenario("text")),
            ("heading_size", Target::Scenario("text")),
            ("map_size", Target::Scenario("text")),
            ("console_size", Target::Scenario("text")),
            ("map_outline", Target::Scenario("text")),
            ("return_without_restart", Target::Scenario("sessions")),
            ("save_ironman_before_load", Target::Scenario("sessions")),
            ("game_speed_1", Target::Scenario("features")),
            ("game_speed_2", Target::Scenario("features")),
            ("game_speed_3", Target::Scenario("features")),
            ("game_speed_4", Target::Scenario("features")),
            ("game_speed_5", Target::Scenario("features")),
            ("achievements_outside_ironman", Target::Scenario("achievements")),
            ("achievements_with_changed_checksum", Target::Scenario("achievements")),
            ("frame_rate_limit", Target::Scenario("features")),
            ("vsync", Target::Scenario("features")),
            ("zoom_smoothing", Target::Scenario("features")),
            ("zoom_step", Target::Scenario("features")),
            ("zoom_in_center", Target::Scenario("features")),
            ("zoom_out_center", Target::Scenario("features")),
            ("responsive_ui", Target::Scenario("framework-ui")),
            ("clamp_popups", Target::Scenario("framework-ui")),
            ("hd_ui_textures", Target::Scenario("framework-ui")),
            ("music_loudness", Target::Scenario("features")),
            ("music_leveling", Target::Scenario("features")),
            ("remote_control", Target::Scenario("framework-ui")),
        ];
        let release = expanded(&["release".into()]);
        let declared = declared_settings();
        assert!(declared.len() >= 20, "failed to parse SETTINGS: {declared:?}");
        for key in &declared {
            let entry = REGISTRY.iter().find(|(k, _)| k == key);
            let Some((_, target)) = entry else {
                panic!("framework setting {key:?} is not mapped in coverage::REGISTRY; assign a release scenario or exemption");
            };
            assert_valid_target(key, *target, &release);
        }
        for (key, _) in REGISTRY {
            assert!(declared.iter().any(|d| d == key), "stale setting {key:?} in coverage::REGISTRY");
        }
    }

    #[test]
    fn every_native_repair_is_mapped_in_release_coverage() {
        const REGISTRY: &[(&str, Target)] = &[
            ("save_checksum", Target::Scenario("achievements")),
            ("canal_text", Target::Scenario("repairs")),
            (
                "event_scope_log",
                Target::Exempt(
                    "warning path requires a mod whose events chain ROOT/FROM/PREV past 32 levels or form a cycle; chain traversal, cycle detection, target formatting, and rate limiting are unit-tested, the dependency points are verified by offline-check, and normal event firing runs in `campaign`",
                ),
            ),
            (
                "font_color_log",
                Target::Exempt(
                    "missing-color branch requires mod localisation referencing color codes absent from `textcolors`; the lock-free 256-bit deduplication set is unit-tested across all 256 bytes and concurrent threads, and the dependency points are verified by offline-check",
                ),
            ),
            (
                "great_project_triggers",
                Target::Exempt(
                    "dangling-pointer rebase requires a mod whose `common/great_projects` triggers use `has_construction = <great_project>` before a subsequent database reallocation; index resolution, multi-reallocation rebasing, destructor removal, and shrink/empty guards are unit-tested, the dependency points are verified by offline-check, and normal startup loading runs in every release scenario",
                ),
            ),
            ("cursor", Target::Scenario("concurrency")),
            ("masks", Target::Scenario("quarantine")),
            ("coalitions", Target::Scenario("quarantine")),
            (
                "threat_balance",
                Target::Exempt(
                    "zero-divisor branch requires a mod lowering NDefines.NAI.ACCEPTABLE_BALANCE_THREAT_WEIGHT below 1.0; both branches are unit-tested directly on the stub and the nonzero path runs in `long-1800`",
                ),
            ),
            (
                "ruler_personalities",
                Target::Exempt(
                    "null personality entry requires opening the Nation Designer with a random personality slot and hovering the lobby ruler tooltip; both null and non-null branches of the stub are unit-tested directly and the non-null path runs whenever ruler tooltips open",
                ),
            ),
            (
                "unit_spline",
                Target::Exempt(
                    "zero-index clamp requires a mod whose `map/positions.txt` places two adjacent provinces' unit or port positions within 0.0316 pixels so `0x1448880` records `[unit_place+0x4c] = 0`; the clamp and positive-index equivalence are unit-tested directly, the dependency points are verified by offline-check, and the non-zero path runs whenever units move in `campaign`",
                ),
            ),
            ("ai_draws", Target::Scenario("long-1800")),
            ("names", Target::Scenario("campaign")),
            ("supporters", Target::Scenario("repairs")),
            ("reformation_centers", Target::Scenario("repairs")),
            ("reset_leaks", Target::Scenario("quarantine")),
            ("modifiers", Target::Scenario("quarantine")),
            ("histories", Target::Scenario("quarantine")),
            ("history_lists", Target::Scenario("quarantine")),
            ("session_interface", Target::Scenario("quarantine")),
            ("interface_parts", Target::Scenario("quarantine")),
            ("panels", Target::Scenario("quarantine")),
            ("text_boxes", Target::Scenario("quarantine")),
            ("sprite_types", Target::Scenario("sessions")),
            ("trade_nodes", Target::Scenario("quarantine")),
            ("estates", Target::Scenario("quarantine")),
            ("list_entries", Target::Scenario("quarantine")),
            ("new_start", Target::Scenario("sessions")),
            ("pages", Target::Scenario("sessions")),
            ("province_view", Target::Scenario("quarantine")),
            ("timeline", Target::Scenario("repairs")),
            ("war_overview", Target::Scenario("repairs")),
        ];
        let release = expanded(&["release".into()]);
        let declared = declared_repairs();
        assert!(declared.len() >= 20, "unexpectedly few declared repairs: {declared:?}");
        for repair in &declared {
            let entry = REGISTRY.iter().find(|(r, _)| r == repair);
            let Some((_, target)) = entry else {
                panic!("native repair {repair:?} is not mapped in coverage::REGISTRY; assign a release scenario or exemption");
            };
            assert_valid_target(repair, *target, &release);
        }
        for (repair, _) in REGISTRY {
            assert!(declared.iter().any(|d| d == repair), "stale repair {repair:?} in coverage::REGISTRY");
        }
    }

    #[test]
    fn every_checkable_speedup_is_mapped_to_checked_in_release() {
        let release = expanded(&["release".into()]);
        assert!(release.iter().any(|s| s == "checked"), "`checked` must be in `release`");
        let declared = declared_checkable_speedups();
        assert!(!declared.is_empty(), "expected at least one checkable speed-up");
        let mut unique = declared.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), declared.len(), "duplicate checkable speed-up names: {declared:?}");
        for name in &declared {
            assert!(!name.is_empty());
        }
    }

    #[test]
    fn every_remote_capability_group_is_mapped_in_release_coverage() {
        let release = expanded(&["release".into()]);
        let mut groups: Vec<&'static str> = eu4_harmony_remote::capabilities().into_iter().map(|c| c.group).collect();
        groups.sort_unstable();
        groups.dedup();
        assert!(groups.len() >= 40, "expected full capability catalogue, got {}", groups.len());
        for group in groups {
            let target = match group {
                "memory" | "native_ui" => Target::Scenario("quarantine"),
                "performance" => Target::Exempt("dev-only benchmark window covered by standalone `perf` scenario set"),
                "framework_ui" => Target::Scenario("framework-ui"),
                "desktop" => Target::Exempt("showing the window on desktop is excluded from hidden unattended `release` runs"),
                "input" => Target::Scenario("features"),
                "menu" => Target::Scenario("sessions"),
                _ => Target::Scenario("sweep"),
            };
            assert_valid_target(group, target, &release);
        }
    }
}
