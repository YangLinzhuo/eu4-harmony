//! Buildings: what the province view's building panel offers the player in a
//! province, building, cancelling and destroying a building there through the
//! game's own commands, and the signal of a building finished
//! (docs/game/provinces/province-view.md).
use super::administration::checks as refuse;
use super::commands::{write, Block};
use super::{action, administration::MOST_CONSTRUCTIONS, context_any, game, geography, signals, thousandths, with_state, Ctx, GResult, Session, Tag};
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::game_text;
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::campaign::functions::{FINISH_BUILDING, FINISH_BUILDING_BYTES};
use eu4_harmony_core_native::objects::{Building, Construction, Province, PtrVec};
use eu4_harmony_core_native::physfs;
use eu4_harmony_core_native::points::{GameFunction, Point};
use eu4_harmony_remote::buildings::{
    args, BuildingCandidate, BuildingCandidates, BuildingConstruction, BuildingDefinition, BuildingOption, BuildingOptions, BuildingPanel, BuildingPanelIcon,
    BuildingPanelLabel, BuildingPanelSlot,
};
use eu4_harmony_remote::choices::{Amount, Choice, Resource};
use eu4_harmony_remote::{CountryTag, Date, ProvinceId};
use std::collections::{BTreeSet, HashSet};

/// The building database, made by its getter: its buildings by index, a
/// vector of pointers at `+0x10`, index 0 the placeholder for none.
const DATABASE: usize = 0x242ba88;
const BY_INDEX: usize = 0x10;
/// `CBuilding` fields read for `catalog` and `candidates`: the lower-tier
/// building it replaces (`+0x20`), its base cost in thousandths (`+0x740`),
/// how many trade goods it applies to (`+0x75c`), and whether it is excluded
/// from generic `"manufactory"` resolution (`+0x77b`).
const OBSOLETES: usize = 0x20;
const BASE_COST: usize = 0x740;
/// Whether a country may build a building in a province: (country,
/// building, province, reasons, 0, 0, 0), as the build command asks it but
/// with the reasons; and its price, (country, out, building, province), the
/// out fixed-point ducats.
const CAN_BUILD: GameFunction<7> = GameFunction::at(0x32acb0);
const PRICE: GameFunction<4> = GameFunction::at(0x32a420);
/// Localized display name of a building for a province's owner (or default
/// when `province` is null): `(building, out_string, province) -> out_string`.
const BUILDING_NAME: GameFunction<3> = GameFunction::at(0x1e0290);
/// Resolves the generic manufactory building for a trade good from the
/// building database: `(database, trade_good) -> building` (placeholder index
/// 0 when none matches).
const RESOLVE_MANUFACTORY: GameFunction<2> = GameFunction::at(0x1eda10);
/// Macrobuilder expected benefit of building `building` in `province`:
/// `(building, province, out_current, out_benefit, out_decimals, out_unit, out_is_percent)`.
const BENEFIT: GameFunction<7> = GameFunction::at(0x1ea740);
/// Key standing for the province panel's generic goods manufactory slot.
const GENERIC_MANUFACTORY: &str = "manufactory";
/// Maximum subject tags read from `Country::SUBJECTS`.
const MOST_SUBJECTS: usize = 4096;
/// Whether a country may cancel the building being built: (province,
/// building, tag, reasons).
const CAN_CANCEL: GameFunction<4> = GameFunction::at(0xa1b540);
/// A building construction's kind.
const BUILDING_CONSTRUCTION: u32 = 0x28c7;
const CONSTRUCTION_CLASS: usize = 0x1c4b498;
/// The most buildings believed.
const MOST_BUILDINGS: usize = 10_000;

pub fn points() -> Vec<Point> {
    vec![
        Point::keep(0x1e539ausize, "48 8b 05 e7 66 24 02", "building database").uses(&[DATABASE]),
        // The build command's reader takes the building by its index.
        Point::keep(0x26936dusize, "48 8b 50 10 48 8b 40 18 48 2b c2 48 c1 f8 03 3b c8 7d 13 48 8b 04 ca", "buildings by index").uses(&[BY_INDEX]),
        Point::keep(CAN_BUILD, "48 89 5c 24 18 48 89 54 24 10 48 89 4c 24 08 55 56 57 41 54", "build check"),
        Point::keep(PRICE, "48 89 5c 24 18 56 57 41 56 48 83 ec 20 49 8b f1 4c 8b f2 4c", "building price"),
        Point::keep(BUILDING_NAME, "40 53 48 83 ec 20 48 8b da 4c 8b c9 4d 85 c0 0f 84 95 00 00 00", "building localized name"),
        Point::keep(RESOLVE_MANUFACTORY, "40 53 48 8b 59 30 4c 8b da 4c 8b 49 28 0f 1f 00 4c 3b cb 74 52", "manufactory for trade good"),
        Point::keep(BENEFIT, "48 89 5c 24 08 48 89 74 24 10 48 89 7c 24 18 55 41 54 41 55 41 56 41 57", "macrobuilder building benefit"),
        Point::keep(0x32a436usize, "45 8b 90 40 07 00 00 44 89 12 4d 85 c9 74 46 4d 8b 40 20", "building base cost and obsoletes")
            .uses(&[BASE_COST, OBSOLETES]),
        Point::keep(0x1eda2dusize, "49 63 82 5c 07 00 00", "building manufactory goods count").uses(&[Building::MANUFACTORY_GOODS_COUNT]),
        Point::keep(0x1eda62usize, "41 80 ba 7b 07 00 00 00", "building generic manufactory flag").uses(&[Building::NOT_GENERIC_MANUFACTORY]),
        Point::keep(CAN_CANCEL, "48 89 5c 24 08 48 89 6c 24 18 48 89 74 24 20 57 48 83 ec 60", "cancel building check"),
        // The cancel check reads the construction's building and builder.
        Point::keep(0xa1b576usize, "48 8b 80 80 00 00 00", "construction building").uses(&[Construction::MAKES]),
        Point::keep(0xa1b663usize, "48 8b 81 88 00 00 00", "construction builder").uses(&[Construction::BUILDER]),
        // The building construction's constructor sets its class.
        Point::keep(0x253358usize, "48 8d 05 39 81 9f 01 48 89 01", "building construction class").uses(&[CONSTRUCTION_CLASS]),
        Point::method(CONSTRUCTION_CLASS, 0xb8, 0x24fff0, "construction progress method"),
        // Finishing it reads its province and building.
        Point::method(CONSTRUCTION_CLASS, 0x48, FINISH_BUILDING, "building construction finish"),
        Point::observe(FINISH_BUILDING, FINISH_BUILDING_BYTES, "building finished", 1, Some(finished), None),
        Point::keep(0x25382fusize, "48 8b 41 38", "construction province").uses(&[Construction::PROVINCE]),
        Point::keep(0x253854usize, "48 8b 91 80 00 00 00", "finished building").uses(&[Construction::MAKES]),
        // The command types.
        Point::method(0x1c4e490, 0x40, 0x2694b0, "build command check"),
        Point::method(0x1c4db60, 0x40, 0x271c30, "cancel building command check"),
        Point::method(0x1c4e0a0, 0x40, 0x26a3b0, "destroy building command check"),
    ]
}

