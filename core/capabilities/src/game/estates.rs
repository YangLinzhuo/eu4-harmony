//! Estates: the player's estates, their privileges, the estates view's
//! interactions over crown land and the agenda an estate pursues, granting
//! and revoking privileges and the interactions, through the game's own
//! commands (docs/game/countries/government.md, "Estates").
use super::commands::{write, Block};
use super::content::checks;
use super::{action, conditions, content, modifiers, thousandths, Country, GResult, Session, Tag};
use eu4_harmony_core_native::containers;
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::{map, EstateEntry};
use eu4_harmony_core_native::points::{GameFunction, Point};
use eu4_harmony_remote::estates::args;
use eu4_harmony_remote::{
    choices::Choice,
    estates::{AgendaInProgress, Estate, EstateAgenda, EstateInteraction, Privilege},
};

/// A `std::map` node: its left, parent and right nodes, whether it is the
/// head, and its value, here the privilege.
/// The estates' database, a `std::vector` of pointers, its index what
/// commands name an estate by; an estate's key and its privileges, a game
/// array of pointers into the privileges' database.
const ESTATE_DATABASE: usize = 0x233fe58;
const ESTATE_KEY: usize = 0x10;
const ESTATE_PRIVILEGES: usize = 0x520;
/// The privileges' database, a game array of 0x888-byte entries, its index
/// what commands name a privilege by; a privilege's key and its conditions
/// for being shown (`is_valid`).
const PRIVILEGE_DATABASE: usize = 0x242bc10;
const PRIVILEGE: usize = 0x888;
const PRIVILEGE_KEY: usize = 0x18;
const IS_VALID: usize = 0x588;
/// `(entry, &tag, privilege, reasons) -> bool` and `(entry, tag, privilege,
/// 0, reasons) -> bool`: whether the country may grant and revoke the
/// privilege, writing why not into the `std::string` reasons.
const CAN_GRANT: GameFunction<4> = GameFunction::at(0x71edf0);
const CAN_REVOKE: GameFunction<5> = GameFunction::at(0x71f430);
/// `(entry, out, modifier values) -> out`: the estate's influence, in
/// thousandths, from the country's modifiers.
const INFLUENCE: GameFunction<3> = GameFunction::at(0x71a520);
/// The crown land's interactions: `() -> object`, whose `+0x60` is their
/// game array of 0x128-byte entries, each with its key; `(country,
/// interaction, reasons) -> bool`, whether the country may use it.
const CROWN_LAND: GameFunction<0> = GameFunction::at(0x728430);
const INTERACTIONS: usize = 0x58;
const INTERACTION: usize = 0x128;
const INTERACTION_KEY: usize = 0x18;
const CAN_INTERACT: GameFunction<3> = GameFunction::at(0x4128b0);
const MOST: usize = 10_000;
/// The agenda in progress (country `+0x21c8`, null for none): its
/// definition, the day it expires, its estate, and its own scope, which
/// keeps the provinces and countries its script picked (`agenda_province`).
const ACTIVE_AGENDA: usize = eu4_harmony_core_world::Country::ACTIVE_AGENDA;
const ACTIVE_DEFINITION: usize = 0x0;
const ACTIVE_EXPIRES: usize = eu4_harmony_core_world::Country::AGENDA_EXPIRES;
const ACTIVE_ESTATE: usize = 0x10;
const ACTIVE_SCOPE: usize = 0x18;
/// An agenda's key and its requirements (`task_requirements`), a block of
/// conditions.
const AGENDA_KEY: usize = 0x18;
const AGENDA_REQUIREMENTS: usize = 0x38;

