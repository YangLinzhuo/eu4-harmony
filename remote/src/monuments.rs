//! Monuments: world-wide great projects (monuments and canals), the acting
//! country's and its direct subjects' monuments window, and what its buttons
//! do: upgrading, building, moving, canceling and boosting.
use crate::{choices::Choice, CountryTag, Date, ProvinceId};
use serde::{Deserialize, Serialize};

group! {
    /// Monuments and canals: world-wide great project reads, and upgrading,
    /// building, moving, canceling and boosting them.
    "monument": MonumentRequest, MonumentAnswer;

    /// Every built great project (monument or canal) standing in the world, in
    /// the order the game keeps them: its content key, localized name, kind,
    /// province, current owner (null when uncolonized), and tier. Pass
    /// `country` to filter to one country's provinces, and `include_subjects`
    /// with `country` to also include that country's direct subjects. Works
    /// even in observe mode with no country in view. In the player's view,
    /// projects in undiscovered provinces are omitted; in the full view
    /// (extensions and `--as-game`), every matching project is returned.
    world All "all" {
        /// Filter to this country's provinces (and its direct subjects when
        /// `include_subjects` is true). Every built project in the world when
        /// omitted.
        country: Option<CountryTag>,
        /// Also include provinces owned by `country`'s direct subjects
        /// (requires `country`).
        include_subjects: Option<bool>,
    } -> Vec<WorldMonument>, "the monuments: monument (its content key), name, kind (monument or canal), province, owner (country tag or null when uncolonized), tier";

    /// The built great projects in the acting country's provinces (and, when
    /// `include_subjects` is true, its direct subjects' provinces), in the
    /// order the game keeps them: where each stands, its owner, its tier, the
    /// modifier-adjusted upgrade duration in whole days for the next tier (null
    /// at max tier), and what upgrading it offers the acting country now
    /// (whether it can, the game's reasons why not and its cost in ducats).
    country List "list" {
        /// Include great projects in the acting country's direct subjects'
        /// provinces (false when omitted).
        include_subjects: Option<bool>,
    } -> Vec<MonumentOption>, "the monuments: monument (its content key), name, kind (monument or canal), province, owner, tier, upgrade_days (whole days to next tier; null at max tier), can, reasons, cost";

    /// Starts upgrading a monument in one of the acting country's or its
    /// direct subjects' provinces to its next tier, as the monuments window's
    /// button does, paying its cost in ducats. `rejected` with the game's
    /// reasons when the game would not let the acting country upgrade it now,
    /// as `monument.list` says beforehand; `not_found` for a key that names no
    /// great project in the acting country's or its direct subjects'
    /// provinces.
    country Upgrade "upgrade" {
        /// The great project's content key, such as `great_wall_of_china`.
        monument: String,
    } -> (), "null once the upgrade has begun";

    /// The great projects the world does not have yet that the monuments
    /// window offers to build in a province, such as a canal at its site:
    /// each one whose site is that province or which may stand anywhere,
    /// with whether the acting country can build it there now, the game's
    /// reasons why not and its cost in ducats.
    country Buildable "buildable" {
        /// The province.
        province: ProvinceId,
    } -> Vec<Buildable>, "the great projects: monument (its content key), name, kind, can, reasons, cost";

    /// Starts building a great project the world does not have yet in a
    /// province, as the monuments window's button does, paying its cost in
    /// ducats. `rejected` with the game's reasons, as `monument.buildable`
    /// gives them beforehand; `not_found` for a key that names no great
    /// project, or one the world has.
    country Build "build" {
        /// The great project's content key, such as `kiel_canal`.
        monument: String,
        /// The province to build it in: its site, for one that has one.
        province: ProvinceId,
    } -> (), "null once the construction has begun";

    /// Whether the acting country can move a monument from one of its or its
    /// direct subjects' provinces to its capital now, as the monuments
    /// window's move button says: the game's reasons why not (too big to move,
    /// already moving, subject type forbidden, no route there) and the cost in
    /// ducats, by the distance.
    country EvaluateMove "evaluate_move" {
        /// The great project's content key.
        monument: String,
    } -> Choice, "can, reasons, cost";

    /// Starts moving a monument from one of the acting country's or its direct
    /// subjects' provinces to its capital, as the monuments window's move
    /// button does, paying its cost in ducats. `rejected` with the game's
    /// reasons, as `monument.evaluate_move` gives them beforehand; `not_found`
    /// for a key that names no great project in the acting country's or its
    /// direct subjects' provinces.
    country Move "move" {
        /// The great project's content key.
        monument: String,
    } -> (), "null once the move has begun";

    /// The acting country's great projects under construction (being built,
    /// upgraded or moved) across its own and its direct subjects' provinces,
    /// each with its province, owner, the day it ends, and what the window's
    /// buttons offer for it: canceling it, and bringing it forward with
    /// manpower or with ducats, each with whether the acting country can, why
    /// not, its cost, and how many whole days one boost removes.
    country Constructions "constructions" {} -> Vec<MonumentConstruction>, "the constructions: monument, name, province, owner, start, end, cancel, boost_manpower, boost_manpower_days, boost_ducats, boost_ducats_days";

    /// Cancels a great project's construction built by the acting country (in
    /// its own or a direct subject's province), as the window's cancel button
    /// does; the game returns part of what it cost. `not_found` for a key that
    /// names none of the acting country's constructions.
    country Cancel "cancel" {
        /// The great project's content key.
        monument: String,
    } -> (), "null once it is canceled";

    /// Brings a great project's construction built by the acting country (in
    /// its own or a direct subject's province) forward, as the window's boost
    /// buttons do: with manpower or with ducats, paying the game's amount for
    /// the days the game gives. `rejected` with the game's reasons, as
    /// `monument.constructions` gives them beforehand.
    country Boost "boost" {
        /// The great project's content key.
        monument: String,
        /// What to pay with: `manpower` or `ducats`.
        with: String,
    } -> (), "null once it is brought forward";
}