/// A building finished: its province, the building's index, and the
/// province's owner, heard while the game finishes it, when someone listens.
fn finished(call: &mut Call) {
    if !signals::listened(eu4_harmony_remote::signals::Kind::BuildingFinished) {
        return;
    }
    let m = &call.memory();
    let construction = call.arg(0);
    let read = || -> eu4_harmony_core_base::Result<Option<signals::Change>> {
        let Some(c) = Construction::from_addr(construction) else {
            return Ok(None);
        };
        if context_any(m).is_err() || !c.is_class(m, CONSTRUCTION_CLASS)? {
            return Ok(None);
        }
        let province = c.province(m)?.ok_or_else(|| "null province".to_string())?;
        let building = constructed_building(m, c)?;
        let owner = province.owner(m)?;
        let index = building.index(m)? as u32;
        let province = province.id(m)? as u32;
        Ok((index != 0 && owner.valid()).then_some(signals::Change::BuildingFinished { province, building: index, country: owner }))
    };
    match super::signal_costs::BUILDINGS.time(read) {
        Ok(Some(change)) => signals::raise(change),
        Ok(None) => {}
        Err(e) => log!("buildings: {e}"),
    }
}

/// The buildings the game has, by index, index 0 the placeholder.
fn database(m: &Memory) -> GResult<Vec<Option<Building>>> {
    let database = m.ptr(m.at(DATABASE))?;
    if database == 0 {
        return Ok(Vec::new());
    }
    let Some(list) = database.checked_add(BY_INDEX).and_then(PtrVec::<Building>::from_addr) else {
        return Err("building database address overflow".to_string().into());
    };
    Ok(list.slots(m, MOST_BUILDINGS)?)
}

/// The key of the building with index `index`.
pub fn key_of(index: u32) -> GResult<String> {
    let m = game()?;
    let Some(Some(building)) = database(m)?.get(index as usize).copied() else {
        return Err(format!("no building {index}").into());
    };
    Ok(building.name().key(m)?)
}

/// The building whose key is `key`, and its index.
fn named(m: &Memory, wanted: &str) -> GResult<(Building, u32)> {
    for (index, building) in database(m)?.into_iter().enumerate().skip(1) {
        let building = building.ok_or_else(|| "null building in database".to_string())?;
        if building.name().key(m)? == wanted {
            if building.index(m)? as u32 as usize != index {
                return Err(format!("building {wanted} is not at its index").into());
            }
            return Ok((building, index as u32));
        }
    }
    Err(refuse::no_such_building(wanted))
}

/// Whether the building stands in the province.
fn stands(m: &Memory, province: Province, index: u32) -> GResult<bool> {
    let Some(slot) = province.buildings().get(m, index as usize, MOST_BUILDINGS)? else {
        return Ok(false);
    };
    match slot.building(m)? {
        Some(b) => Ok(b.index(m)? as u32 == index),
        None => Ok(false),
    }
}

/// The building a construction is building.
fn constructed_building(m: &Memory, c: Construction) -> eu4_harmony_core_base::Result<Building> {
    Building::from_addr(c.makes(m)?).ok_or_else(|| "null building".to_string())
}

/// The building being built in the province: the construction.
fn construction(m: &Memory, province: Province) -> GResult<Option<Construction>> {
    for c in province.constructions().read(m, MOST_CONSTRUCTIONS)? {
        if c.kind(m)? == BUILDING_CONSTRUCTION {
            return Ok(Some(c));
        }
    }
    Ok(None)
}

fn province(m: &Memory, ctx: &Ctx, id: u32) -> GResult<Province> {
    if id == 0 {
        return Err(eu4_harmony_remote::checks::provinces::not_found(0).into());
    }
    let addr = with_state(|s| s.geography.province_address(m, ctx, id))?;
    Province::from_addr(addr).ok_or_else(|| "null province".to_string().into())
}

/// Whether the player can build `building` in the province, the game's
/// reasons why not, and the price. The build command's check also wants the
/// price in the treasury.
fn can_build(m: &Memory, ctx: &Ctx, province: Province, building: Building) -> GResult<Choice> {
    let (may, text) = game_string::written(m, |out| CAN_BUILD.call(m, [ctx.country.addr(), building.addr(), province.addr(), out, 0, 0, 0]).map_err(super::Fail::from))?;
    let mut price = 0i32;
    PRICE.call(m, [ctx.country.addr(), &mut price as *mut i32 as usize, building.addr(), province.addr()])?;
    let cost = vec![Amount::new(Resource::Ducats, thousandths(price))];
    let treasury = ctx.country.treasury(m)?;
    if may as u8 != 0 && price <= treasury {
        return Ok(Choice::can(cost));
    }
    let mut reasons = super::administration::reasons(&text);
    // The check leaves the price to the command's, which says nothing.
    if price > treasury {
        reasons.push(format!("the treasury has {} ducats, and this costs {}", thousandths(treasury), thousandths(price)));
    }
    Ok(Choice::cannot(reasons, cost))
}

/// Expected benefit per 1000 ducats of cost (integer thousandths). Matches
/// macrobuilder `case 5` ordering within a building while staying comparable
/// across generic manufactories with different base costs.
fn benefit_per_cost(benefit: i32, cost: i32) -> i64 {
    if cost > 0 {
        i64::from(benefit) * 1_000_000 / i64::from(cost)
    } else {
        i64::from(benefit) * 1_000
    }
}

/// Every building defined by the game and loaded mods, in database index order.
pub fn catalog(Session { m, ctx, .. }: Session) -> GResult<Vec<BuildingDefinition>> {
    let sample_province = with_state(|s| s.geography.addresses(m, &ctx))?
        .into_iter()
        .filter_map(Province::from_addr)
        .find(|p| p.owner(m).ok() == Some(ctx.player))
        .map_or(0, Province::addr);
    let mut out = Vec::new();
    for building in database(m)?.into_iter().skip(1) {
        let building = building.ok_or_else(|| "null building in database".to_string())?;
        let k = building.name().key(m)?;
        let name = game_text::plain(&game_string::written(m, |s| BUILDING_NAME.call(m, [building.addr(), s, sample_province]))?.1).trim().to_string();
        let base_cost = m.i32(building.addr() + BASE_COST)?;
        let obsoletes = match Building::from_addr(m.ptr(building.addr() + OBSOLETES)?) {
            Some(ob) if ob.index(m)? != 0 => Some(ob.name().key(m)?),
            _ => None,
        };
        let is_manufactory = building.is_goods_manufactory(m)?;
        out.push(BuildingDefinition { building: k, name, base_cost, obsoletes, is_manufactory });
    }
    Ok(out)
}

