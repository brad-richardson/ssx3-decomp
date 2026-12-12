//! Which race protocol two players and their server use, settled in the lobby
//! before anyone is paired. Two versions never meet in a race.
//!
//! The same two [fields](Fields) go three ways. The server's first reply
//! (`@dir`) offers what it can do, which a server of the original game
//! doesn't. The game answers at its login with one version and the deliveries
//! both know ([`choose`], [`admit`]). With the race the server names the one
//! version and the one delivery it is raced with ([`pair`],
//! [`Terms::selected`]).

use crate::Delivery;

/// The field with the versions: numbers with commas.
pub const VERSIONS_KEY: &str = "S3NP";
/// The field with the deliveries: words with commas. They go for every
/// version beside them. Words that aren't known are passed over.
pub const CAPABILITIES_KEY: &str = "S3CAP";

const DELIVERIES: [(&str, Delivery); 2] = [
    ("forwarded", Delivery::Forwarded),
    ("framed", Delivery::Framed),
];

/// The two fields of one lobby message.
#[derive(Debug, Clone, Copy, Default)]
pub struct Fields<'a> {
    pub versions: Option<&'a str>,
    pub capabilities: Option<&'a str>,
}

/// What one side can do, the best first.
#[derive(Debug, Clone, Copy)]
pub struct Build<'a> {
    pub versions: &'a [u16],
    pub deliveries: &'a [Delivery],
}

/// What a game and its server both can do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terms {
    pub version: u16,
    /// At least one.
    pub deliveries: Vec<Delivery>,
}

/// What a server turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Server {
    /// One of the original game: no word of this protocol.
    Stock,
    Race(Terms),
}

/// Why this game can't race on a server, for the player to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unusable {
    /// It was a server of this protocol before and says nothing now. It is
    /// not taken for a stock one.
    Changed,
    /// It speaks a newer version and none of this game's: the game needs an
    /// update.
    GameTooOld,
    /// It only speaks older versions, or has no delivery this game has.
    ServerTooOld,
    /// The fields make no sense, or name what wasn't offered.
    Unreadable,
}

/// Why a server doesn't take a game's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Malformed,
    Version,
    Capability,
}

/// The versions and the words of two fields that are there and well formed:
/// no version 0, sign, space, leading zero or empty part, and nothing twice.
fn read(fields: Fields<'_>) -> Option<(Vec<u16>, Vec<&str>)> {
    let parts = |text: &'_ str| text.split(',').map(str::to_owned).collect::<Vec<_>>();
    let versions: Vec<u16> = (parts(fields.versions?).iter())
        .map(|v| {
            v.parse()
                .ok()
                .filter(|n: &u16| *n > 0 && n.to_string() == *v)
        })
        .collect::<Option<_>>()?;
    let words: Vec<&str> = fields.capabilities?.split(',').collect();
    let letter = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    let is_word = |w: &&str| !w.is_empty() && w.chars().all(letter);
    let twice = (1..versions.len()).any(|i| versions[..i].contains(&versions[i]))
        || (1..words.len()).any(|i| words[..i].contains(&words[i]));
    (words.iter().all(is_word) && !twice).then_some((versions, words))
}

/// The deliveries of `build` that are among `words`.
fn common(build: &Build, words: &[&str]) -> Vec<Delivery> {
    let named = |d: &Delivery| {
        DELIVERIES
            .iter()
            .any(|(w, of)| of == d && words.contains(w))
    };
    build.deliveries.iter().copied().filter(named).collect()
}

/// The game: what to do with a server whose first reply had these fields.
/// `known` is whether it spoke this protocol the last time, or the player
/// said that it does.
pub fn choose(offer: Fields, known: bool, build: &Build) -> Result<Server, Unusable> {
    if offer.versions.is_none() {
        return if known {
            Err(Unusable::Changed)
        } else {
            Ok(Server::Stock)
        };
    }
    let (versions, words) = read(offer).ok_or(Unusable::Unreadable)?;
    let Some(version) = build.versions.iter().find(|v| versions.contains(v)) else {
        let newest = build.versions.iter().max();
        return Err(if versions.iter().max() > newest {
            Unusable::GameTooOld
        } else {
            Unusable::ServerTooOld
        });
    };
    let deliveries = common(build, &words);
    if deliveries.is_empty() {
        return Err(Unusable::ServerTooOld);
    }
    Ok(Server::Race(Terms {
        version: *version,
        deliveries,
    }))
}

/// The server: what to do with a game that logs in with these fields. `None`
/// for a game without any, which is an original one and never paired with
/// those that have them.
pub fn admit(answer: Fields, build: &Build) -> Result<Option<Terms>, Refusal> {
    if answer.versions.is_none() && answer.capabilities.is_none() {
        return Ok(None);
    }
    let (versions, words) = read(answer).ok_or(Refusal::Malformed)?;
    let &[version] = versions.as_slice() else {
        return Err(Refusal::Malformed);
    };
    if !build.versions.contains(&version) {
        return Err(Refusal::Version);
    }
    let deliveries = common(build, &words);
    if deliveries.is_empty() {
        return Err(Refusal::Capability);
    }
    Ok(Some(Terms {
        version,
        deliveries,
    }))
}

/// The server: what two games race with, or `None` when they can't.
pub fn pair(a: &Terms, b: &Terms) -> Option<(u16, Delivery)> {
    let both = a.deliveries.iter().find(|d| b.deliveries.contains(d));
    both.filter(|_| a.version == b.version)
        .map(|d| (a.version, *d))
}

impl Terms {
    /// The values of [`VERSIONS_KEY`] and [`CAPABILITIES_KEY`] for the game's
    /// answer.
    pub fn answer(&self) -> (String, String) {
        let words = DELIVERIES
            .iter()
            .filter(|(_, d)| self.deliveries.contains(d));
        let words: Vec<&str> = words.map(|(word, _)| *word).collect();
        (self.version.to_string(), words.join(","))
    }

    /// The game: the delivery of the race it was paired for, which goes into
    /// its [`Assignment`](crate::Assignment).
    pub fn selected(&self, race: Fields) -> Result<Delivery, Unusable> {
        let (versions, words) = read(race).ok_or(Unusable::Unreadable)?;
        let found = DELIVERIES.iter().find(|(word, _)| words == [*word]);
        found
            .map(|(_, delivery)| *delivery)
            .filter(|d| versions == [self.version] && self.deliveries.contains(d))
            .ok_or(Unusable::Unreadable)
    }
}
