//! Monuments: the great projects in the world and in the acting country's
//! provinces, monuments and canals, and what the monuments window's buttons
//! do through the game's own commands: upgrading, building, moving, canceling
//! and boosting (docs/game/provinces/institutions-ages-monuments.md,
//! "Monuments" and "Great projects' other commands").
use super::commands::{write, Block};
use super::content::{self, checks};
use super::{
    action, commands, country, country_and_subjects, country_named, fail, named as tag_named, provinces_owned_by_any, thousandths, with_state, Ctx, Fail,
    GResult, InWorld, Session, Status, Tag, View, WorldSession,
};
use eu4_harmony_core_native::containers;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::{Construction, Country, GreatProject, GreatProjectDef, GreatProjects, Province, World};
use eu4_harmony_core_native::points::{GameFunction, Point};
use eu4_harmony_remote::choices::{Amount, Choice, Resource};
use eu4_harmony_remote::monuments::{args, Buildable, MonumentConstruction, MonumentKind, MonumentOption, WorldMonument};
use eu4_harmony_remote::{Date, ProvinceId};

/// `CGreatProject` vtable.
const GREAT_PROJECT_CLASS: usize = 0x1cb4428;
/// `(project, country, flag, reasons) -> bool`: whether the country may
/// upgrade the project to its next tier, writing why not into the
/// `std::string` reasons, as the upgrade command's check asks it (with no
/// flag and no reasons): its vtable's `+0x60`.
const CAN_UPGRADE: GameFunction<4> = GameFunction::at(0x7d1560);
/// `(project, out, country, explanation or null) -> out`: modifier-adjusted
/// upgrade duration to the next tier, i32 thousandths of days into `out`: its
/// vtable's `+0x68` (truncated with `/ 1000` to whole days by both tooltip
/// `0x7d1830` and construction start `0x25eca0`).
const UPGRADE_TIME: GameFunction<4> = GameFunction::at(0x7d1730);
/// `(project, out, country, explanation or null)`: what upgrading the
/// project to its next tier costs the country, i32 thousandths of a ducat
/// into `out`: its vtable's `+0x70`.
const COST: GameFunction<4> = GameFunction::at(0x7d17a0);
/// `(definition, country, province, reasons, flag) -> bool`: whether the
/// country may build the great project the world does not have yet in the
/// province, writing why not into the `std::string` reasons, as the build
/// command's check asks it (with no reasons): no, without a reason, for one
/// the world has; its site; the province the country's and in its control,
/// not besieged, not a colony; the cost; its requirements.
const CAN_BUILD: GameFunction<5> = GameFunction::at(0x7d49d0);
/// `(definition, out, country, province, explanation or null)`: what
/// building the great project in the province costs the country, i32
/// thousandths of a ducat into `out`, from the definition's own cost.
const BUILD_COST: GameFunction<5> = GameFunction::at(0x7d7b80);
/// `(project, country, province, flag, reasons) -> bool`: whether the
/// country may move the project to the province, writing why not into the
/// `std::string` reasons, as the move command's check asks it (with no
/// reasons): its vtable's `+0x98`.
const CAN_MOVE: GameFunction<5> = GameFunction::at(0x7d1ef0);
/// `(project, out, country, province)`: what moving the project to the
/// province costs the country, i32 thousandths of a ducat into `out`, by
/// the distance; 0 where there is no route: its vtable's `+0xa8`, as the
/// move check asks it.
const MOVE_COST: GameFunction<4> = GameFunction::at(0x7d2550);
/// `(construction, reasons) -> bool`: whether its builder may bring the
/// great project's construction forward with manpower, or with money,
/// writing why not into the `std::string` reasons when it is not null, as
/// the window's boost buttons ask it.
const CAN_BOOST_MANPOWER: GameFunction<2> = GameFunction::at(0x25faf0);
const CAN_BOOST_MONEY: GameFunction<2> = GameFunction::at(0x25fbf0);
/// What a boost costs: defines, the manpower in men (i32, as the country
/// keeps it at [`Country::MANPOWER`]) and the money in thousandths of a
/// ducat (i32).
const BOOST_MANPOWER: usize = 0x233da2c;
const BOOST_MONEY: usize = 0x233da30;
/// Whole days (stored as i32 thousandths of days, truncated with `/ 1000` by
/// `0x26b8e0`) removed by one manpower or money boost.
const BOOST_MANPOWER_DAYS: usize = 0x233e354;
const BOOST_MONEY_DAYS: usize = 0x233e358;
/// The tier past which a project is not upgraded.
const LAST_TIER: u8 = 3;
const MOST: usize = 10_000;
/// The constructions a province may have at once, at most.
const MOST_CONSTRUCTIONS: usize = 64;