/// Tags of the player's direct subjects (`Country::SUBJECTS`).
fn subject_tags(m: &Memory, c: super::Country) -> GResult<Vec<Tag>> {
    Ok(c.subjects().read(m, MOST_SUBJECTS)?.into_iter().filter(|t| t.valid()).collect())
}

/// Macrobuilder-style candidate evaluation for `building` (or `"manufactory"`).
pub fn candidates(Session { m, ctx, .. }: Session, args::Candidates { building: asked, include_subjects }: args::Candidates) -> GResult<BuildingCandidates> {
    let treasury = ctx.country.treasury(m)?;
    let generic_manufactory = asked == GENERIC_MANUFACTORY;
    let db_ptr = m.ptr(m.at(DATABASE))?;
    let fixed_target = if generic_manufactory {
        None
    } else {
        Some(named(m, &asked)?)
    };

    let mut owners = BTreeSet::new();
    owners.insert(ctx.player.0);
    if include_subjects.unwrap_or(false) {
        for subject in subject_tags(m, ctx.country)? {
            owners.insert(subject.0);
        }
    }

    let mut candidates = Vec::new();
    for province_addr in with_state(|s| s.geography.addresses(m, &ctx))? {
        let Some(province) = Province::from_addr(province_addr) else {
            continue;
        };
        let owner = province.owner(m)?;
        if !owner.valid() || !owners.contains(&owner.0) {
            continue;
        }
        let (target, index, resolved_key) = match fixed_target {
            Some((b, i)) => (b, i, asked.clone()),
            None => {
                if db_ptr == 0 {
                    continue;
                }
                let Some(trade_good) = province.trade_good(m)? else {
                    continue;
                };
                let Some(resolved) = Building::from_addr(RESOLVE_MANUFACTORY.call(m, [db_ptr, trade_good.addr()])?) else {
                    continue;
                };
                let idx = resolved.index(m)? as u32;
                if idx == 0 {
                    continue;
                }
                (resolved, idx, resolved.name().key(m)?)
            }
        };
        if stands(m, province, index)? {
            continue;
        }

        let (may, text) = game_string::written(m, |out| CAN_BUILD.call(m, [ctx.country.addr(), target.addr(), province.addr(), out, 0, 0, 0]).map_err(super::Fail::from))?;
        let can_ignore_treasury = may as u8 != 0;
        let mut cost = 0i32;
        PRICE.call(m, [ctx.country.addr(), &mut cost as *mut i32 as usize, target.addr(), province.addr()])?;
        let can = can_ignore_treasury && cost <= treasury;
        let mut reasons = if can { Vec::new() } else { super::administration::reasons(&text) };
        if cost > treasury {
            reasons.push(format!("the treasury has {} ducats, and this costs {}", thousandths(treasury), thousandths(cost)));
        }

        let benefit = if can_ignore_treasury {
            let (mut current, mut value, mut decimals) = (0i32, 0i32, 0i32);
            BENEFIT.call(
                m,
                [
                    target.addr(),
                    province.addr(),
                    &mut current as *mut i32 as usize,
                    &mut value as *mut i32 as usize,
                    &mut decimals as *mut i32 as usize,
                    0,
                    0,
                ],
            )?;
            value
        } else {
            0
        };
        let bpc = benefit_per_cost(benefit, cost);
        let (tax, prod, mp) = geography::development_parts(m, province.addr())?;
        let development = tax.saturating_add(prod).saturating_add(mp);
        let id = province.id(m)? as u32;

        candidates.push(BuildingCandidate {
            province: ProvinceId(id),
            owner: CountryTag(owner.letters()),
            resolved_building: resolved_key,
            can,
            can_ignore_treasury,
            reasons,
            cost,
            benefit,
            benefit_per_cost: bpc,
            development,
        });
    }

    candidates.sort_by(|a, b| {
        b.benefit_per_cost
            .cmp(&a.benefit_per_cost)
            .then_with(|| b.development.cmp(&a.development))
            .then_with(|| a.province.0.cmp(&b.province.0))
    });

    Ok(BuildingCandidates { building: asked, treasury, candidates })
}

/// What the building panel offers the player in a province now, and what is
/// being built there; in the player's view not in another country's
/// province, as the province view does not show it, and an undiscovered
/// province is refused as terra incognita.
pub fn options(session: Session, args::Options { province: asked }: args::Options) -> GResult<BuildingOptions> {
    let Session { m, ctx, .. } = session;
    let ProvinceId(id) = asked;
    let province = Province::from_addr(session.readable_province(id)?).ok_or_else(|| "null province".to_string())?;
    let owner = Some(province.owner(m)?).filter(|t| t.valid());
    let owned = owner == Some(ctx.player);
    let seen = session.sees_inside(owner);
    let mut offers = Vec::new();
    let constructing = match construction(m, province)?.filter(|_| seen) {
        None => None,
        Some(c) => {
            let building = constructed_building(m, c)?;
            let builder = c.builder(m)?;
            let (may, text) = game_string::written(m, |out| CAN_CANCEL.call(m, [province.addr(), building.addr(), ctx.player.0 as usize, out]).map_err(super::Fail::from))?;
            let choice = if may as u8 != 0 { Choice::can(Vec::new()) } else { Choice::cannot(super::administration::reasons(&text), Vec::new()) };
            let key = building.name().key(m)?;
            offers.push(offer("cancel", key.clone(), choice));
            Some(BuildingConstruction {
                building: key,
                progress: thousandths(c.progress(m)?),
                finished: Date(c.end(m)?),
                builder: crate::catalogue::tag(builder),
            })
        }
    };
    for (index, building) in database(m)?.into_iter().enumerate().skip(1) {
        let building = building.ok_or_else(|| "null building in database".to_string())?;
        let key = building.name().key(m)?;
        if stands(m, province, index as u32)? {
            let choice = if owned { Choice::can(Vec::new()) } else { Choice::cannot(Vec::new(), Vec::new()) };
            offers.push(offer("destroy", key, choice));
        } else {
            offers.push(offer("build", key, can_build(m, &ctx, province, building)?));
        }
    }
    Ok(BuildingOptions { province: asked, constructing, options: offers })
}

/// One thing the building panel offers: the capability that does it,
/// `build`, `cancel` or `destroy`, for a building.
fn offer(action: &str, building: String, choice: Choice) -> BuildingOption {
    BuildingOption { action: action.into(), building, choice }
}

