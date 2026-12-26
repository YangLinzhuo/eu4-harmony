//! Paradox script reference shared by the game and the command line.
//! Only the game needs the native dispatch code.

#[cfg(feature = "runtime")]
mod centers;
#[cfg(feature = "runtime")]
mod changes;
#[cfg(feature = "runtime")]
mod country_events;
#[cfg(feature = "runtime")]
mod observations;
#[cfg(feature = "runtime")]
mod on_actions;

/// Collect the dependency points of the on actions in this build.
#[cfg(feature = "runtime")]
pub fn points() -> Vec<eu4_harmony_core_native::points::Point> {
    let mut points = on_actions::points();
    points.extend(centers::points());
    points.extend(changes::points());
    points.extend(country_events::points());
    points.extend(observations::points());
    points
}

/// A family of script entries with the same syntax and file location.
pub struct Category {
    pub topic: &'static str,
    pub title: &'static str,
    pub files: &'static str,
    pub entries: &'static [Entry],
}

/// One keyword and the context in which the game runs it.
pub struct Entry {
    pub name: &'static str,
    pub summary: &'static str,
    pub scopes: &'static [Scope],
    pub details: &'static str,
    /// Statements inside the keyword's block. The reference supplies the key.
    pub example_body: &'static str,
}

pub struct Scope {
    pub name: &'static str,
    pub kind: &'static str,
    pub role: &'static str,
}

pub const CATALOGUE: &[Category] = &[Category { topic: "on_actions", title: "On actions", files: "common/on_actions/*.txt", entries: catalogue::ENTRIES }];

const ON_WAR_DECLARED: Entry = Entry {
    name: "on_war_declared",
    summary: "Fires once after a successful declaration of war.",
    scopes: &[
        Scope { name: "ROOT", kind: "country", role: "The country declaring war." },
        Scope { name: "FROM", kind: "country", role: "The original target, even if another country leads the defense." },
    ],
    details: "Both sides have added their initial participants. The scripted diplomatic effect has run. Rejected declarations, joining an existing war and loading a save do not fire this action. For the initial leaders of a new war, including wars created outside a declaration, use on_war_created.",
    example_body: "change_variable = { which = my_mod_wars_declared value = 1 }\nFROM = { change_variable = { which = my_mod_wars_received value = 1 } }",
};

mod catalogue;
#[cfg(feature = "runtime")]
mod monitor;
#[cfg(feature = "runtime")]
pub use monitor::{diplomacy, frame, reset, session_began, transition};