pub fn points() -> Vec<Point> {
    vec![
        Point::keep(CAN_UPGRADE, "48 89 5c 24 08 48 89 74 24 10 48 89 7c 24 18 55", "great project upgrade check"),
        Point::method(GREAT_PROJECT_CLASS, 0x68, UPGRADE_TIME.rva(), "great project upgrade duration slot"),
        Point::keep(UPGRADE_TIME, "48 89 5c 24 08 57 48 83 ec 30 44 0f b6 91 e4 05 00 00 49 8b d9 41 80 fa 03", "great project upgrade duration")
            .uses(&[GreatProject::TIER]),
        Point::keep(COST, "48 89 5c 24 08 57 48 83 ec 30 44 0f b6 91 e4 05 00 00", "great project upgrade cost").uses(&[GreatProject::TIER]),
        // The projects in a country: the manager's array, each project's
        // province.
        Point::keep(0x92d949usize, "48 8b 90 b0 25 00 00 48 8b 5a 58 48 63 42 64", "great projects")
            .uses(&[World::GREAT_PROJECTS, GreatProjects::DATA, GreatProjects::COUNT]),
        Point::keep(0x92d974usize, "48 63 83 e0 05 00 00", "great project province").uses(&[GreatProject::PROVINCE]),
        Point::keep(0x7d30fbusize, "48 63 48 14 48 69 c1 e8 05 00 00 49 03 42 58", "great project size").uses(&[GreatProject::SIZE]),
        // The upgrade check: the tier, the definition and its kind.
        Point::keep(0x7d159eusize, "0f b6 8b e4 05 00 00", "great project tier").uses(&[GreatProject::TIER]),
        Point::keep(0x7d15bfusize, "48 8b 43 10", "great project definition").uses(&[GreatProject::DEFINITION]),
        Point::keep(0x7d15dcusize, "0f b6 88 36 1d 00 00", "great project kind").uses(&[GreatProjectDef::KIND]),
        // The upgrade command's writer writes the definition's key.
        Point::keep(0x26a7b2usize, "48 8b 19 48 8b fa 48 8b f1 ba a5 2f 00 00 48 8b cf", "great project key"),
        // Building: the check, which finds the project and asks whether the
        // world has it, then its site and whether it may stand anywhere,
        // then the cost against the treasury.
        Point::keep(CAN_BUILD, "48 89 5c 24 08 48 89 74 24 10 48 89 7c 24 18 55 41 54 41 55 41 56 41 57", "great project build check"),
        Point::keep(0x7d4858usize, "80 be 34 1d 00 00 00 75 4a 8b 86 30 1d 00 00", "great project site")
            .uses(&[GreatProjectDef::MOVABLE, GreatProjectDef::SITE]),
        Point::keep(0x7d4c32usize, "e8 49 2f 00 00 8b 5c 24 30 41 3b 9f b0 0b 00 00", "great project build cost").uses(&[Country::TREASURY]),
        Point::keep(BUILD_COST, "48 89 5c 24 10 48 89 6c 24 18 56 57 41 56 48 81", "great project build cost function"),
        // The build command's check asks it with the definition, the
        // country and the province.
        Point::keep(0x26b5a3usize, "e8 28 94 56 00", "constructgreatproject check"),
        // Moving: the move command's check asks the project's +0x98 with
        // the target province, and its +0xa8 is the cost.
        Point::keep(CAN_MOVE, "48 89 5c 24 10 44 88 4c 24 20 4c 89 44 24 18 55 56 57 41 54 41 55 41 56 41 57", "great project move check"),
        Point::keep(0x26b8a4usize, "4c 8b 91 98 00 00 00", "move_great_project check"),
        Point::keep(MOVE_COST, "48 89 5c 24 18 57 48 83 ec 30 4d 8b d0 48 8b fa 48 63 81 e0 05 00 00", "great project move cost").uses(&[GreatProject::PROVINCE]),
        // The move check asks the cost with the country and the province.
        Point::keep(0x7d2390usize, "49 8b 07 4c 8b cb 4d 8b c4 48 8d 95 b0 00 00 00 49 8b cf ff 90 a8 00 00 00", "great project move check's cost"),
        // Boosting: the checks, the defines they compare, and the builder
        // the cancel and boost commands' checks compare.
        Point::keep(CAN_BOOST_MANPOWER, "40 53 48 83 ec 40 48 8b 81 88 00 00 00 48 8b", "great project manpower boost check")
            .uses(&[Construction::BUILDER]),
        Point::keep(0x25fb1dusize, "44 8b 80 b8 0d 00 00 44 39 05 01 df 0d 02", "great project manpower boost define")
            .uses(&[Country::MANPOWER, BOOST_MANPOWER]),
        Point::keep(CAN_BOOST_MONEY, "40 53 48 83 ec 40 48 8b 81 88 00 00 00 48 8b", "great project money boost check")
            .uses(&[Construction::BUILDER]),
        Point::keep(0x25fc19usize, "8b 05 11 de 0d 02 4f 8b 0c c8 41 39 81 b0 0b 00 00", "great project money boost define")
            .uses(&[BOOST_MONEY, Country::TREASURY]),
        Point::keep(0x26bdccusize, "b8 d3 4d 62 10 f7 2d 7d 25 0d 02 c1 fa 06 8b c2 c1 e8 1f 03 d0", "great project manpower boost days define")
            .uses(&[BOOST_MANPOWER_DAYS]),
        Point::keep(0x26ba68usize, "b8 d3 4d 62 10 f7 2d e5 28 0d 02 c1 fa 06 8b c2 c1 e8 1f 03 d0", "great project money boost days define")
            .uses(&[BOOST_MONEY_DAYS]),
        Point::keep(0x272c93usize, "48 8b 90 88 00 00 00", "cancel_great_project builder").uses(&[Construction::BUILDER]),
        Point::keep(0x272ce3usize, "48 8b 9c 19 d8 04 00 00", "great project constructions").uses(&[Province::CONSTRUCTIONS]),
        // The window's cancel button names the construction's project by
        // what it makes.
        Point::keep(0x1398a8dusize, "4c 8b 82 80 00 00 00", "great project construction's project").uses(&[Construction::MAKES]),
    ]
}