pub fn points() -> Vec<Point> {
    vec![
        Point::keep(0x2ddc64usize, "49 8d 8f b0 21 00 00", "country estates").uses(&[Country::ESTATES]),
        Point::keep(0x418880usize, "48 69 c2 a8 00 00 00", "estate entry size").uses(&[EstateEntry::SIZE]),
        Point::keep(0x71b85busize, "48 8b 59 10", "estate entry's estate").uses(&[EstateEntry::ESTATE]),
        Point::keep(0x71b891usize, "8b 5e 18", "estate loyalty").uses(&[EstateEntry::LOYALTY]),
        Point::keep(0x71b8fbusize, "8b 5e 20", "estate land share").uses(&[EstateEntry::LAND]),
        Point::keep(0x71b9dbusize, "4c 8d 86 90 00 00 00", "estate privileges granted").uses(&[EstateEntry::GRANTED]),
        Point::keep(0x721f20usize, "48 8b 53 20 8b 73 28", "privilege granted node").uses(&[map::VALUE]),
        // The grant command's check: the estate by its index, the privilege
        // by its index into the database's entries.
        Point::keep(0x2c1757usize, "48 8b 05 fa e6 07 02", "estates database").uses(&[ESTATE_DATABASE]),
        Point::keep(0x2c17a0usize, "e8 ab c4 46 00 85 ff 78 12 3b 78 14 7d 0d 48 69 ff 88 08 00 00 48 03 78 08", "privileges database"),
        Point::keep(0x72dc5fusize, "48 8b 05 aa df cf 01 48 85 c0", "privileges database getter").uses(&[PRIVILEGE_DATABASE]),
        // The estate's reader: its privileges found by key and added.
        Point::keep(0x72378cusize, "4d 8d b7 20 05 00 00", "estate privileges").uses(&[ESTATE_PRIVILEGES]),
        Point::keep(CAN_GRANT, "48 89 5c 24 18 55 56 57 41 54 41 55 41 56 41 57", "privilege grant check"),
        Point::keep(CAN_REVOKE, "48 89 5c 24 10", "privilege revoke check"),
        Point::keep(0x71832cusize, "e8 ef 21 00 00", "estate influence"),
        Point::keep(0x718308usize, "49 81 c5 c0 28 00 00 4c 89 ad 98 00 00 00 49 8b cd e8", "country modifiers").uses(&[Country::MODIFIERS]),
        // The interaction command's check: the interaction by its index.
        Point::keep(0xc50acusize, "e8 7f 33 66 00 85 ff 78 3a 3b 78 6c 7d 35 48 69 d7 28 01 00 00 48 03 50 60", "crown land interactions"),
        Point::keep(INFLUENCE, "48 89 5c 24 18 57 48 83 ec 20 48 8b da 48 8b f9", "estate influence getter"),
        Point::keep(CROWN_LAND, "48 89 5c 24 18 48 89 74 24 20 57 48 83 ec 20 48", "crown land getter"),
        Point::keep(CAN_INTERACT, "48 89 5c 24 18 55 56 57 41 56 41 57", "crown land interaction check"),
        // The country's writer of its agenda in progress, and the agenda
        // command's check, which refuses a country pursuing one.
        Point::keep(0x2ddca5usize, "49 8d 8f c8 21 00 00", "country agenda in progress").uses(&[ACTIVE_AGENDA]),
        Point::keep(0x2c2362usize, "48 83 b9 c8 21 00 00 00", "agenda command's check").uses(&[ACTIVE_AGENDA]),
        // The agenda in progress's writer: its agenda by key, its estate by
        // key, its scope and the day it expires.
        Point::keep(0x42061ausize, "48 83 7b 30 10 48 8d 53 18", "agenda key").uses(&[AGENDA_KEY]),
        Point::keep(0x420636usize, "48 8b 5e 10", "agenda estate").uses(&[ACTIVE_ESTATE]),
        Point::keep(0x42064cusize, "48 83 7b 28 10 48 8d 53 10", "agenda estate key").uses(&[ESTATE_KEY]),
        Point::keep(0x420675usize, "48 8b 46 18 48 8d 4e 18", "agenda scope").uses(&[ACTIVE_SCOPE]),
        Point::keep(0x420683usize, "4c 8d 46 08", "agenda expiry").uses(&[ACTIVE_EXPIRES]),
        // The agenda's constructor: its first block of conditions, which its
        // reader fills from `task_requirements` (at the block's `+0x38`).
        Point::keep(0x72509fusize, "48 8d 5f 38", "agenda requirements").uses(&[AGENDA_REQUIREMENTS]),
        Point::keep(0x7254eeusize, "48 8b 41 70 48 83 c1 70", "agenda requirements reader").uses(&[AGENDA_REQUIREMENTS + 0x38]),
    ]
}

/// The player's estates, by their entries.
fn entries(m: &Memory, country: Country) -> GResult<Vec<EstateEntry>> {
    Ok(country.estates().read(m, MOST)?)
}

fn privilege_database(m: &Memory) -> GResult<(usize, usize)> {
    let database = m.ptr(m.at(PRIVILEGE_DATABASE))?;
    if database == 0 {
        return Err("the privileges are not read yet".to_string().into());
    }
    Ok((m.ptr(database + containers::ARRAY_DATA)?, containers::bounded(m.i32(database + containers::ARRAY_COUNT)?, containers::MOST)?))
}

