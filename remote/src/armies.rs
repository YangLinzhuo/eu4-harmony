//! The player's armies and the armies they can see: reading them, the routes
//! the game would choose, and moving and stopping them. A move or stop is the
//! player's order: it takes the army back from an extension moving it.
use crate::{choices::Choice, recruiting::UnitKind, ArmyId, ArmyList, CountryTag, ProvinceId};
use serde::{Deserialize, Serialize};

/// An overland march starting today, without issuing an order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct MarchEstimate {
    /// Days rounded up once for the whole route. Zero only for an empty route.
    pub days: u32,
    /// Today's date plus the estimated days.
    pub arrival_date: crate::Date,
    /// Provinces in travel order, including any locked first step.
    pub route: Vec<ProvinceId>,
}

group! {
    /// The player's armies and the armies they can see.
    "army": ArmyRequest, ArmyAnswer;

    /// One of the player's armies or fleets.
    country Get "get" {
        /// The army.
        army: ArmyId,
    } -> Army, "the army: id, owner, kind (army or navy), province, regiments (or a navy's ships), in_battle, sieging, assaulting, retreating, exiled, movement_locked, attached_to (the army or navy it follows; null when unattached), mission (its active native mission, or null when idle), mothballed (a navy's mothball state; false for an army), blocked (deprecated in api 0.4; kept for 0.3 compatibility), route (the provinces still to go, in order), route_by (who set the route: this_mod, other_mod or player_or_game; null without one), aboard (the navy an army is aboard; null on land), carrying (a navy's regiments aboard), units (its regiments, or a navy's ships, by kind), strength and max_strength (its regiments' or ships' summed, 1 for one at full: an army's men are 1000 times it), morale and max_morale (as its panel shows them), leader (the leader's id; null without one) and maintenance (ducats a month at full maintenance, before the sliders; null in the player's view for another country's)";
    /// The player's armies and fleets.
    country List "list" {} -> Vec<Army>, "the armies and fleets, each as army.get answers it";
    /// The regiments of an army of the player's, or a fleet's ships, in the
    /// game's order (the panel sorts them by kind).
    country Regiments "regiments" {
        /// The player's army or fleet.
        army: ArmyId,
    } -> Vec<Regiment>, "each regiment or ship: id, name, kind, unit_type (its key), strength (1 at full) and morale";
    /// The land armies in a province: every one for an extension and in the
    /// full view; in the player's view only those the player sees, none
    /// under fog of war, and not ready while visibility has not caught up
    /// with the date; of another country's army only map-visible states
    /// (in_battle, sieging, assaulting, retreating, exiled) are read.
    game At "at" {
        /// The province.
        province: ProvinceId,
    } -> Vec<Army>, "the armies there, each as army.get answers it, the route read for the player's own only";
    /// The route the game itself would choose for an army or a fleet of the
    /// player's (when movement-locked, keeping the locked first step and
    /// continuing from there); not_found, with the reason, when there is none.
    country RouteTo "route_to" {
        /// The player's army or fleet.
        army: ArmyId,
        /// Where it should go.
        province: ProvinceId,
    } -> Vec<ProvinceId>, "the provinces on the route, in order; empty when the army is there already";
    /// Estimates a march for a land army along the route the game would choose,
    /// keeping a locked first step and counting progress toward an unchanged first step.
    /// Future changes in speed or access can change the arrival date.
    country TravelTime "travel_time" {
        /// The player's land army, not aboard a fleet.
        army: ArmyId,
        /// Where the army would march.
        province: ProvinceId,
    } -> MarchEstimate, "estimated days and arrival_date for an overland march starting now, and the route in order, without giving an order";
    /// Whether an army of the player's may go from a province to a
    /// neighboring one now: military access and terrain, and the strait
    /// between them, if any, open to it; forts are not considered.
    country CanStep "can_step" {
        /// The player's land army.
        army: ArmyId,
        /// The province it would go from.
        from: ProvinceId,
        /// The neighboring province it would go to.
        to: ProvinceId,
    } -> bool, "whether it may";
    /// Whether an army of the player's may attack an army the player sees,
    /// wherever that is.
    game CanAttack "can_attack" {
        /// The player's land army.
        army: ArmyId,
        /// The army to attack.
        target: ArmyId,
    } -> bool, "whether it may";
    /// Orders an army or a fleet of the player's along the game's route, as
    /// the player would, also while the game is paused. Done means the route
    /// is set, not that the army has arrived. An army ordered onto a sea zone
    /// where a fleet of the player's is boards it there; armies aboard a
    /// fleet move with it, and an army aboard ordered to a coastal province
    /// lands there. With transports, an army is carried across the sea by
    /// the player's fleets as the player's automatic transport carries it.
    country Move "move" {
        /// The player's army or fleet.
        army: ArmyId,
        /// Where it should go.
        province: ProvinceId,
        /// For a land army: have the player's fleets carry it there, as the
        /// right click's "use transports" does, rather than by land; absent
        /// or false for the route by land.
        transports: Option<bool>,
    } -> (), "nothing";
    /// Stops an army of the player's where it is, as the player would, also
    /// while the game is paused.
    country Stop "stop" {
        /// The player's land army.
        army: ArmyId,
    } -> (), "nothing";
    /// The player's land army shown in the open army panel.
    game Selected "selected" {} -> ArmyId, "the army's id";
    /// What the army or fleet panel's buttons offer for one of the player's
    /// armies or fleets now: split, merge (with the player's others of its
    /// kind in its province), disband, detach_kind (once for each kind of
    /// regiment or ship it has), and attach (with the armies or fleets it may
    /// attach to) or detach when it is attached; consolidate, drill or
    /// stop_drill, attach_to_transport or detach_from_transport,
    /// detach_special_units, scorch_earth, seize_colony, burn_colony and
    /// attack_natives for an army; patrol, evade, and auto_transport or
    /// stop_auto_transport for a fleet; each with whether the player can, why
    /// not as the button's tooltip says, and what it costs.
    country Options "options" {
        /// The player's army or fleet.
        army: ArmyId,
    } -> Vec<ArmyAction>, "the buttons: action (the capability that presses it), can, reasons, cost, kind (detach_kind's; null for the others) and targets (attach's; null for the others)";
    /// Splits an army or a fleet in half, as the panel's button does: the
    /// new one takes the smaller half.
    country Split "split" {
        /// The player's army or fleet.
        army: ArmyId,
    } -> ArmyId, "the new army or fleet";
    /// Merges armies, or fleets, of the player's in one province into the
    /// first, as the panel's button does with them selected.
    country Merge "merge" {
        /// The player's armies, or fleets, the first the one the others
        /// merge into.
        armies: ArmyList,
    } -> (), "nothing";
    /// Disbands an army or a fleet of the player's, as the panel's button
    /// does once the player confirms.
    country Disband "disband" {
        /// The player's army or fleet.
        army: ArmyId,
    } -> (), "nothing";
    /// Consolidates an army's regiments, as the panel's button does: the
    /// men of weak regiments fill up the others of their kind, and the
    /// emptied ones are removed.
    country Consolidate "consolidate" {
        /// The player's land army.
        army: ArmyId,
    } -> (), "nothing";
    /// Has an army drill, as the panel's button does: it stays where it is.
    country Drill "drill" {
        /// The player's land army.
        army: ArmyId,
    } -> (), "nothing";
    /// Stops an army drilling, as the panel's button does.
    country StopDrill "stop_drill" {
        /// The player's land army.
        army: ArmyId,
    } -> (), "nothing";
    /// Detaches every regiment or ship of a kind from an army or a fleet of
    /// the player's into a new one, as a click on the kind's icon on its
    /// card does. Refused with the game's reasons, which `army.options`
    /// gives beforehand.
    country DetachKind "detach_kind" {
        /// The player's army or fleet.
        army: ArmyId,
        /// The kind to detach: infantry, cavalry or artillery from an army,
        /// heavy_ship, light_ship, galley or transport from a fleet.
        kind: UnitKind,
    } -> ArmyId, "the new army or fleet";
    /// Attaches an army or a fleet of the player's to another in its
    /// province, as the panel's Attach button and its window do: it then
    /// follows that one. Refused when the game would not let it attach
    /// there; `army.options` lists those it may attach to.
    country Attach "attach" {
        /// The player's army or fleet.
        army: ArmyId,
        /// The army or fleet to attach to.
        target: ArmyId,
    } -> (), "nothing";
    /// Detaches an army or a fleet of the player's from the one it is
    /// attached to, as the panel's Detach button does.
    country Detach "detach" {
        /// The player's attached army or fleet.
        army: ArmyId,
    } -> (), "nothing";
    /// Attaches an army of the player's in a port to the transports there,
    /// as the panel's Attach to Transport button does: it embarks when they
    /// leave. Refused with the game's reasons.
    country AttachToTransport "attach_to_transport" {
        /// The player's land army.
        army: ArmyId,
    } -> (), "nothing";
    /// Detaches an army of the player's from the transports it waits for,
    /// as the panel's Detach from Transport button does.
    country DetachFromTransport "detach_from_transport" {
        /// The player's land army.
        army: ArmyId,
    } -> (), "nothing";
    /// Detaches an army's special units (those a government, an estate or
    /// an idea gives, such as banners) into a new army, as the panel's
    /// Detach Special Units button does. Refused with the game's reasons.
    country DetachSpecialUnits "detach_special_units" {
        /// The player's land army.
        army: ArmyId,
    } -> ArmyId, "the new army";
    /// Has a fleet of the player's carry the player's armies on its own, as
    /// the fleet panel's Enable Automatic Transportation button does.
    /// Refused while it is mothballed or has no ship that carries troops.
    country AutoTransport "auto_transport" {
        /// The player's fleet.
        army: ArmyId,
    } -> (), "nothing";
    /// Stops a fleet of the player's carrying armies on its own, as the
    /// fleet panel's Disable Automatic Transportation button does.
    country StopAutoTransport "stop_auto_transport" {
        /// The player's fleet.
        army: ArmyId,
    } -> (), "nothing";
    /// Gives a fleet of the player's a mission, as the fleet panel's mission
    /// buttons and then the map do: protect_trade, privateer or
    /// hunt_pirates in a trade node; hunt_fleets, blockade or intercept in
    /// a sea region; patrol or evade towards where the fleet was last moved
    /// (army.move it first). Refused when the game's command refuses it,
    /// with no reason.
    country Mission "mission" {
        /// The player's fleet.
        army: ArmyId,
        /// The mission: protect_trade, privateer, hunt_pirates,
        /// hunt_fleets, blockade, intercept, patrol or evade.
        mission: String,
        /// For protect_trade, privateer and hunt_pirates the trade node's
        /// number, for hunt_fleets, blockade and intercept the sea region's,
        /// as the game numbers them (the index in its list of them).
        target: Option<u32>,
    } -> (), "nothing";
    /// Stops a fleet's mission, as the fleet panel's button does.
    country StopMission "stop_mission" {
        /// The player's fleet.
        army: ArmyId,
    } -> (), "nothing";
    /// Scorches the earth of the province the army is in, a province of
    /// the player's, for military points, as the army panel's button does:
    /// enemy armies there lose supply.
    country ScorchEarth "scorch_earth" {
        /// The player's land army.
        army: ArmyId,
    } -> (), "nothing";
    /// Takes over the colony the army is in, an enemy's, for military
    /// points, as the army panel's button does.
    country SeizeColony "seize_colony" {
        /// The player's land army.
        army: ArmyId,
    } -> (), "nothing";
    /// Burns the colony the army is in, an enemy's, for military points, as
    /// the army panel's button does.
    country BurnColony "burn_colony" {
        /// The player's land army.
        army: ArmyId,
    } -> (), "nothing";
    /// Attacks the natives of the uncolonized province the army is in, for
    /// military points, as the army panel's button does.
    country AttackNatives "attack_natives" {
        /// The player's land army.
        army: ArmyId,
    } -> (), "nothing";
}