/// A built great project standing in an owned province.
struct Standing {
    project: GreatProject,
    definition: GreatProjectDef,
    key: String,
    province: u32,
    owner: Tag,
}

/// Every great project the world keeps, built or not: its handle, definition,
/// key, and province, 0 for one the world does not have.
fn every(m: &Memory, ctx: &impl InWorld) -> GResult<Vec<(GreatProject, GreatProjectDef, String, i32)>> {
    let Some(manager) = ctx.world().great_projects(m)? else {
        return Err("no great projects manager".to_string().into());
    };
    let data = manager.data(m)?;
    let count = containers::bounded(manager.count(m)?, MOST)?;
    let mut out = Vec::new();
    for i in 0..count {
        let project = GreatProject::from_addr(data + i * GreatProject::SIZE).ok_or_else(|| "null great project".to_string())?;
        let definition = project.definition(m)?.ok_or_else(|| "great project without definition".to_string())?;
        let key = definition.key().key(m)?;
        out.push((project, definition, key, project.province(m)?));
    }
    Ok(out)
}

/// Built great projects standing in provinces owned by any tag in `owners`,
/// in the manager's order.
fn owned_standing(m: &Memory, ctx: &Ctx, owners: &[Tag]) -> GResult<Vec<Standing>> {
    let mut out = Vec::new();
    for (project, definition, key, id) in every(m, ctx)? {
        if id <= 0 {
            continue;
        }
        let place = place(m, ctx, id as u32)?;
        let owner = place.owner(m)?;
        if !owner.valid() || !owners.iter().any(|t| t.index() == owner.index()) {
            continue;
        }
        out.push(Standing { project, definition, key, province: id as u32, owner });
    }
    Ok(out)
}

/// Built great projects in the acting country's or its direct subjects'
/// provinces, which EU4 natively permits the acting country to upgrade or move.
fn manageable(m: &Memory, ctx: &Ctx) -> GResult<Vec<Standing>> {
    let owners = country_and_subjects(m, ctx.player, ctx.country, true)?;
    owned_standing(m, ctx, &owners)
}

/// What kind of great project a definition is.
fn kind_of(m: &Memory, definition: GreatProjectDef) -> GResult<MonumentKind> {
    Ok(match definition.kind(m)? {
        GreatProjectDef::CANAL => MonumentKind::Canal,
        _ => MonumentKind::Monument,
    })
}