/// The index of an estate in its database, and of a privilege in its own.
fn estate_index(m: &Memory, estate: usize) -> GResult<usize> {
    let database = m.ptr(m.at(ESTATE_DATABASE))?;
    match containers::pointers(m, database, containers::MOST)?.iter().position(|&e| e == estate) {
        Some(i) => Ok(i),
        None => Err("an estate not in the database".to_string().into()),
    }
}

fn privilege_index(m: &Memory, privilege: usize) -> GResult<usize> {
    let (data, count) = privilege_database(m)?;
    match privilege.checked_sub(data).filter(|o| o % PRIVILEGE == 0).map(|o| o / PRIVILEGE) {
        Some(i) if i < count => Ok(i),
        _ => Err("a privilege not in the database".to_string().into()),
    }
}

fn influence(m: &Memory, country: Country, entry: EstateEntry) -> GResult<i32> {
    let values = modifiers::values(m, country.addr())?;
    let mut out = 0i32;
    INFLUENCE.call(m, [entry.addr(), &mut out as *mut i32 as usize, values])?;
    Ok(out)
}

/// Whether the player can grant `privilege`, or revoke it when `granted`,
/// and why not, as the game's checks write it.
fn choice(m: &Memory, player: Tag, entry: EstateEntry, privilege: usize, granted: bool) -> GResult<Choice> {
    let tag = player.0;
    let (can, reasons) = content::checked(m, |reasons| match granted {
        false => Ok(CAN_GRANT.call(m, [entry.addr(), &tag as *const u64 as usize, privilege, reasons])?),
        true => Ok(CAN_REVOKE.call(m, [entry.addr(), tag as usize, privilege, 0, reasons])?),
    })?;
    Ok(if can { Choice::can(Vec::new()) } else { Choice::cannot(reasons, Vec::new()) })
}

/// The player's estates as the estates view shows them.
pub fn list(Session { m, ctx, .. }: Session) -> GResult<Vec<Estate>> {
    let mut listed = Vec::new();
    for entry in entries(m, ctx.country)? {
        let estate = entry.estate(m)?;
        let key = game_string::key(m, estate + ESTATE_KEY)?;
        let granted = entry.granted().ptr_values(m, MOST)?;
        let mut privileges = Vec::new();
        for privilege in containers::array(m, estate + ESTATE_PRIVILEGES, containers::MOST)? {
            let has = granted.contains(&privilege);
            if !has && !conditions::holds(m, privilege + IS_VALID, ctx.player, 0)? {
                continue;
            }
            let name = game_string::key(m, privilege + PRIVILEGE_KEY)?;
            let shown = content::name_given(m, &name, &[("ESTATE_NAME", &key)])?;
            privileges.push(Privilege { name: shown, privilege: name, granted: has, choice: choice(m, ctx.player, entry, privilege, has)? });
        }
        listed.push(Estate {
            name: content::name(m, &key)?,
            estate: key,
            loyalty: thousandths(entry.loyalty(m)?),
            influence: thousandths(influence(m, ctx.country, entry)?),
            land_share: thousandths(entry.land(m)?),
            privileges,
        });
    }
    Ok(listed)
}

/// The crown land's interactions, by their entries.
fn interactions(m: &Memory) -> GResult<Vec<usize>> {
    let crown = CROWN_LAND.call(m, [])?;
    let (data, count) =
        (m.ptr(crown + INTERACTIONS + containers::ARRAY_DATA)?, containers::bounded(m.i32(crown + INTERACTIONS + containers::ARRAY_COUNT)?, containers::MOST)?);
    Ok((0..count).map(|i| data + i * INTERACTION).collect())
}

fn interaction_choice(m: &Memory, country: Country, interaction: usize) -> GResult<Choice> {
    let (can, reasons) = content::checked(m, |reasons| Ok(CAN_INTERACT.call(m, [country.addr(), interaction, reasons])?))?;
    Ok(if can { Choice::can(Vec::new()) } else { Choice::cannot(reasons, Vec::new()) })
}

/// The estates view's interactions over crown land.
pub fn interactions_list(Session { m, ctx, .. }: Session) -> GResult<Vec<EstateInteraction>> {
    interactions(m)?
        .into_iter()
        .map(|at| {
            let key = game_string::key(m, at + INTERACTION_KEY)?;
            Ok(EstateInteraction { name: content::name(m, &key)?, interaction: key, choice: interaction_choice(m, ctx.country, at)? })
        })
        .collect()
}

