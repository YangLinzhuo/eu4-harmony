//! Every dependency point of this build, in one place: the framework's own,
//! those of the development tools built in, and those dev.toml chooses at
//! startup. Startup installs [`installed`], all or none; the offline checks
//! and [`Memory::at`](eu4_harmony_core_native::memory::Memory::at) take [`declared`], so that a
//! developer build's points are checked as a player's are. A module's
//! `points` only declares: it changes nothing, and what a tool needs to
//! start, startup does here.
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::points::Point;

/// The framework's own points but the speed-ups', which every build
/// installs.
fn framework() -> Vec<Point> {
    let mut all = eu4_harmony_core_native::physfs::points();
    all.extend(eu4_harmony_core_native::objects::points());
    all.extend(eu4_harmony_core_native::game_string::points());
    all.extend(eu4_harmony_core_native::game_heap::points());
    all.extend(eu4_harmony_core_native::crash::points());
    all.extend(eu4_harmony_core_world::points());
    all.extend(eu4_harmony_core_script::points());
    all.extend(eu4_harmony_core_capabilities::points());
    all.extend(eu4_harmony_core_interface::points());
    all.extend(eu4_harmony_core_session::points());
    all.extend(eu4_harmony_core_repairs::points());
    all.extend(eu4_harmony_core_tweaks::points());
    all.extend(eu4_harmony_core_text::points());
    all.extend(eu4_harmony_core_render::points());
    all.extend(eu4_harmony_core_speed::non_switchable_points());
    all.extend(super::shutdown::points());
    all
}

pub(crate) fn declared() -> Vec<Point> {
    let mut all = framework();
    all.extend(super::speed_registry::points());
    all.extend(eu4_harmony_core_dev::points());
    all
}

#[cfg(test)]
pub(crate) fn base_points() -> Vec<Point> {
    framework()
}

#[cfg(test)]
pub(crate) fn speed_up_points(name: &str) -> Option<Vec<Point>> {
    super::speed_registry::all().find(|s| s.name == name).map(|s| (s.points)())
}

pub(crate) fn installed(m: Memory) -> Vec<Point> {
    let mut all = framework();
    all.extend(super::speed_registry::installed());
    eu4_harmony_core_dev::installed_points(m, &mut all);
    all
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    #[cfg(not(miri))]
    extern "C" fn register_test_points_provider() {
        eu4_harmony_core_native::points::set_fallback_declared(super::declared);
    }

    #[cfg(not(miri))]
    #[used]
    #[unsafe(link_section = ".CRT$XCU")]
    static REGISTER_TEST_POINTS: extern "C" fn() = register_test_points_provider;

    /// Each module that declares points has them collected: by its parent
    /// module (or, for a repair, its `REPAIR` that names them; for a
    /// capability group's module of the layer, the catalogue's list of the
    /// groups), whose own points are collected in turn, by the speed-ups'
    /// list (as its `SPEED_UP`), or here. A module's
    /// points that nothing collects are neither installed nor checked, and
    /// would fail only when the framework first used one of them.
    #[test]
    fn every_module_s_points_are_collected() {
        let files = crate::points_audit_test::all_core_sources();
        // Each module's text, by its path, an inline module's apart.
        let mut texts: BTreeMap<Vec<String>, String> = BTreeMap::new();
        let mut declaring = Vec::new();
        for src in &files {
            let text = std::fs::read_to_string(&src.path).unwrap();
            let module = src.module_path();
            let mut inline: Option<(String, Vec<String>)> = None;
            let mut previous = "";
            for line in text.lines() {
                // A file's tests, at its end, declare nothing of the game's.
                if previous == "#[cfg(test)]" && line.starts_with("mod tests") {
                    break;
                }
                previous = line;
                // An inline module, one level down: `    mod name {`.
                if let Some(name) = line.strip_prefix("mod ").or_else(|| line.strip_prefix("pub mod ")).and_then(|r| r.strip_suffix(" {")) {
                    let mut path = module.clone();
                    path.push(name.to_string());
                    inline = Some((line.to_string(), path));
                    continue;
                }
                if line == "}" {
                    inline = None;
                }
                let here = inline.as_ref().map_or(&module, |(_, path)| path);
                texts.entry(here.clone()).or_default().push_str(&format!("{line}\n"));
                let declares = line
                    .trim_start()
                    .strip_prefix("pub ")
                    .or_else(|| line.trim_start().strip_prefix("pub(super) "))
                    .or_else(|| line.trim_start().strip_prefix("pub(crate) "));
                if declares.is_some_and(|d| d.starts_with("fn points()")) || line.trim_start().starts_with("fn points()") {
                    declaring.push(here.clone());
                }
            }
        }
        // A capability group's module of the layer is collected by the
        // layer, from the catalogue's list of the groups, which names it.
        let catalogue = vec!["capabilities".to_string(), "catalogue".to_string()];
        let listed = |module: &[String]| match module {
            [cap, game, name] if cap == "capabilities" && game == "game" => {
                let list = &texts[&catalogue];
                list.contains(&format!("({name})")) || list.contains(&format!("({name}: Layer)"))
            }
            _ => false,
        };
        let collects = |collector: &[String], module: &[String]| {
            if collector == ["capabilities", "game"] && listed(module) {
                return true;
            }
            let text = &texts[collector];
            (0..module.len()).any(|from| {
                let path = module[from..].join("::");
                // A repair is collected as its `REPAIR`, and a speed-up as its
                // `SPEED_UP`, which names its points.
                text.contains(&format!("{path}::points")) || text.contains(&format!("{path}::REPAIR")) || text.contains(&format!("{path}::SPEED_UP"))
            })
        };
        let this = vec!["app".to_string(), "this_build".to_string()];
        // Every speed-up is collected once in its owning crate (`speed::ALL`
        // or `app::speed_registry` for `render::drawing`), and
        // `app::speed_registry` composes `speed::ALL`.
        let speed_registry = vec!["app".to_string(), "speed_registry".to_string()];
        let speed_crate = vec!["speed".to_string()];
        assert!(texts[&speed_registry].contains("eu4_harmony_core_speed::ALL"), "app::speed_registry must compose eu4_harmony_core_speed::ALL");
        let mut loose = Vec::new();
        for module in &declaring {
            let mut at = module.clone();
            // Up the parents, each collecting the one below, to this module.
            let reached = loop {
                if collects(&this, &at) || (at != speed_crate && collects(&speed_crate, &at)) || (at != speed_registry && collects(&speed_registry, &at)) {
                    break true;
                }
                let Some(parent) = at.split_last().map(|(_, parent)| parent.to_vec()) else { break false };
                if !declaring.contains(&parent) || !collects(&parent, &at) {
                    break false;
                }
                at = parent;
            };
            if !reached {
                loose.push(module.join("::"));
            }
        }
        assert!(loose.is_empty(), "points nothing collects: {loose:#?}");
    }
}