/// One of the army or fleet panel's buttons.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct ArmyAction {
    /// The capability that presses it: split, merge, disband, detach_kind,
    /// attach, detach, consolidate, drill, stop_drill, attach_to_transport,
    /// detach_from_transport, detach_special_units, or for a fleet the
    /// mission patrol or evade, auto_transport or stop_auto_transport.
    pub action: String,
    #[serde(flatten)]
    pub choice: Choice,
    /// For detach_kind, the kind it detaches; null for the others.
    pub kind: Option<UnitKind>,
    /// For attach, the armies or fleets in its province the game would let
    /// it attach to; null for the others.
    pub targets: Option<Vec<ArmyId>>,
}

impl ArmyAction {
    /// A button that takes nothing more than the army.
    pub fn new(action: &str, choice: Choice) -> Self {
        ArmyAction { action: action.into(), choice, kind: None, targets: None }
    }
}

/// Whether an army fights on land or at sea.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, crate::shape::Shaped)]
#[serde(rename_all = "snake_case")]
pub enum ArmyKind {
    Army,
    Navy,
}

/// The native mission an army or fleet is running (`CUnitMission` type).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, crate::shape::Shaped)]
#[serde(rename_all = "snake_case")]
pub enum UnitMission {
    ProtectTrade,
    Privateer,
    HuntPirates,
    Patrol,
    Explore,
    Evade,
    HuntFleets,
    Blockade,
    Intercept,
    Repair,
    Circumnavigate,
    ExploreLand,
    HuntRebels,
    CarpetSiege,
    Drill,
    /// Any other non-idle mission kind returned by the game.
    Other,
}