/// The player's estate `estate` and its privilege `privilege`: the entry, the
/// privilege, and whether it is granted.
fn find(m: &Memory, country: Country, estate: &str, privilege: &str) -> GResult<(EstateEntry, usize, usize, bool)> {
    for entry in entries(m, country)? {
        let at = entry.estate(m)?;
        if game_string::key(m, at + ESTATE_KEY)? != estate {
            continue;
        }
        for p in containers::array(m, at + ESTATE_PRIVILEGES, containers::MOST)? {
            if game_string::key(m, p + PRIVILEGE_KEY)? == privilege {
                let has = entry.granted().ptr_values(m, MOST)?.contains(&p);
                return Ok((entry, at, p, has));
            }
        }
        return Err(checks::not_found("privilege", privilege));
    }
    Err(checks::not_found("estate", estate))
}

/// The agenda an estate of the player's pursues, as the estates view shows
/// it: whether its requirements hold, in the agenda's own scope.
pub fn agenda(Session { m, ctx, .. }: Session) -> GResult<AgendaInProgress> {
    let active = m.ptr(ctx.country.addr() + ACTIVE_AGENDA)?;
    if active == 0 {
        return Ok(AgendaInProgress { agenda: None });
    }
    let definition = m.ptr(active + ACTIVE_DEFINITION)?;
    let estate = m.ptr(active + ACTIVE_ESTATE)?;
    if definition == 0 || estate == 0 {
        return Err("an agenda in progress with no agenda or estate".to_string().into());
    }
    let key = game_string::key(m, definition + AGENDA_KEY)?;
    let (met, unmet) = conditions::Scope::copy(m, active + ACTIVE_SCOPE)?.check(definition + AGENDA_REQUIREMENTS)?;
    Ok(AgendaInProgress {
        agenda: Some(EstateAgenda {
            estate: game_string::key(m, estate + ESTATE_KEY)?,
            name: content::name(m, &key)?,
            agenda: key,
            expires: eu4_harmony_remote::Date(m.i32(active + ACTIVE_EXPIRES)?),
            met,
            unmet,
        }),
    })
}

/// The grant and revoke commands: the country, the estate and the privilege
/// by their indices.
fn written(command: &str, country: Tag, estate: usize, privilege: usize) -> String {
    let members = Block::new().tag("dummy", country.letters()).word("dummy", estate).word("dummy", privilege);
    write(command, Block::new().block("members", members))
}

fn written_interaction(country: Tag, interaction: usize) -> String {
    let members = Block::new().tag("dummy", country.letters()).word("dummy", interaction);
    write("crown_land_interaction", Block::new().block("members", members))
}

/// Grants an estate of the player's a privilege.
pub fn grant_privilege(Session { m, ctx, commands, .. }: Session, args::GrantPrivilege { estate, privilege }: args::GrantPrivilege) -> GResult<()> {
    let (entry, at, p, has) = find(m, ctx.country, &estate, &privilege)?;
    if has {
        return Err(checks::not_now(format!("{estate} has the privilege {privilege} already")));
    }
    let choice = choice(m, ctx.player, entry, p, false)?;
    if !choice.can {
        return Err(action::not_allowed("grant this privilege", &choice.reasons));
    }
    action::post(commands, &written("grant_privilege", ctx.player, estate_index(m, at)?, privilege_index(m, p)?), "grant this privilege")
}

/// Revokes a privilege the player granted an estate.
pub fn revoke_privilege(Session { m, ctx, commands, .. }: Session, args::RevokePrivilege { estate, privilege }: args::RevokePrivilege) -> GResult<()> {
    let (entry, at, p, has) = find(m, ctx.country, &estate, &privilege)?;
    if !has {
        return Err(checks::not_now(format!("{estate} does not have the privilege {privilege}")));
    }
    let choice = choice(m, ctx.player, entry, p, true)?;
    if !choice.can {
        return Err(action::not_allowed("revoke this privilege", &choice.reasons));
    }
    action::post(commands, &written("revoke_privilege", ctx.player, estate_index(m, at)?, privilege_index(m, p)?), "revoke this privilege")
}

/// Uses one of the estates view's interactions over crown land.
pub fn interact(Session { m, ctx, commands, .. }: Session, args::Interact { interaction: key }: args::Interact) -> GResult<()> {
    for (index, at) in interactions(m)?.into_iter().enumerate() {
        if game_string::key(m, at + INTERACTION_KEY)? != key {
            continue;
        }
        let choice = interaction_choice(m, ctx.country, at)?;
        if !choice.can {
            return Err(action::not_allowed("use this interaction", &choice.reasons));
        }
        return action::post(commands, &written_interaction(ctx.player, index), "use this interaction");
    }
    Err(checks::not_found("crown land interaction", &key))
}