/// Every built great project in the world, optionally filtered to one country
/// (and its direct subjects). In `View::Player`, great projects standing in
/// undiscovered provinces are omitted.
pub fn all(session: WorldSession, args::All { country: target, include_subjects }: args::All) -> GResult<Vec<WorldMonument>> {
    let include_subjects = include_subjects.unwrap_or(false);
    if include_subjects && target.is_none() {
        return fail(Status::InvalidArgument, "include_subjects requires country");
    }
    let owners = match target {
        Some(tag) => {
            let resolved = country_named(session.m, &session.world, tag)?;
            let c = country(session.m, &session.world, resolved)?;
            Some(country_and_subjects(session.m, resolved, c, include_subjects)?)
        }
        None => None,
    };
    let eyes = session.eyes();
    let check_discovery = session.view == View::Player && eyes.discovering().is_some();
    let mut out = Vec::new();
    for (project, definition, key, id) in every(session.m, &session.world)? {
        if id <= 0 {
            continue;
        }
        let at = place(session.m, &session.world, id as u32)?;
        let owner = Some(at.owner(session.m)?).filter(|t| t.valid());
        if let Some(tags) = owners.as_ref() {
            if !owner.is_some_and(|o| tags.iter().any(|t| t.index() == o.index())) {
                continue;
            }
        }
        if check_discovery && super::geography::undiscovered(session.m, eyes, at.addr())? {
            continue;
        }
        out.push(WorldMonument {
            name: content::name(session.m, &key)?,
            monument: key,
            kind: kind_of(session.m, definition)?,
            province: ProvinceId(id as u32),
            owner: owner.map(tag_named),
            tier: project.tier(session.m)? as u32,
        });
    }
    Ok(out)
}

/// Converts fixed-point thousandths of days into non-negative whole days,
/// matching the `/ 1000` truncation used by `0x7d1830`, `0x25eca0` and `0x26b8e0`.
fn whole_days(thousandths: i32) -> u32 {
    (thousandths / 1000).max(0) as u32
}

/// What the window offers the acting country for one project: upgrading it.
fn offered(m: &Memory, ctx: &Ctx, it: &Standing) -> GResult<MonumentOption> {
    let tier = it.project.tier(m)?;
    let kind = kind_of(m, it.definition)?;
    let mut cost = Vec::new();
    let mut upgrade_days = None;
    if tier < LAST_TIER {
        let mut out = 0i32;
        COST.call(m, [it.project.addr(), &mut out as *mut i32 as usize, ctx.country.addr(), 0])?;
        cost.push(Amount::new(Resource::Ducats, thousandths(out)));
        let mut days = 0i32;
        UPGRADE_TIME.call(m, [it.project.addr(), &mut days as *mut i32 as usize, ctx.country.addr(), 0])?;
        upgrade_days = Some(whole_days(days));
    }
    let (can, reasons) = content::checked(m, |reasons| Ok(CAN_UPGRADE.call(m, [it.project.addr(), ctx.country.addr(), 0, reasons])?))?;
    let choice = if can { Choice::can(cost) } else { Choice::cannot(reasons, cost) };
    Ok(MonumentOption {
        name: content::name(m, &it.key)?,
        monument: it.key.clone(),
        kind,
        province: ProvinceId(it.province),
        owner: tag_named(it.owner),
        tier: tier as u32,
        upgrade_days,
        choice,
    })
}

/// Built great projects in the acting country's provinces (and direct
/// subjects' provinces when `include_subjects` is true).
pub fn list(Session { m, ctx, .. }: Session, args::List { include_subjects }: args::List) -> GResult<Vec<MonumentOption>> {
    let owners = country_and_subjects(m, ctx.player, ctx.country, include_subjects.unwrap_or(false))?;
    owned_standing(m, &ctx, &owners)?.iter().map(|it| offered(m, &ctx, it)).collect()
}

/// A great project command naming the project, a province and the builder,
/// as the window's buttons send the upgrade (`upgrade_great_project`), the
/// build (`constructgreatproject`) and the move (`move_great_project`),
/// which share their writer.
fn command(name: &str, key: &str, province: u32, builder: Tag) -> String {
    write(name, Block::new().quoted("great_projects", key).word("province", province).tag("builder", builder.letters()))
}

/// Starts upgrading a great project in the acting country's or a direct
/// subject's province, as the window's button does.
pub fn upgrade(Session { m, ctx, commands, .. }: Session, args::Upgrade { monument: wanted }: args::Upgrade) -> GResult<()> {
    let projects = manageable(m, &ctx)?;
    let Some(it) = projects.iter().find(|it| it.key == wanted) else {
        return Err(checks::not_found("great project in the acting country's or its subjects' provinces", &wanted));
    };
    let choice = offered(m, &ctx, it)?.choice;
    action::carry_out(commands, &choice, &format!("upgrade {wanted}"), || Ok(command("upgrade_great_project", &it.key, it.province, ctx.player)))
}

/// The province handle, checked to be one.
fn place(m: &Memory, ctx: &impl InWorld, id: u32) -> GResult<Province> {
    if id == 0 {
        return Err(eu4_harmony_remote::checks::provinces::not_found(0).into());
    }
    Province::from_addr(with_state(|s| s.geography.province_address(m, ctx, id))?).ok_or_else(|| "null province".to_string().into())
}