/// The building commands: a building by its index.
fn build_text(tag: Tag, province: u32, index: u32) -> String {
    write("constructbuilding", Block::new().word("building", index).word("province", province).tag("builder", tag.letters()))
}

fn cancel_text(tag: Tag, province: u32, index: u32) -> String {
    write("cancel_building", Block::new().tag("country", tag.letters()).word("province", province).word("building", index))
}

fn destroy_text(tag: Tag, province: u32, index: u32) -> String {
    write("destroybuilding", Block::new().word("building", index).tag("country", tag.letters()).word("province", province))
}

/// Starts building `key` in the province for the player.
pub fn build(Session { m, ctx, commands, .. }: Session, args::Build { province: ProvinceId(id), building: key }: args::Build) -> GResult<()> {
    let province = province(m, &ctx, id)?;
    let (building, index) = named(m, &key)?;
    let choice = can_build(m, &ctx, province, building)?;
    if !choice.can {
        return Err(action::not_allowed("build it there", &choice.reasons));
    }
    action::post(commands, &build_text(ctx.player, id, index), "build it")
}

/// Cancels the building the player is building in the province.
pub fn cancel(Session { m, ctx, commands, .. }: Session, args::Cancel { province: ProvinceId(id) }: args::Cancel) -> GResult<()> {
    let province = province(m, &ctx, id)?;
    let Some(c) = construction(m, province)? else {
        return Err(refuse::not_doing("building in", id));
    };
    let building = constructed_building(m, c)?;
    let (may, text) = game_string::written(m, |out| CAN_CANCEL.call(m, [province.addr(), building.addr(), ctx.player.0 as usize, out]).map_err(super::Fail::from))?;
    if may as u8 == 0 {
        return Err(action::not_allowed("cancel it there", &super::administration::reasons(&text)));
    }
    action::post(commands, &cancel_text(ctx.player, id, building.index(m)? as u32), "cancel it")
}

/// Destroys the building `key` in one of the player's provinces.
pub fn destroy(Session { m, ctx, commands, .. }: Session, args::Destroy { province: ProvinceId(id), building: key }: args::Destroy) -> GResult<()> {
    let province = province(m, &ctx, id)?;
    let (_, index) = named(m, &key)?;
    if province.owner(m)? != ctx.player {
        return Err(refuse::not_owned(id));
    }
    if !stands(m, province, index)? {
        return Err(refuse::building_absent(&key, id));
    }
    action::post(commands, &destroy_text(ctx.player, id, index), "destroy it")
}

/// Tokenizes Paradox `.gui` text, stripping `#` line comments outside quotes.
#[derive(Debug, PartialEq, Eq)]
enum GuiToken {
    Word(String),
    Str(String),
    Eq,
    LBrace,
    RBrace,
}

fn tokenize_gui(input: &str) -> Vec<GuiToken> {
    let mut out = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
        } else if b == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if b == b'=' {
            out.push(GuiToken::Eq);
            i += 1;
        } else if b == b'{' {
            out.push(GuiToken::LBrace);
            i += 1;
        } else if b == b'}' {
            out.push(GuiToken::RBrace);
            i += 1;
        } else if b == b'"' {
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != b'"' {
                i += 1;
            }
            out.push(GuiToken::Str(input[start..i].to_string()));
            if i < bytes.len() {
                i += 1;
            }
        } else {
            let start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'=' | b'{' | b'}' | b'#' | b'"') {
                i += 1;
            }
            out.push(GuiToken::Word(input[start..i].to_string()));
        }
    }
    out
}

fn token_str(t: &GuiToken) -> Option<&str> {
    match t {
        GuiToken::Str(s) | GuiToken::Word(s) => Some(s.as_str()),
        _ => None,
    }
}