/// Deprecated in api 0.4 (kept for api 0.3 compatibility): hard states that
/// prevent `army.stop` on a land army. Prefer the dedicated state fields on
/// [`Army`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, crate::shape::Shaped)]
#[serde(rename_all = "snake_case")]
pub enum Blocked {
    InBattle,
    /// Legacy variant kept for api 0.3 compatibility; besieging armies may
    /// take routes and orders unless assaulting a fort, and this variant is no
    /// longer emitted.
    Sieging,
    /// It is assaulting a besieged fort (`CSiege::assault` is set).
    Assaulting,
    Retreating,
    /// Legacy variant kept for api 0.3 compatibility; exiled armies may take
    /// routes and orders and this variant is no longer emitted.
    Exiled,
    MovementLocked,
    /// It is attached to another army.
    Attached,
    /// Legacy variant kept for api 0.3 compatibility; having followers attached
    /// no longer blocks orders and is no longer emitted.
    HasFollowers,
    /// Legacy variant kept for api 0.3 compatibility; native missions no
    /// longer block routes or orders (read `army.mission` instead) and this
    /// variant is no longer emitted.
    Busy,
}

/// Who set the route an army follows, as the caller sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, crate::shape::Shaped)]
#[serde(rename_all = "snake_case")]
pub enum RouteBy {
    /// The calling extension, and nobody changed it since.
    ThisMod,
    /// Another extension, which keeps moving the army until someone else
    /// orders it.
    OtherMod,
    /// The player (remote control included) or the game itself.
    PlayerOrGame,
}

