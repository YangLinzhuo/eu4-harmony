//! Check script-visible results across changes within one frame and across loads.
use super::{Build, Game, Parameter, Parameters, Played, TypedScenario};
use eu4_harmony_remote::{
    armies::{Army, ArmyKind, ArmyRequest},
    forts::FortRequest,
    menu::MenuRequest,
    missions::{Mission, MissionRequest},
    provinces::{Province, ProvinceRequest, ProvinceSnapshot},
    script::{Scope, ScriptRequest, VariableState},
    session::Session,
    sieges::SiegeRequest,
    CountryTag, ProvinceId,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub struct OnActions;
const OTTOMANS: CountryTag = CountryTag(*b"TUR");
const TUR: Scope = Scope::Country(OTTOMANS);
const FRANCE: Scope = Scope::Country(CountryTag(*b"FRA"));
const PARIS: Scope = Scope::Province(ProvinceId(183));

#[derive(Default, Serialize, Deserialize)]
pub struct Record {
    checks: usize,
    loads: usize,
}

impl Record {
    fn count(&mut self, game: &mut Game, scope: Scope, name: &str, expected: u32) -> Played<()> {
        let state: VariableState = game.ask_as_game(&ScriptRequest::Variable { scope, name: format!("qa_{name}") })?;
        game.check(state.value == f64::from(expected), format!("{scope:?} qa_{name} expected {expected}, got {}", state.value))?;
        self.checks += 1;
        Ok(())
    }

    fn once(&mut self, game: &mut Game, scope: Scope, names: &[&str]) -> Played<()> {
        for name in names {
            self.count(game, scope, name, 1)?;
        }
        Ok(())
    }

    fn province_changes(&mut self, game: &mut Game) -> Played<()> {
        let fort = ProvinceId(316);
        let () = game.ask(&FortRequest::Mothball { province: fort })?;
        self.count(game, Scope::Province(fort), "fort_mothballed", 1)?;
        let () = game.ask(&FortRequest::Reopen { province: fort })?;
        self.count(game, Scope::Province(fort), "fort_activated", 1)?;
        game.console("powerpoints")?;
        let port = ProvinceId(148);
        self.count(game, Scope::Province(port), "main_trade_port_changed", 0)?;
        let () = game.ask(&ProvinceRequest::MoveTradePort { province: port })?;
        self.count(game, Scope::Province(port), "main_trade_port_changed", 1)?;
        game.console("control 183 ENG")?;
        game.console("control 183 ENG")?;
        game.console("control 183 FRA")?;
        self.count(game, PARIS, "province_controller_changed", 2)
    }

    fn modifiers(&mut self, game: &mut Game) -> Played<()> {
        game.run(6)?;
        let edirne = Scope::Province(ProvinceId(149));
        self.once(game, edirne, &["province_modifier_removed", "province_modifier_refreshed", "province_modifier_expired"])?;
        self.count(game, TUR, "country_modifier_expired", 1)?;
        self.count(game, TUR, "country_modifier_removed", 1)?;

        // Jump to the end date while paused, before the expiry checks.
        game.console("date 1445.01.10")?;
        let () = game.ask_as_game(&ScriptRequest::FireEvent { scope: TUR, id: "qa_extended.12".into() })?;
        let transferred = Scope::Province(ProvinceId(185));
        let refreshed = Scope::Province(ProvinceId(184));
        for province in [PARIS, transferred, refreshed] {
            self.count(game, province, "province_modifier_added", 1)?;
        }
        let inspect = ProvinceRequest::Get { province: ProvinceId(185) };
        let before: ProvinceSnapshot = game.ask_as_game(&inspect)?;
        let short = before.named_modifiers.iter().find(|m| m.key == "qa_short");
        game.check(short.and_then(|m| m.expires).map(|d| d.ymd()) == Some((1445, 1, 12)), format!("Unexpected expiry: {:?}", before.named_modifiers))?;
        game.console("date 1445.01.12")?;
        let () = game.ask_as_game(&ScriptRequest::FireEvent { scope: TUR, id: "qa_extended.13".into() })?;
        game.console("own 185 ENG")?;
        let after: ProvinceSnapshot = game.ask_as_game(&inspect)?;
        game.check(
            after.owner == Some(CountryTag(*b"ENG")) && !after.named_modifiers.iter().any(|m| m.key == "qa_short"),
            format!("Transfer did not remove the test modifier: {:?}", after.named_modifiers),
        )?;
        for province in [PARIS, transferred, refreshed] {
            self.count(game, province, "province_modifier_expired", 0)?;
            self.count(game, province, "province_modifier_added", 1)?;
            self.count(game, province, "province_modifier_removed", u32::from(province != refreshed))?;
            self.count(game, province, "province_modifier_refreshed", u32::from(province == refreshed))?;
        }
        self.count(game, FRANCE, "country_modifier_removed", 1)?;
        self.count(game, FRANCE, "country_modifier_expired", 0)
    }

    fn assault(&mut self, game: &mut Game) -> Played<()> {
        let province = ProvinceId(151);
        let target = Scope::Province(province);
        game.console("tech 10")?;
        game.console("powerpoints")?;
        let () = game.ask_as_game(&ScriptRequest::FireEvent { scope: TUR, id: "qa_extended.14".into() })?;
        let armies: Vec<Army> = game.ask(&ArmyRequest::List {})?;
        for army in armies.iter().filter(|a| a.kind == ArmyKind::Army && a.province == Some(ProvinceId(149)) && a.regiments == 1) {
            let () = game.ask(&ArmyRequest::Move { army: army.id, province, transports: None })?;
        }
        game.run(16)?;
        self.count(game, target, "siege_started", 1)?;
        let assault = SiegeRequest::Assault { province };
        let refused = game.try_ask::<()>(&assault, std::time::Duration::from_secs(10))?;
        game.check(refused.is_err(), "Assault succeeded without a breach")?;
        self.count(game, target, "assault_started", 0)?;
        let () = game.ask(&SiegeRequest::Bombard { province })?;
        self.count(game, target, "fort_breached", 1)?;
        self.count(game, target, "assault_started", 0)?;
        let () = game.ask(&assault)?;
        self.count(game, target, "assault_started", 1)?;
        self.count(game, TUR, "from_assault_started", 1)?;
        self.count(game, Scope::Country(CountryTag(*b"BYZ")), "from_assault_started", 0)
    }

    fn transfer_state(&mut self, game: &mut Game) -> Played<()> {
        let province = ProvinceId(316);
        let scope = Scope::Province(province);
        let () = game.ask(&ProvinceRequest::SetEdict { province, edict: "edict_advancement_effort".into() })?;
        game.console("date 1446.03.01")?;
        game.run(2)?;
        let () = game.ask(&ProvinceRequest::SetEdict { province, edict: "edict_defensive_edict".into() })?;
        self.count(game, scope, "edict_enacted", 2)?;
        self.count(game, scope, "edict_removed", 1)?;
        self.count(game, scope, "replacement_after_removal", 1)?;
        // Transfer the original representative first. Only the final
        // province should report the loss of the state and its active edict.
        game.console("own 316 FRA")?;
        self.count(game, scope, "state_removed", 0)?;
        self.count(game, scope, "edict_removed", 1)?;
        for (id, expected) in [(317, 0), (2296, 1)] {
            game.console(&format!("own {id} FRA"))?;
            for action in ["state_removed", "edict_removed"] {
                self.count(game, Scope::Province(ProvinceId(id)), action, expected)?;
            }
        }
        Ok(())
    }

    fn missions(&mut self, game: &mut Game) -> Played<()> {
        let reward = MissionRequest::Complete { mission: "qa_reward".into() };
        let blocked = MissionRequest::Complete { mission: "qa_script".into() };
        let refused = |game: &mut Game, request: &MissionRequest| -> Played<()> {
            let result = game.try_ask::<()>(request, std::time::Duration::from_secs(10))?;
            game.check(result.is_err(), "Unexpectedly completed an unavailable mission")
        };
        refused(game, &blocked)?;
        self.count(game, TUR, "mission_completed", 0)?;
        let () = game.ask(&reward)?;
        self.once(game, TUR, &["mission_completed", "reward_runs"])?;
        refused(game, &reward)?;
        self.count(game, TUR, "mission_completed", 1)?;
        self.count(game, FRANCE, "mission_completed", 0)?;
        for _ in 0..2 {
            let () = game.ask_as_game(&ScriptRequest::FireEvent { scope: TUR, id: "qa_extended.11".into() })?;
            self.count(game, TUR, "mission_completed", 2)?;
            self.count(game, TUR, "reward_runs", 1)?;
            self.count(game, FRANCE, "mission_completed", 1)?;
        }
        let missions: Vec<Mission> = game.ask(&MissionRequest::List {})?;
        for key in ["qa_reward", "qa_script"] {
            game.check(missions.iter().any(|m| m.mission == key && m.completed), format!("{key} was not registered"))?;
        }
        self.count(game, TUR, "decision_taken", 0)?;
        self.count(game, TUR, "rebel_demands_accepted", 0)
    }

    fn nested_and_repeated_effects(&mut self, game: &mut Game) -> Played<()> {
        let _: Session = game.ask(&MenuRequest::Start { country: Some(OTTOMANS) })?;
        self.count(game, TUR, "new_game", 1)?;
        self.count(game, TUR, "save_loaded", 0)?;
        self.count(game, TUR, "first_day", 0)?;
        let fire = |game: &mut Game, id: u32| -> Played<()> { game.ask_as_game(&ScriptRequest::FireEvent { scope: TUR, id: format!("qa_extended.{id}") }) };
        self.missions(game)?;
        fire(game, 9)?;
        let byz = Scope::Country(CountryTag(*b"BYZ"));
        self.once(game, TUR, &["wars_declared", "war_created"])?;
        self.count(game, Scope::Country(CountryTag(*b"WAL")), "war_joined", 1)?;
        self.count(game, byz, "opponent_joined", 1)?;
        for initial in [TUR, byz, Scope::Country(CountryTag(*b"ATH"))] {
            self.count(game, initial, "war_joined", 0)?;
        }
        // Filibe borders Edirne. Allow two monthly ticks to cover the
        // remaining point, then check another month for duplicate reports.
        game.console("embrace 2750 renaissance")?;
        fire(game, 10)?;
        let edirne = Scope::Province(ProvinceId(149));
        self.count(game, edirne, "institution_present", 0)?;
        self.assault(game)?;
        game.run(36)?;
        self.count(game, TUR, "first_day", 1)?;
        self.count(game, edirne, "institution_present", 1)?;
        game.run(31)?;
        self.count(game, edirne, "institution_present", 1)?;
        game.console("add_natives 1001 5")?;
        game.console("native_uprising 1001")?;
        game.console("revolt 149")?;
        self.count(game, edirne, "rebels_spawned", 1)?;
        for tag in [*b"NAT", *b"REB"] {
            self.count(game, Scope::Country(CountryTag(tag)), "army_created", 0)?;
        }
        let former = ScriptRequest::Variable { scope: Scope::Country(CountryTag(*b"REB")), name: "qa_former_controller".into() };
        let before: VariableState = game.ask_as_game(&former)?;
        game.console("control 149 REB")?;
        game.console("control 149 TUR")?;
        self.once(game, edirne, &["rebels_occupy_province", "province_liberated"])?;
        let after: VariableState = game.ask_as_game(&former)?;
        game.check(after.value == before.value + 1.0, "Liberation lost the previous rebel controller")?;
        Ok(())
    }
}

impl TypedScenario for OnActions {
    type Record = Record;

    fn name(&self) -> &'static str {
        "on-actions"
    }
    fn about(&self) -> &'static str {
        "On action counts and scopes across paused changes, repeated loads, transfers and nested war participation"
    }
    fn build(&self, _: &Parameters) -> Build {
        Build::Player
    }
    fn minutes(&self) -> u32 {
        5
    }
    fn parameters(&self) -> &'static [Parameter] {
        &[]
    }
    fn mods(&self, _: &Parameters) -> Vec<PathBuf> {
        let mods = crate::repo().join("xtask/src/scenario/mods");
        vec![mods.join("qa-extended"), mods.join("qa-war-declared")]
    }

    fn play_record(&self, game: &mut Game, _: &Parameters, record: &mut Record) -> Played<()> {
        let _: Session = game.ask(&MenuRequest::Start { country: Some(OTTOMANS) })?;
        record.count(game, TUR, "new_game", 1)?;
        record.count(game, TUR, "first_day", 0)?;
        record.count(game, TUR, "country_modifier_added", 3)?;
        record.once(game, TUR, &["country_modifier_refreshed", "refresh_after_add"])?;
        let () = game.ask_as_game(&ScriptRequest::FireEvent { scope: TUR, id: "qa_extended.3".into() })?;
        record.count(game, PARIS, "autonomy_increased", 2)?;
        record.count(game, PARIS, "autonomy_decreased", 2)?;
        game.console("add_heir TUR")?;
        // Fill any vacant slots. Repeating all attempts must be silent,
        // including the distinct personalities that did not fit.
        let fill = ScriptRequest::FireEvent { scope: TUR, id: "qa_extended.8".into() };
        let () = game.ask_as_game(&fill)?;
        let traits = ["ruler_trait_gained", "heir_trait_gained"].map(|name| ScriptRequest::Variable { scope: TUR, name: format!("qa_{name}") });
        let before: [VariableState; 2] = [game.ask_as_game(&traits[0])?, game.ask_as_game(&traits[1])?];
        let () = game.ask_as_game(&fill)?;
        for (request, old) in traits.iter().zip(&before) {
            let after: VariableState = game.ask_as_game(request)?;
            game.check(*old == after && after.value <= 3.0, "Full personality slots reported another gain")?;
        }
        game.check(before.iter().all(|v| v.value > 0.0), "No personality gain reported before reaching capacity")?;
        game.run(1)?;
        for load in 1..=2 {
            game.autosave_and_load()?;
            record.loads += 1;
            record.count(game, TUR, "save_loaded", load)?;
            record.once(game, TUR, &["new_game", "first_day", "global_daily_pulse"])?;
        }
        game.run(1)?;
        record.count(game, TUR, "first_day", 1)?;
        record.count(game, TUR, "global_daily_pulse", 2)?;
        record.modifiers(game)?;
        record.province_changes(game)?;
        record.transfer_state(game)?;
        // Bulgaria starts without territory. Its initial trade port is
        // assigned when released, before it has ever moved its capital.
        let () = game.ask_as_game(&ScriptRequest::FireEvent { scope: TUR, id: "qa_extended.15".into() })?;
        let provinces: Vec<Province> = game.ask_as_game(&ProvinceRequest::List { provinces: None })?;
        let mut released = provinces.iter().filter(|p| p.owner == Some(CountryTag(*b"BUL"))).peekable();
        game.check(released.peek().is_some(), "Bulgaria did not receive any provinces")?;
        for province in released {
            record.count(game, Scope::Province(province.id), "main_trade_port_changed", 0)?;
        }
        record.nested_and_repeated_effects(game)
    }

    fn report_record(&self, record: &Record) -> Vec<String> {
        vec![format!("### On actions\n\n{} counter checks passed across {} in-game loads.", record.checks, record.loads)]
    }
}

#[test]
fn both_mods_cover_the_on_action_catalogue() {
    let handlers =
        [include_str!("mods/qa-extended/common/on_actions/qa_extended.txt"), include_str!("mods/qa-war-declared/common/on_actions/qa_war_declared.txt")];
    for entry in eu4_harmony_core_script::CATALOGUE[0].entries {
        let count = handlers.iter().flat_map(|text| text.lines()).filter(|line| line.split_once(" = ").is_some_and(|(name, _)| name == entry.name)).count();
        assert_eq!(count, 1, "{}", entry.name);
    }
}