fn skip_block(tokens: &[GuiToken], mut i: usize) -> usize {
    if tokens.get(i) != Some(&GuiToken::LBrace) {
        return i;
    }
    let mut depth = 0usize;
    while i < tokens.len() {
        match tokens[i] {
            GuiToken::LBrace => depth += 1,
            GuiToken::RBrace => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    break;
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    i
}

fn parse_xy(tokens: &[GuiToken], mut i: usize) -> (i32, i32, usize) {
    let (mut x, mut y) = (0, 0);
    if tokens.get(i) != Some(&GuiToken::LBrace) {
        return (x, y, i);
    }
    i += 1;
    let mut depth = 1usize;
    while i < tokens.len() && depth > 0 {
        match &tokens[i] {
            GuiToken::LBrace => {
                depth += 1;
                i += 1;
            }
            GuiToken::RBrace => {
                depth -= 1;
                i += 1;
            }
            GuiToken::Word(k) if depth == 1 && tokens.get(i + 1) == Some(&GuiToken::Eq) => {
                if let Some(v) = tokens.get(i + 2).and_then(token_str).and_then(|s| s.parse::<i32>().ok()) {
                    if k.eq_ignore_ascii_case("x") {
                        x = v;
                    } else if k.eq_ignore_ascii_case("y") {
                        y = v;
                    }
                    i += 3;
                } else {
                    i += 2;
                }
            }
            _ => i += 1,
        }
    }
    (x, y, i)
}

#[derive(Default)]
struct GuiWidget {
    name: String,
    sprite: String,
    text: String,
    format: String,
    x: i32,
    y: i32,
    max_width: i32,
    max_height: i32,
    frame: u32,
}

fn parse_widget_block(tokens: &[GuiToken], mut i: usize) -> (GuiWidget, usize) {
    let mut w = GuiWidget { frame: 1, ..GuiWidget::default() };
    if tokens.get(i) != Some(&GuiToken::LBrace) {
        return (w, i);
    }
    i += 1;
    let mut depth = 1usize;
    while i < tokens.len() && depth > 0 {
        match &tokens[i] {
            GuiToken::LBrace => {
                depth += 1;
                i += 1;
            }
            GuiToken::RBrace => {
                depth -= 1;
                i += 1;
            }
            GuiToken::Word(k) if depth == 1 && tokens.get(i + 1) == Some(&GuiToken::Eq) => {
                if tokens.get(i + 2) == Some(&GuiToken::LBrace) {
                    if k.eq_ignore_ascii_case("position") {
                        let (x, y, next) = parse_xy(tokens, i + 2);
                        w.x = x;
                        w.y = y;
                        i = next;
                    } else {
                        i = skip_block(tokens, i + 2);
                    }
                } else if let Some(val) = tokens.get(i + 2).and_then(token_str) {
                    if k.eq_ignore_ascii_case("name") {
                        w.name = val.to_string();
                    } else if k.eq_ignore_ascii_case("spriteType") || k.eq_ignore_ascii_case("quadTextureSprite") {
                        w.sprite = val.to_string();
                    } else if k.eq_ignore_ascii_case("text") {
                        w.text = val.to_string();
                    } else if k.eq_ignore_ascii_case("format") {
                        w.format = val.to_string();
                    } else if k.eq_ignore_ascii_case("maxWidth") {
                        w.max_width = val.parse().unwrap_or(0);
                    } else if k.eq_ignore_ascii_case("maxHeight") {
                        w.max_height = val.parse().unwrap_or(0);
                    } else if k.eq_ignore_ascii_case("frame") {
                        w.frame = val.parse::<u32>().unwrap_or(1).max(1);
                    }
                    i += 3;
                } else {
                    i += 2;
                }
            }
            _ => i += 1,
        }
    }
    (w, i)
}

/// Parses every `windowType` inside a `.gui` file that represents the native
/// building panel (`new_buildings_entry2`, `new_buildings_entry`, or any
/// window containing `build_marketplace`) and returns the richest candidate.
fn parse_building_panel_gui(
    source: &str,
    valid_buildings: &HashSet<String>,
    resolve_text: &impl Fn(&str) -> String,
) -> Option<BuildingPanel> {
    let tokens = tokenize_gui(source);
    let mut best: Option<(bool, BuildingPanel)> = None;
    let mut i = 0;
    while i + 2 < tokens.len() {
        let is_window = matches!(&tokens[i], GuiToken::Word(w) if w.eq_ignore_ascii_case("windowType"))
            && tokens[i + 1] == GuiToken::Eq
            && tokens[i + 2] == GuiToken::LBrace;
        if !is_window {
            i += 1;
            continue;
        }
        // Inspect direct children of this windowType without skipping nested windows
        // (we only advance `i` by 3 so nested windowTypes inside parent windows are still visited).
        let mut cur = i + 3;
        let mut depth = 1usize;
        let mut win_name = String::new();
        let mut icons = Vec::new();
        let mut labels = Vec::new();
        let mut slots = Vec::new();
        let mut seen_slots = HashSet::new();
        while cur < tokens.len() && depth > 0 {
            match &tokens[cur] {
                GuiToken::LBrace => {
                    depth += 1;
                    cur += 1;
                }
                GuiToken::RBrace => {
                    depth -= 1;
                    cur += 1;
                }
                GuiToken::Word(k) if depth == 1 && tokens.get(cur + 1) == Some(&GuiToken::Eq) => {
                    if k.eq_ignore_ascii_case("name") {
                        if let Some(val) = tokens.get(cur + 2).and_then(token_str) {
                            win_name = val.to_string();
                            cur += 3;
                            continue;
                        }
                    }
                    if tokens.get(cur + 2) == Some(&GuiToken::LBrace) {
                        if k.eq_ignore_ascii_case("iconType") {
                            let (w, next) = parse_widget_block(&tokens, cur + 2);
                            if !w.sprite.is_empty() && !w.name.eq_ignore_ascii_case("current_building") && w.x >= 0 && w.y >= 0 {
                                icons.push(BuildingPanelIcon { sprite: w.sprite, frame: w.frame, x: w.x, y: w.y });
                            }
                            cur = next;
                            continue;
                        } else if k.eq_ignore_ascii_case("instantTextBoxType") {
                            let (w, next) = parse_widget_block(&tokens, cur + 2);
                            let is_cost = w.name.ends_with("_cost") || w.text.starts_with("2000") || w.text == "...";
                            if !is_cost && !w.text.is_empty() && w.x >= 0 && w.y >= 0 {
                                let align = match w.format.to_ascii_lowercase().as_str() {
                                    "centre" | "center" => "center",
                                    "right" => "right",
                                    _ => "left",
                                }
                                .to_string();
                                let resolved = resolve_text(&w.text);
                                labels.push(BuildingPanelLabel {
                                    text: if resolved.is_empty() { w.text } else { resolved },
                                    x: w.x,
                                    y: w.y,
                                    width: w.max_width.max(40),
                                    height: w.max_height.max(18),
                                    align,
                                });
                            }
                            cur = next;
                            continue;
                        } else if k.eq_ignore_ascii_case("checkboxType") || k.eq_ignore_ascii_case("guiButtonType") {
                            let (w, next) = parse_widget_block(&tokens, cur + 2);
                            if let Some(key) = w.name.strip_prefix("build_") {
                                let valid = key == GENERIC_MANUFACTORY || valid_buildings.contains(key);
                                if valid && w.x >= 0 && w.y >= 0 && seen_slots.insert(key.to_string()) {
                                    slots.push(BuildingPanelSlot {
                                        building: key.to_string(),
                                        sprite: format!("GFX_{key}"),
                                        x: w.x,
                                        y: w.y,
                                    });
                                }
                            }
                            cur = next;
                            continue;
                        } else {
                            cur = skip_block(&tokens, cur + 2);
                            continue;
                        }
                    }
                    cur += 2;
                }
                _ => cur += 1,
            }
        }
        let preferred = win_name.eq_ignore_ascii_case("new_buildings_entry2") || win_name.eq_ignore_ascii_case("new_buildings_entry");
        if !slots.is_empty() && (preferred || slots.iter().any(|s| s.building == "marketplace")) {
            let mut max_x = 396;
            let mut max_y = 0;
            for s in &slots {
                max_x = max_x.max(s.x + 52);
                max_y = max_y.max(s.y + 68);
            }
            for ic in &icons {
                max_x = max_x.max(ic.x + 48);
                max_y = max_y.max(ic.y + 42);
            }
            for l in &labels {
                max_x = max_x.max(l.x + l.width.min(180));
                max_y = max_y.max(l.y + l.height);
            }
            let panel = BuildingPanel { width: max_x, height: max_y, icons, labels, slots };
            let replace = match &best {
                None => true,
                Some((best_pref, best_panel)) => (panel.slots.len(), preferred) > (best_panel.slots.len(), *best_pref),
            };
            if replace {
                best = Some((preferred, panel));
            }
        }
        i += 3;
    }
    best.map(|(_, p)| p)
}

/// Effective native building panel layout parsed from the loaded `.gui` files.
pub fn panel(Session { m, .. }: Session) -> GResult<BuildingPanel> {
    let mut valid = HashSet::new();
    for building in database(m)?.into_iter().skip(1) {
        let building = building.ok_or_else(|| "null building in database".to_string())?;
        valid.insert(building.name().key(m)?);
    }
    let resolve_text = |text_key: &str| {
        game_string::unformatted(m, text_key)
            .ok()
            .map(|raw| game_text::plain(&raw).trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| text_key.to_string())
    };
    let candidates = [
        "interface/provinceview.gui",
        "interface/macrobuildinterface_override.gui",
        "interface/macrobuildinterface.gui",
    ];
    let mut best: Option<BuildingPanel> = None;
    for path in candidates {
        let Ok(bytes) = physfs::read(path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        if let Some(parsed) = parse_building_panel_gui(&text, &valid, &resolve_text) {
            if best.as_ref().is_none_or(|b| parsed.slots.len() > b.slots.len()) {
                best = Some(parsed);
            }
        }
    }
    best.ok_or_else(|| "could not parse native building panel from interface/*.gui".to_string().into())
}

crate::catalogue::bind! {
    eu4_harmony_remote::buildings: BuildingRequest => BuildingAnswer;
    Catalog => catalog;
    Panel => panel;
    Candidates => candidates;
    Options => options;
    Build => build;
    Cancel => cancel;
    Destroy => destroy;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::As;
    use eu4_harmony_core_native::objects::{list, Country};

    const CAS: Tag = Tag(0x0100_0001_0053_4143);

    #[test]
    fn the_commands_name_the_building_by_its_index() {
        assert_eq!(build_text(CAS, 217, 12), r#"constructbuilding={ building=12 province=217 builder="CAS" }"#);
        assert_eq!(cancel_text(CAS, 217, 12), r#"cancel_building={ country="CAS" province=217 building=12 }"#);
        assert_eq!(destroy_text(CAS, 217, 12), r#"destroybuilding={ building=12 country="CAS" province=217 }"#);
    }

    use crate::fake_game::buffers::{byz, tur};
    use crate::game::{
        buffers::{self, write_reason, Image, Object, Provinces},
        commands::record,
        Caller, Fail, Status,
    };

    /// The build check: any building but a temple, as the game writes why.
    extern "C" fn can_build(_: usize, building: usize, _: usize, out: usize) -> usize {
        if game_string::key(&Memory { base: 0 }, building + Building::NAME).unwrap() == "temple" {
            unsafe { write_reason(out, b"- needs a tech") };
            return 0;
        }
        1
    }

    /// Every building's price: 100 ducats.
    extern "C" fn price(_: usize, out: *mut i32) -> usize {
        unsafe { *out = 100_000 };
        0
    }

    /// The Ottomans with `treasury` thousandths of ducats, and the building
    /// database of the marketplace, the temple and the workshop (indices 1
    /// to 3). Province 1 is theirs, with a marketplace, and a workshop half
    /// built by them; province 2 is Byzantium's, with a marketplace; province
    /// 3 is theirs, with nothing.
    struct Ottomans {
        _image: Image,
        _provinces: Provinces,
        _objects: Vec<Object>,
        session: Session,
    }

    fn ottomans(treasury: i32) -> Ottomans {
        let image = Image::new();
        image
            .strings()
            .function(CAN_BUILD.rva(), can_build as *const ())
            .function(PRICE.rva(), price as *const ())
            .function(CAN_CANCEL.rva(), buffers::yes as *const ());
        let building = |index: u32, key: &str| Object::new(Building::NAME + 0x20).u32(Building::INDEX, index).string(Building::NAME, key);
        let (none, marketplace, temple, workshop) = (building(0, ""), building(1, "marketplace"), building(2, "temple"), building(3, "workshop"));
        let database = Object::new(BY_INDEX + 16).vector(BY_INDEX, &[none.at() as u64, marketplace.at() as u64, temple.at() as u64, workshop.at() as u64]);
        image.u64(DATABASE, database.at() as u64);
        let slots = Object::new(4 * Province::BUILDING_SLOT).u64(Province::BUILDING_SLOT, marketplace.at() as u64);
        let (begin, end) = (slots.at() as u64, (slots.at() + 4 * Province::BUILDING_SLOT) as u64);
        let construction = Object::new(Construction::BUILDER + 8)
            .u32(Construction::KIND, BUILDING_CONSTRUCTION)
            .u64(Construction::MAKES, workshop.at() as u64)
            .i32(Construction::PROGRESS, 500)
            .i32(Construction::END, 7)
            .u64(Construction::BUILDER, tur().0);
        let node = Object::new(list::NODE_SIZE).u64(list::ITEM, construction.at() as u64);
        let provinces = Provinces::new(&image, 4);
        provinces.owner(1, tur()).u64(1, Province::BUILDINGS, begin).u64(1, Province::BUILDINGS + 8, end).u64(1, Province::CONSTRUCTIONS, node.at() as u64);
        provinces.owner(2, byz()).u64(2, Province::BUILDINGS, begin).u64(2, Province::BUILDINGS + 8, end);
        provinces.owner(3, tur());
        let player = Object::country(tur(), Country::TREASURY + 4).i32(Country::TREASURY, treasury);
        let countries = Object::countries(&[&player]);
        let session = buffers::session(image.memory(), provinces.world(), tur(), player.at(), countries.at(), Caller::Remote(As::Player));
        let objects = vec![none, marketplace, temple, workshop, database, slots, construction, node, player, countries];
        Ottomans { _image: image, _provinces: provinces, _objects: objects, session }
    }

    fn refused(result: GResult<()>) -> (Status, String) {
        let Err(Fail { status, message }) = result else { panic!("{result:?} was posted") };
        (status, message)
    }

    #[test]
    fn the_panel_offers_cancelling_destroying_and_building_with_the_game_s_reasons() {
        let player = ottomans(500_000);
        let BuildingOptions { constructing, options: offers, .. } = options(player.session, args::Options { province: ProvinceId(1) }).unwrap();
        assert_eq!(
            constructing,
            Some(BuildingConstruction { building: "workshop".into(), progress: 0.5, finished: Date(7), builder: crate::catalogue::tag(tur()) })
        );
        let summary: Vec<_> = offers.iter().map(|o| (o.action.as_str(), o.building.as_str(), o.choice.can)).collect();
        assert_eq!(summary, [("cancel", "workshop", true), ("destroy", "marketplace", true), ("build", "temple", false), ("build", "workshop", true)]);
        assert_eq!(
            (offers[2].choice.reasons.clone(), offers[2].choice.cost.clone()),
            (vec!["needs a tech".to_string()], vec![Amount::new(Resource::Ducats, 100.0)])
        );
        // Another country's building is not the player's to destroy.
        let theirs = options(player.session, args::Options { province: ProvinceId(2) }).unwrap().options;
        assert_eq!((theirs[0].action.as_str(), theirs[0].choice.can), ("destroy", false));
    }

    #[test]
    fn building_cancelling_and_destroying_post_the_panel_s_commands_by_index() {
        let player = ottomans(500_000);
        build(player.session, args::Build { province: ProvinceId(3), building: "workshop".into() }).unwrap();
        cancel(player.session, args::Cancel { province: ProvinceId(1) }).unwrap();
        destroy(player.session, args::Destroy { province: ProvinceId(1), building: "marketplace".into() }).unwrap();
        assert_eq!(
            record::posted(),
            [
                r#"constructbuilding={ building=3 province=3 builder="TUR" }"#,
                r#"cancel_building={ country="TUR" province=1 building=3 }"#,
                r#"destroybuilding={ building=1 country="TUR" province=1 }"#,
            ]
        );
    }

    #[test]
    fn what_the_player_cannot_build_cancel_or_destroy_is_refused() {
        let player = ottomans(500_000);
        let session = player.session;
        assert_eq!(refused(build(session, args::Build { province: ProvinceId(3), building: "temple".into() })), (Status::Rejected, "needs a tech".into()));
        assert_eq!(
            refused(build(session, args::Build { province: ProvinceId(3), building: "palace".into() })),
            (Status::InvalidArgument, "no building palace".into())
        );
        assert_eq!(refused(cancel(session, args::Cancel { province: ProvinceId(3) })), (Status::Rejected, "the player is not building in province 3".into()));
        assert_eq!(
            refused(destroy(session, args::Destroy { province: ProvinceId(2), building: "marketplace".into() })),
            (Status::Rejected, "the player does not own province 2".into())
        );
        assert_eq!(
            refused(destroy(session, args::Destroy { province: ProvinceId(1), building: "temple".into() })),
            (Status::Rejected, "there is no temple in province 1".into())
        );
        assert_eq!(refused(build(session, args::Build { province: ProvinceId(0), building: "workshop".into() })).0, Status::NotFound);
        // A test has one world of provinces at a time.
        drop(player);
        let poor = ottomans(50_000);
        assert_eq!(
            refused(build(poor.session, args::Build { province: ProvinceId(3), building: "workshop".into() })),
            (Status::Rejected, "the treasury has 50 ducats, and this costs 100".into())
        );
        assert!(record::posted().is_empty());
    }

    #[test]
    fn options_refuses_undiscovered_provinces_in_player_view_and_hides_foreign_construction() {
        let player = ottomans(500_000);
        // Mark province 2 undiscovered for TUR (index 0 clear in discovery bitset).
        let discovered = Object::new(16);
        player._provinces.u8(2, Province::FOGGED, Province::UNDISCOVERED_BIT).u64(2, Province::DISCOVERED_BY, discovered.at() as u64);

        // Full view still reads province 2.
        assert!(options(player.session, args::Options { province: ProvinceId(2) }).is_ok());

        // Player's view refuses undiscovered province 2 as terra incognita.
        let player_view = player.session.with_view(crate::game::View::Player);
        let err = options(player_view, args::Options { province: ProvinceId(2) }).unwrap_err();
        assert_eq!(err.status, Status::NotFound);
        assert!(err.message.contains("discovered"), "{}", err.message);

        // Once discovered, player's view reads province 2 but hides foreign construction.
        let index = tur().index() as u16 as usize;
        let discovered_tur = Object::new((index / 32 + 1) * 4).u32(index / 32 * 4, 1u32 << (index % 32));
        player._provinces.u64(2, Province::DISCOVERED_BY, discovered_tur.at() as u64);
        assert!(options(player_view, args::Options { province: ProvinceId(2) }).unwrap().constructing.is_none());
        drop(discovered);
        drop(discovered_tur);
    }

    extern "C" fn stub_building_name(building: usize, out: usize, _province: usize) -> usize {
        let key = game_string::key(&Memory { base: 0 }, building + Building::NAME).unwrap();
        let label = format!("Loc({key})");
        unsafe { write_reason(out, label.as_bytes()) };
        out
    }

    extern "C" fn stub_price(_country: usize, out: *mut i32, building: usize, province: usize) -> usize {
        let id = unsafe { *(province as *const u32).byte_add(Province::ID) };
        let base = unsafe { *(building as *const i32).byte_add(BASE_COST) };
        unsafe { *out = if id == 1 { base / 2 } else { base } };
        out as usize
    }

    extern "C" fn stub_benefit(_building: usize, province: usize, current: *mut i32, benefit: *mut i32, decimals: *mut i32, _: usize, _: usize) -> usize {
        let id = unsafe { *(province as *const u32).byte_add(Province::ID) };
        unsafe {
            *current = 0;
            *decimals = 2;
            *benefit = match id {
                1 => 200, // cost 50k -> bpc 4000
                2 => 500, // subject province, cost 100k -> bpc 5000
                3 => 300, // cost 100k -> bpc 3000
                _ => 0,
            };
        }
        0
    }

    extern "C" fn stub_resolve_manufactory(db: usize, trade_good: usize) -> usize {
        let begin = unsafe { *((db + BY_INDEX) as *const *const usize) };
        if trade_good == 0xdead {
            unsafe { *begin.add(4) } // textile at index 4
        } else {
            unsafe { *begin } // index 0 placeholder
        }
    }

    #[test]
    fn catalog_and_candidates_rank_by_benefit_per_cost_support_subjects_and_resolve_manufactories() {
        extern "C" fn stub_base_tax(_: usize, out: usize, province: usize) -> usize {
            unsafe { *(out as *mut i32) = *((province + Province::BASE_TAX) as *const i32) };
            out
        }
        extern "C" fn stub_base_prod(_: usize, out: usize, province: usize) -> usize {
            unsafe { *(out as *mut i32) = *((province + Province::BASE_PRODUCTION) as *const i32) };
            out
        }
        extern "C" fn stub_base_mp(_: usize, out: usize, province: usize) -> usize {
            unsafe { *(out as *mut i32) = *((province + Province::BASE_MANPOWER) as *const i32) };
            out
        }

        let image = Image::new();
        image
            .strings()
            .function(CAN_BUILD.rva(), can_build as *const ())
            .function(PRICE.rva(), stub_price as *const ())
            .function(BUILDING_NAME.rva(), stub_building_name as *const ())
            .function(BENEFIT.rva(), stub_benefit as *const ())
            .function(RESOLVE_MANUFACTORY.rva(), stub_resolve_manufactory as *const ())
            .function(0x6de7a0, stub_base_tax as *const ())
            .function(0x6de830, stub_base_prod as *const ())
            .function(0x6de8c0, stub_base_mp as *const ());

        let make_building = |index: u32, key: &str, cost: i32, obsoletes: u64, goods: i32, excluded: u8| {
            Object::new(Building::NOT_GENERIC_MANUFACTORY + 8)
                .u32(Building::INDEX, index)
                .u64(OBSOLETES, obsoletes)
                .string(Building::NAME, key)
                .i32(BASE_COST, cost)
                .i32(Building::MANUFACTORY_GOODS_COUNT, goods)
                .u8(Building::NOT_GENERIC_MANUFACTORY, excluded)
        };
        let none = make_building(0, "", 0, 0, 0, 0);
        let workshop = make_building(1, "workshop", 100_000, 0, 0, 0);
        let counting = make_building(2, "counting_house", 400_000, workshop.at() as u64, 0, 0);
        let furnace = make_building(3, "furnace", 500_000, 0, 1, 1);
        let textile = make_building(4, "textile", 500_000, 0, 2, 0);
        let database = Object::new(BY_INDEX + 16).vector(
            BY_INDEX,
            &[none.at() as u64, workshop.at() as u64, counting.at() as u64, furnace.at() as u64, textile.at() as u64],
        );
        image.u64(DATABASE, database.at() as u64);

        let provinces = Provinces::new(&image, 4);
        provinces.owner(1, tur()).i32(1, Province::BASE_TAX, 5_000).u64(1, Province::TRADE_GOOD, 0xdead);
        provinces.owner(2, byz()).i32(2, Province::BASE_TAX, 8_000).u64(2, Province::TRADE_GOOD, 0xbeef);
        provinces.owner(3, tur()).i32(3, Province::BASE_TAX, 12_000).u64(3, Province::TRADE_GOOD, 0xdead);

        let player = Object::country(tur(), Country::SUBJECTS + 24).i32(Country::TREASURY, 75_000).vector(Country::SUBJECTS, &[byz().0]);
        let countries = Object::countries(&[&player]);
        let session = buffers::session(image.memory(), provinces.world(), tur(), player.at(), countries.at(), Caller::Remote(As::Player));

        let cat = catalog(session).unwrap();
        assert_eq!(cat.len(), 4);
        assert_eq!(cat[0], BuildingDefinition { building: "workshop".into(), name: "Loc(workshop)".into(), base_cost: 100_000, obsoletes: None, is_manufactory: false });
        assert_eq!(cat[1].obsoletes.as_deref(), Some("workshop"));
        assert!(!cat[2].is_manufactory, "furnace is excluded from generic manufactory resolution");
        assert!(cat[3].is_manufactory);

        // Player-only workshop: province 1 (bpc 4000, cost 50k <= 75k -> can=true) beats province 3 (bpc 3000, cost 100k > 75k -> can=false, can_ignore_treasury=true).
        let own = candidates(session, args::Candidates { building: "workshop".into(), include_subjects: Some(false) }).unwrap();
        assert_eq!(own.treasury, 75_000);
        let summary: Vec<_> = own.candidates.iter().map(|c| (c.province.0, c.can, c.can_ignore_treasury, c.cost, c.benefit_per_cost)).collect();
        assert_eq!(summary, [(1, true, true, 50_000, 4_000), (3, false, true, 100_000, 3_000)]);

        // Including subjects puts BYZ province 2 (bpc 5000) first.
        let with_sub = candidates(session, args::Candidates { building: "workshop".into(), include_subjects: Some(true) }).unwrap();
        let ids: Vec<_> = with_sub.candidates.iter().map(|c| (c.province.0, c.owner)).collect();
        assert_eq!(ids, [(2, CountryTag(*b"BYZ")), (1, CountryTag(*b"TUR")), (3, CountryTag(*b"TUR"))]);

        // Generic manufactory resolves only provinces with matching trade good (1 and 3 -> textile), skipping 2.
        let mfg = candidates(session, args::Candidates { building: "manufactory".into(), include_subjects: Some(true) }).unwrap();
        let mfg_ids: Vec<_> = mfg.candidates.iter().map(|c| (c.province.0, c.resolved_building.as_str())).collect();
        assert_eq!(mfg_ids, [(1, "textile"), (3, "textile")]);

        // Unknown building key is rejected as invalid_argument.
        let err = candidates(session, args::Candidates { building: "nonexistent".into(), include_subjects: None }).unwrap_err();
        assert_eq!(err.status, Status::InvalidArgument);

        drop((none, workshop, counting, furnace, textile, database, provinces, player, countries, image));
    }

    #[test]
    fn parse_building_panel_gui_extracts_banners_labels_arrows_and_mod_slots() {
        let gui = r#"
        guiTypes = {
            windowType = {
                name = "new_buildings_entry2"
                position = { x = 0 y = 0 }
                size = { x = 400 y = 480 }
                iconType = { name = "trade_banner" position = { x = 4 y = 0 } spriteType = "GFX_banner_left_3" }
                instantTextBoxType = { name = "title_trade" position = { x = 44 y = 9 } maxWidth = 120 maxHeight = 18 text = "TRADE" }
                iconType = { name = "trade_icon" spriteType = "GFX_macro_buildings_category_strip" position = { x = 15 y = 3 } frame = 1 }
                checkboxType = { name = "build_marketplace" position = { x = 9 y = 32 } quadTextureSprite = "GFX_courthouse_muslimgfx" }
                instantTextBoxType = { name = "marketplace_cost" position = { x = 9 y = 82 } text = "2000" }
                iconType = { name = "arrow" position = { x = 53 y = 41 } spriteType = "GFX_building_upgrade_icon" }
                checkboxType = { name = "build_custom_canal" position = { x = 61 y = 32 } quadTextureSprite = "GFX_courthouse_muslimgfx" }
                checkboxType = { name = "build_removed_building" position = { x = 113 y = 32 } quadTextureSprite = "GFX_courthouse_muslimgfx" }
                checkboxType = { name = "build_manufactory" position = { x = 9 y = 420 } quadTextureSprite = "GFX_courthouse_muslimgfx" }
                iconType = { name = "current_building" spriteType = "GFX_unitpanel_button_large_glow" position = { x = 0 y = 0 } }
            }
        }
        "#;
        let valid: HashSet<String> = ["marketplace", "custom_canal"].into_iter().map(String::from).collect();
        let panel = parse_building_panel_gui(gui, &valid, &|k| format!("Loc({k})")).unwrap();
        assert_eq!(panel.icons.len(), 3, "current_building glow is skipped");
        assert_eq!(panel.icons[0], BuildingPanelIcon { sprite: "GFX_banner_left_3".into(), frame: 1, x: 4, y: 0 });
        assert_eq!(panel.labels.len(), 1, "cost placeholders are skipped");
        assert_eq!(panel.labels[0].text, "Loc(TRADE)");
        let keys: Vec<_> = panel.slots.iter().map(|s| (s.building.as_str(), s.sprite.as_str(), s.x, s.y)).collect();
        assert_eq!(
            keys,
            [
                ("marketplace", "GFX_marketplace", 9, 32),
                ("custom_canal", "GFX_custom_canal", 61, 32),
                ("manufactory", "GFX_manufactory", 9, 420),
            ]
        );
    }
}