/// An army, or a navy, with its factual state, composition, and route.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct Army {
    pub id: ArmyId,
    pub owner: CountryTag,
    pub kind: ArmyKind,
    /// Where it is: a sea zone or a port for a navy.
    pub province: Option<ProvinceId>,
    /// Its regiments; a navy's ships.
    pub regiments: u32,
    /// Whether it is in a battle.
    #[serde(default)]
    pub in_battle: bool,
    /// Whether a land army is besieging a province; false for a navy.
    #[serde(default)]
    pub sieging: bool,
    /// Whether a land army is assaulting a besieged fort; false for a navy.
    #[serde(default)]
    pub assaulting: bool,
    /// Whether a land army is retreating; false for a navy.
    #[serde(default)]
    pub retreating: bool,
    /// Whether a land army is exiled (black-flagged); false for a navy.
    #[serde(default)]
    pub exiled: bool,
    /// Whether movement into the next province is locked (for a navy, also
    /// true while an army aboard it is movement-locked).
    #[serde(default)]
    pub movement_locked: bool,
    /// The army or navy this unit is attached to; null when unattached.
    #[serde(default)]
    pub attached_to: Option<ArmyId>,
    /// The native mission this unit is running; null when idle.
    #[serde(default)]
    pub mission: Option<UnitMission>,
    /// Whether a navy is mothballed; false for an army.
    #[serde(default)]
    pub mothballed: bool,
    /// Deprecated in api 0.4: kept for api 0.3 compatibility, listing the hard
    /// states that prevent stopping an army (`in_battle`, `assaulting`,
    /// `retreating`, `movement_locked`, `attached`). Prefer the dedicated
    /// state fields above.
    #[serde(default)]
    pub blocked: Vec<Blocked>,
    /// The provinces still to go, in order; read for the player's own
    /// armies only.
    pub route: Vec<ProvinceId>,
    /// Who set its route; none without one.
    pub route_by: Option<RouteBy>,
    /// The navy an army is aboard; none on land, and for a navy.
    pub aboard: Option<ArmyId>,
    /// A navy's regiments aboard; 0 for an army.
    pub carrying: u32,
    /// Its regiments by kind; a navy's ships.
    pub units: Units,
    /// Its regiments' or ships' strength, summed, 1 for one at full: an
    /// army's men are 1000 times it.
    pub strength: f64,
    /// The strength it has at full.
    pub max_strength: f64,
    /// Its morale as its panel shows it: its regiments' or ships' morale
    /// weighted by their strength.
    pub morale: f64,
    /// The morale it can have, as its panel shows it.
    pub max_morale: f64,
    /// The leader leading it, by its id (as leader.list gives it); none
    /// without one.
    pub leader: Option<u32>,
    /// What its regiments or ships cost its owner a month in ducats at full
    /// maintenance, before the maintenance sliders; null in the player's
    /// view for another country's.
    pub maintenance: Option<f64>,
}

/// An army's regiments, or a navy's ships, by kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct Units {
    pub infantry: u32,
    pub cavalry: u32,
    pub artillery: u32,
    pub heavy_ship: u32,
    pub light_ship: u32,
    pub galley: u32,
    pub transport: u32,
}

/// A regiment of an army, or a ship of a navy.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct Regiment {
    /// Its number among the game's regiments.
    pub id: u32,
    /// Its name as the game shows it.
    pub name: String,
    pub kind: UnitKind,
    /// The key of its unit type, such as `western_medieval_infantry`.
    pub unit_type: String,
    /// 1 at full: a regiment's men are 1000 times it.
    pub strength: f64,
    pub morale: f64,
}