/// Whether the acting country can build the great project of `definition` in
/// `place`, as the build button's check says, and its cost.
fn build_choice(m: &Memory, ctx: &Ctx, definition: GreatProjectDef, place: Province) -> GResult<Choice> {
    let mut out = 0i32;
    BUILD_COST.call(m, [definition.addr(), &mut out as *mut i32 as usize, ctx.country.addr(), place.addr(), 0])?;
    let cost = vec![Amount::new(Resource::Ducats, thousandths(out))];
    let (can, reasons) = content::checked(m, |reasons| Ok(CAN_BUILD.call(m, [definition.addr(), ctx.country.addr(), place.addr(), reasons, 0])?))?;
    Ok(if can { Choice::can(cost) } else { Choice::cannot(reasons, cost) })
}

/// The great projects the world does not have, whose definition may be
/// built in the province `id`: its site, or anywhere.
fn unbuilt_for(m: &Memory, ctx: &Ctx, id: u32) -> GResult<Vec<(GreatProjectDef, String)>> {
    let mut out = Vec::new();
    for (_, definition, key, province) in every(m, ctx)? {
        if province > 0 {
            continue;
        }
        let site = definition.site(m)?;
        let anywhere = definition.movable(m)?;
        if anywhere || site <= 0 || site as u32 == id {
            out.push((definition, key));
        }
    }
    Ok(out)
}

/// The great projects the world does not have that the window offers to
/// build in a province.
pub fn buildable(Session { m, ctx, .. }: Session, args::Buildable { province: ProvinceId(id) }: args::Buildable) -> GResult<Vec<Buildable>> {
    let at = place(m, &ctx, id)?;
    unbuilt_for(m, &ctx, id)?
        .into_iter()
        .map(|(definition, key)| {
            Ok(Buildable { name: content::name(m, &key)?, kind: kind_of(m, definition)?, choice: build_choice(m, &ctx, definition, at)?, monument: key })
        })
        .collect()
}

/// Starts building a great project the world does not have yet, as the
/// window's button does.
pub fn build(Session { m, ctx, commands, .. }: Session, args::Build { monument: wanted, province: ProvinceId(id) }: args::Build) -> GResult<()> {
    let at = place(m, &ctx, id)?;
    let unbuilt = every(m, &ctx)?.into_iter().find(|(_, _, key, province)| *key == wanted && *province <= 0);
    let Some((_, definition, key, _)) = unbuilt else {
        return Err(checks::not_found("great project the world does not have", &wanted));
    };
    let choice = build_choice(m, &ctx, definition, at)?;
    action::carry_out(commands, &choice, &format!("build {wanted}"), || Ok(command("constructgreatproject", &key, id, ctx.player)))
}

/// The acting country's capital, where the window's move button moves a
/// monument: its handle and its ID.
fn capital(m: &Memory, ctx: &Ctx) -> GResult<(Province, u32)> {
    let Some(at) = ctx.country.capital(m)? else {
        return Err(Fail { status: Status::Rejected, message: "the acting country has no capital to move a monument to".into() });
    };
    Ok((at, at.id(m)? as u32))
}

/// Whether the acting country can move a great project to its capital now,
/// and its cost. The game's check refuses one in the capital already without
/// a reason; the framework words it.
fn move_choice(m: &Memory, ctx: &Ctx, it: &Standing) -> GResult<(Choice, u32)> {
    let (at, id) = capital(m, ctx)?;
    let mut out = 0i32;
    MOVE_COST.call(m, [it.project.addr(), &mut out as *mut i32 as usize, ctx.country.addr(), at.addr()])?;
    let cost = vec![Amount::new(Resource::Ducats, thousandths(out))];
    if id == it.province {
        return Ok((Choice::cannot(vec![format!("{} is in the capital already", it.key)], cost), id));
    }
    let (can, reasons) = content::checked(m, |reasons| Ok(CAN_MOVE.call(m, [it.project.addr(), ctx.country.addr(), at.addr(), 0, reasons])?))?;
    Ok((if can { Choice::can(cost) } else { Choice::cannot(reasons, cost) }, id))
}

/// One of the acting country's or its direct subjects' great projects, by key.
fn named(m: &Memory, ctx: &Ctx, wanted: &str) -> GResult<Standing> {
    manageable(m, ctx)?
        .into_iter()
        .find(|it| it.key == wanted)
        .ok_or_else(|| checks::not_found("great project in the acting country's or its subjects' provinces", wanted))
}

/// Whether the acting country can move a great project to its capital.
pub fn evaluate_move(Session { m, ctx, .. }: Session, args::EvaluateMove { monument }: args::EvaluateMove) -> GResult<Choice> {
    Ok(move_choice(m, &ctx, &named(m, &ctx, &monument)?)?.0)
}