crate::catalogue::bind! {
    eu4_harmony_remote::estates: EstateRequest => EstateAnswer;
    List => list;
    Interactions => interactions_list;
    GrantPrivilege => grant_privilege;
    RevokePrivilege => revoke_privilege;
    Interact => interact;
    Agenda => agenda;
}

#[cfg(test)]
mod tests {
    use crate::game::As;
    use super::*;

    #[test]
    fn the_commands_name_the_estate_and_privilege_by_their_indices() {
        let fra = Tag(u64::from_le_bytes(*b"FRA\0\0\0\0\0"));
        assert_eq!(written("grant_privilege", fra, 3, 45), r#"grant_privilege={ members={ dummy="FRA" dummy=3 dummy=45 } }"#);
        assert_eq!(written_interaction(fra, 2), r#"crown_land_interaction={ members={ dummy="FRA" dummy=2 } }"#);
    }

    use crate::game::{
        buffers::{self, Image, Object},
        commands::record,
        Caller, Fail, Status,
    };

    /// France with the nobles, whose privileges are `nobles_land` and
    /// `nobles_army`, the first granted when `granted`; and the session of
    /// it whose commands are recorded.
    struct France {
        _image: Image,
        _objects: Vec<Object>,
        session: Session,
    }

    fn france(granted: bool) -> France {
        let image = Image::new();
        let fra = Tag(u64::from_le_bytes(*b"FRA\0\0\0\0\0"));
        let (land, army) =
            (Object::new(PRIVILEGE_KEY + 0x20).string(PRIVILEGE_KEY, "nobles_land"), Object::new(PRIVILEGE_KEY + 0x20).string(PRIVILEGE_KEY, "nobles_army"));
        let privileges = [land.at() as u64, army.at() as u64];
        let nobles = Object::new(ESTATE_PRIVILEGES + 0x18)
            .string(ESTATE_KEY, "estate_nobles")
            .vector(ESTATE_PRIVILEGES + containers::ARRAY_DATA, &privileges)
            .i32(ESTATE_PRIVILEGES + containers::ARRAY_COUNT, 2);
        let held = Object::map(if granted { &privileges[..1] } else { &[] });
        let entry = Object::new(EstateEntry::SIZE).points_to(EstateEntry::ESTATE, nobles).points_to(EstateEntry::GRANTED, held);
        let begin = entry.at() as u64;
        let country = Object::country(fra, Country::ESTATES + 0x10).points_to(Country::ESTATES, entry).u64(Country::ESTATES + 8, begin + EstateEntry::SIZE as u64);
        let countries = Object::countries(&[&country]);
        let session = buffers::session(image.memory(), 0, fra, country.at(), countries.at(), Caller::Remote(As::Player));
        France { _image: image, _objects: vec![country, countries, land, army], session }
    }

    fn refused(result: GResult<()>) -> (Status, String) {
        let Err(Fail { status, message }) = result else { panic!("the action was carried out") };
        (status, message)
    }

    #[test]
    fn a_privilege_is_found_by_its_estate_and_its_key_or_refused() {
        let grant = |estate: &str, privilege: &str, granted| {
            refused(grant_privilege(france(granted).session, args::GrantPrivilege { estate: estate.into(), privilege: privilege.into() }))
        };
        let revoke = |estate: &str, privilege: &str, granted| {
            refused(revoke_privilege(france(granted).session, args::RevokePrivilege { estate: estate.into(), privilege: privilege.into() }))
        };
        assert_eq!(grant("estate_church", "nobles_land", false), (Status::NotFound, "no estate \"estate_church\" for the player".into()));
        assert_eq!(grant("estate_nobles", "church_land", false), (Status::NotFound, "no privilege \"church_land\" for the player".into()));
        assert_eq!(grant("estate_nobles", "nobles_land", true), (Status::Rejected, "estate_nobles has the privilege nobles_land already".into()));
        assert_eq!(revoke("estate_nobles", "nobles_army", true), (Status::Rejected, "estate_nobles does not have the privilege nobles_army".into()));
        assert_eq!(revoke("estate_nobles", "nobles_land", false), (Status::Rejected, "estate_nobles does not have the privilege nobles_land".into()));
        assert!(record::posted().is_empty());
    }
}