/// Objective state of a built great project standing in the world.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct WorldMonument {
    /// Its content key, which the game's or a mod's great project files
    /// give it.
    pub monument: String,
    /// Its name, in the player language.
    pub name: String,
    pub kind: MonumentKind,
    /// The province it stands in.
    pub province: ProvinceId,
    /// The province's current owner; null when uncolonized.
    pub owner: Option<CountryTag>,
    /// Its tier, from 0 to 3.
    pub tier: u32,
}

/// A great project the world does not have yet, and building it in a
/// province.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct Buildable {
    /// Its content key.
    pub monument: String,
    /// Its name, in the player language.
    pub name: String,
    pub kind: MonumentKind,
    /// Whether the acting country can build it in the province now, why not,
    /// and what it costs.
    #[serde(flatten)]
    pub choice: Choice,
}

/// A great project's construction built by the acting country.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct MonumentConstruction {
    /// The great project's content key.
    pub monument: String,
    /// Its name, in the player language.
    pub name: String,
    /// The province the construction is in.
    pub province: ProvinceId,
    /// The province's current owner (the acting country or a direct subject).
    pub owner: CountryTag,
    pub start: Date,
    /// The day it ends, as boosting brings it forward.
    pub end: Date,
    /// Cancelling it.
    pub cancel: Choice,
    /// Bringing it forward with manpower: the cost is the manpower, as
    /// `country.get` counts it.
    pub boost_manpower: Choice,
    /// Whole days removed by one manpower boost (the
    /// `GREAT_PROJECT_MANPOWER_CONSTRUCTION_BOOST_AMOUNT_IN_DAYS` define,
    /// truncated to whole days).
    #[serde(default)]
    pub boost_manpower_days: u32,
    /// Bringing it forward with ducats.
    pub boost_ducats: Choice,
    /// Whole days removed by one ducats boost (the
    /// `GREAT_PROJECT_MONEY_CONSTRUCTION_BOOST_AMOUNT_IN_DAYS` define,
    /// truncated to whole days).
    #[serde(default)]
    pub boost_ducats_days: u32,
}

/// A great project in the acting country's or a direct subject's province.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, crate::shape::Shaped)]
pub struct MonumentOption {
    /// Its content key, which the game's or a mod's great project files
    /// give it.
    pub monument: String,
    /// Its name, as the window shows it, in the player language.
    pub name: String,
    pub kind: MonumentKind,
    /// The province it stands in.
    pub province: ProvinceId,
    /// The province's current owner (the acting country or a direct subject).
    pub owner: CountryTag,
    /// Its tier, from 0 to 3.
    pub tier: u32,
    /// Modifier-adjusted upgrade duration in whole days for the next tier,
    /// matching the game's upgrade tooltip and construction start; null at max
    /// tier.
    #[serde(default)]
    pub upgrade_days: Option<u32>,
    /// Whether the acting country can upgrade it now, why not, and what it
    /// costs.
    #[serde(flatten)]
    pub choice: Choice,
}

/// What kind of great project it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, crate::shape::Shaped)]
#[serde(rename_all = "snake_case")]
pub enum MonumentKind {
    Monument,
    Canal,
}