/// Starts moving a great project to the acting country's capital, as the
/// window's move button does.
pub fn move_to(Session { m, ctx, commands, .. }: Session, args::Move { monument }: args::Move) -> GResult<()> {
    let it = named(m, &ctx, &monument)?;
    let (choice, id) = move_choice(m, &ctx, &it)?;
    action::carry_out(commands, &choice, &format!("move {monument}"), || Ok(command("move_great_project", &it.key, id, ctx.player)))
}

/// A great project's construction of the acting country's.
struct Building {
    construction: Construction,
    key: String,
    province: u32,
    owner: Tag,
}

/// The acting country's great project constructions across its own and direct
/// subjects' provinces.
fn building(m: &Memory, ctx: &Ctx) -> GResult<Vec<Building>> {
    let owners = country_and_subjects(m, ctx.player, ctx.country, true)?;
    let mut out = Vec::new();
    for place in provinces_owned_by_any(m, ctx.world, &owners)? {
        let owner = place.owner(m)?;
        for c in place.constructions().read(m, MOST_CONSTRUCTIONS)? {
            let token = c.kind(m)?;
            if commands::type_name(m, token).as_deref() != Some("great_project_construction") {
                continue;
            }
            if c.builder(m)?.index() != ctx.player.index() {
                continue;
            }
            let definition = GreatProjectDef::from_addr(c.makes(m)?).ok_or_else(|| "great project construction without definition".to_string())?;
            let key = definition.key().key(m)?;
            out.push(Building { construction: c, key, province: place.id(m)? as u32, owner });
        }
    }
    Ok(out)
}

/// Whether the construction may be boosted with `check`, its cost `amount`.
fn boost_choice(m: &Memory, check: GameFunction<2>, construction: Construction, amount: Amount) -> GResult<Choice> {
    let (can, reasons) = content::checked(m, |reasons| Ok(check.call(m, [construction.addr(), reasons])?))?;
    Ok(if can { Choice::can(vec![amount]) } else { Choice::cannot(reasons, vec![amount]) })
}

/// The manpower boost's cost, in men, and the money boost's, in ducats.
fn boost_costs(m: &Memory) -> GResult<(Amount, Amount)> {
    Ok((Amount::new(Resource::Manpower, m.i32(m.at(BOOST_MANPOWER))? as f64), Amount::new(Resource::Ducats, thousandths(m.i32(m.at(BOOST_MONEY))?))))
}

/// Whole days removed by one manpower boost and one ducats boost.
fn boost_days(m: &Memory) -> GResult<(u32, u32)> {
    Ok((whole_days(m.i32(m.at(BOOST_MANPOWER_DAYS))?), whole_days(m.i32(m.at(BOOST_MONEY_DAYS))?)))
}

/// Great projects the acting country is building or upgrading across its own
/// and direct subjects' provinces, and what the window offers for each.
pub fn constructions(Session { m, ctx, .. }: Session) -> GResult<Vec<MonumentConstruction>> {
    let (men, money) = boost_costs(m)?;
    let (boost_manpower_days, boost_ducats_days) = boost_days(m)?;
    building(m, &ctx)?
        .into_iter()
        .map(|b| {
            Ok(MonumentConstruction {
                name: content::name(m, &b.key)?,
                province: ProvinceId(b.province),
                owner: tag_named(b.owner),
                start: Date(b.construction.start(m)?),
                end: Date(b.construction.end(m)?),
                cancel: Choice::can(Vec::new()),
                boost_manpower: boost_choice(m, CAN_BOOST_MANPOWER, b.construction, men)?,
                boost_manpower_days,
                boost_ducats: boost_choice(m, CAN_BOOST_MONEY, b.construction, money)?,
                boost_ducats_days,
                monument: b.key,
            })
        })
        .collect()
}

/// One of the acting country's great projects' constructions, by its key.
fn under_construction(m: &Memory, ctx: &Ctx, wanted: &str) -> GResult<Building> {
    building(m, ctx)?.into_iter().find(|b| b.key == wanted).ok_or_else(|| checks::not_found("great project the acting country is building", wanted))
}

/// The cancel command, as the window's cancel button sends it.
fn cancel_command(country: Tag, province: u32, key: &str) -> String {
    write("cancel_great_project", Block::new().tag("country", country.letters()).word("province", province).quoted("great_projects", key))
}

/// Cancels a great project's construction of the acting country's.
pub fn cancel(Session { m, ctx, commands, .. }: Session, args::Cancel { monument }: args::Cancel) -> GResult<()> {
    let b = under_construction(m, &ctx, &monument)?;
    action::carry_out(commands, &Choice::can(Vec::new()), &format!("cancel {monument}"), || Ok(cancel_command(ctx.player, b.province, &b.key)))
}

/// The boost command, as the window's boost buttons send it: `kind` 0 with
/// manpower, 1 with money, once.
fn boost_command(key: &str, province: u32, kind: u8, builder: Tag) -> String {
    write("boost_great_project", Block::new().quoted("great_projects", key).word("province", province).word("type", kind).tag("builder", builder.letters()))
}

/// Brings a great project's construction of the acting country's forward.
pub fn boost(Session { m, ctx, commands, .. }: Session, args::Boost { monument, with }: args::Boost) -> GResult<()> {
    let (men, money) = boost_costs(m)?;
    let (check, amount, kind) = match with.as_str() {
        "manpower" => (CAN_BOOST_MANPOWER, men, 0),
        "ducats" => (CAN_BOOST_MONEY, money, 1),
        other => return Err(Fail { status: Status::InvalidArgument, message: format!("a boost is paid with manpower or ducats, not {other}") }),
    };
    let b = under_construction(m, &ctx, &monument)?;
    let choice = boost_choice(m, check, b.construction, amount)?;
    action::carry_out(commands, &choice, &format!("boost {monument} with {with}"), || Ok(boost_command(&b.key, b.province, kind, ctx.player)))
}

crate::catalogue::bind! {
    eu4_harmony_remote::monuments: MonumentRequest => MonumentAnswer;
    All => all;
    List => list;
    Upgrade => upgrade;
    Buildable => buildable;
    Build => build;
    EvaluateMove => evaluate_move;
    Move => move_to;
    Constructions => constructions;
    Cancel => cancel;
    Boost => boost;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_game::buffers::{byz, session, tur, wal, Image, Object};
    use eu4_harmony_core_world::{As, Caller};

    #[test]
    fn the_upgrade_command_names_the_project_its_province_and_the_builder() {
        assert_eq!(
            command("upgrade_great_project", "hagia_sophia", 151, tur()),
            r#"upgrade_great_project={ great_projects="hagia_sophia" province=151 builder="TUR" }"#
        );
    }

    #[test]
    fn the_build_and_move_commands_are_written_as_the_upgrade_is() {
        assert_eq!(command("constructgreatproject", "kiel_canal", 45, tur()), r#"constructgreatproject={ great_projects="kiel_canal" province=45 builder="TUR" }"#);
        assert_eq!(command("move_great_project", "parthenon", 151, tur()), r#"move_great_project={ great_projects="parthenon" province=151 builder="TUR" }"#);
    }

    #[test]
    fn the_cancel_and_boost_commands_name_the_construction() {
        assert_eq!(cancel_command(tur(), 146, "parthenon"), r#"cancel_great_project={ country="TUR" province=146 great_projects="parthenon" }"#);
        assert_eq!(boost_command("parthenon", 146, 1, tur()), r#"boost_great_project={ great_projects="parthenon" province=146 type=1 builder="TUR" }"#);
    }

    #[test]
    fn country_and_subjects_expands_direct_subjects_only_when_requested() {
        let image = Image::new();
        let tur_obj = Object::country(tur(), Country::SUBJECTS + 24).vector(Country::SUBJECTS, &[byz().0, byz().0]);
        let byz_obj = Object::country(byz(), Country::SUBJECTS + 24);
        let wal_obj = Object::country(wal(), Country::SUBJECTS + 24);
        let countries = Object::countries(&[&tur_obj, &byz_obj, &wal_obj]);
        let _manager = image.country_manager(&countries);
        let sess = session(image.memory(), 0, tur(), tur_obj.at(), countries.at(), Caller::Remote(As::Player));

        let own = country_and_subjects(sess.m, sess.ctx.player, sess.ctx.country, false).unwrap();
        assert_eq!(own, vec![tur()]);

        let with_subs = country_and_subjects(sess.m, sess.ctx.player, sess.ctx.country, true).unwrap();
        assert_eq!(with_subs, vec![tur(), byz()]);
        assert!(!with_subs.contains(&wal()));
    }

    #[test]
    fn whole_days_truncates_thousandths_and_clamps_negative_values() {
        assert_eq!(whole_days(3_650_000), 3650);
        assert_eq!(whole_days(730_999), 730);
        assert_eq!(whole_days(999), 0);
        assert_eq!(whole_days(0), 0);
        assert_eq!(whole_days(-730_000), 0);
    }

    #[test]
    fn boost_days_reads_both_defines_in_whole_days() {
        let image = Image::new();
        image.i32(BOOST_MANPOWER_DAYS, 730_000).i32(BOOST_MONEY_DAYS, 365_900);
        assert_eq!(boost_days(image.memory()).unwrap(), (730, 365));
    }

    #[test]
    fn offered_reports_modifier_adjusted_upgrade_days_until_max_tier() {
        extern "C" fn stub_cost(_project: usize, out: *mut i32, _country: usize, _expl: usize) -> usize {
            unsafe { *out = 1_000_000 };
            out as usize
        }
        extern "C" fn stub_upgrade_time(project: usize, out: *mut i32, country: usize, expl: usize) -> usize {
            assert_ne!(country, 0, "UPGRADE_TIME must receive the acting country");
            assert_eq!(expl, 0, "UPGRADE_TIME must pass null explanation");
            let tier = unsafe { *((project + GreatProject::TIER) as *const u8) };
            assert!(tier < LAST_TIER, "UPGRADE_TIME must not be called at max tier");
            unsafe { *out = if tier == 0 { 1_460_500 } else { 2_920_000 } };
            out as usize
        }
        extern "C" fn stub_can_upgrade(project: usize, _country: usize, _flag: usize, _reasons: usize) -> usize {
            let tier = unsafe { *((project + GreatProject::TIER) as *const u8) };
            usize::from(tier < LAST_TIER)
        }

        let image = Image::new();
        image
            .localisation()
            .function(COST.rva(), stub_cost as *const ())
            .function(UPGRADE_TIME.rva(), stub_upgrade_time as *const ())
            .function(CAN_UPGRADE.rva(), stub_can_upgrade as *const ());

        let def_obj = Object::new(GreatProjectDef::KIND + 8).u8(GreatProjectDef::KIND, 2);
        let proj_tier0 = Object::new(GreatProject::SIZE).u8(GreatProject::TIER, 0);
        let proj_tier1 = Object::new(GreatProject::SIZE).u8(GreatProject::TIER, 1);
        let proj_tier3 = Object::new(GreatProject::SIZE).u8(GreatProject::TIER, LAST_TIER);
        let tur_obj = Object::country(tur(), Country::SUBJECTS + 24);
        let countries = Object::countries(&[&tur_obj]);
        let sess = session(image.memory(), 0, tur(), tur_obj.at(), countries.at(), Caller::Remote(As::Player));

        let standing0 = Standing {
            project: GreatProject::from_addr(proj_tier0.at()).unwrap(),
            definition: GreatProjectDef::from_addr(def_obj.at()).unwrap(),
            key: "hagia_sophia".into(),
            province: 151,
            owner: tur(),
        };
        let opt0 = offered(sess.m, &sess.ctx, &standing0).unwrap();
        assert_eq!(opt0.upgrade_days, Some(1460));
        assert!(opt0.choice.can);
        assert_eq!(opt0.choice.cost, vec![Amount::new(Resource::Ducats, 1000.0)]);

        let standing1 = Standing {
            project: GreatProject::from_addr(proj_tier1.at()).unwrap(),
            definition: standing0.definition,
            key: standing0.key.clone(),
            province: standing0.province,
            owner: standing0.owner,
        };
        let opt1 = offered(sess.m, &sess.ctx, &standing1).unwrap();
        assert_eq!(opt1.upgrade_days, Some(2920));

        let standing3 = Standing { project: GreatProject::from_addr(proj_tier3.at()).unwrap(), ..standing0 };
        let opt3 = offered(sess.m, &sess.ctx, &standing3).unwrap();
        assert_eq!(opt3.upgrade_days, None);
        assert!(!opt3.choice.can);
        assert!(opt3.choice.cost.is_empty());

        drop((def_obj, proj_tier0, proj_tier1, proj_tier3, tur_obj, countries, image));
    }

    #[test]
    fn legacy_monument_json_without_new_fields_deserializes() {
        let opt: MonumentOption = serde_json::from_str(
            r#"{"monument":"hagia_sophia","name":"Hagia Sophia","kind":"monument","province":151,"owner":"TUR","tier":1,"can":true,"reasons":[],"cost":[]}"#,
        )
        .unwrap();
        assert_eq!(opt.upgrade_days, None);

        let con: MonumentConstruction = serde_json::from_str(
            r#"{"monument":"hagia_sophia","name":"Hagia Sophia","province":151,"owner":"TUR","start":"1444.11.11","end":"1449.11.11","cancel":{"can":true,"reasons":[],"cost":[]},"boost_manpower":{"can":true,"reasons":[],"cost":[]},"boost_ducats":{"can":true,"reasons":[],"cost":[]}}"#,
        )
        .unwrap();
        assert_eq!((con.boost_manpower_days, con.boost_ducats_days), (0, 0));
    }
}
