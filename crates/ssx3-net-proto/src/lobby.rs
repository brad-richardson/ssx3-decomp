//! Which race protocol a lobby server's players race with, settled before
//! two of them are paired. Two versions never meet in a race.
//!
//! The server's first reply (`@dir`) says what it can do in two fields that
//! a server of the original game doesn't send. The game answers with one
//! version and what it can do of the rest when it logs in.

use crate::{Delivery, VERSION};

/// The field with the versions the server speaks: numbers with commas.
pub const VERSIONS_KEY: &str = "S3NP";
/// The field with what else it can do: words with commas. Unknown words are
/// passed over.
pub const CAPABILITIES_KEY: &str = "S3CAP";

/// The word for each [`Delivery`], the one this crate prefers first.
const DELIVERIES: [(&str, Delivery); 2] = [
    ("forwarded", Delivery::Forwarded),
    ("framed", Delivery::Framed),
];

/// The two fields of a server's first reply.
#[derive(Debug, Clone, Copy, Default)]
pub struct Offer<'a> {
    pub versions: Option<&'a str>,
    pub capabilities: Option<&'a str>,
}

/// What a server turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Server {
    /// One of the original game: no word of this protocol.
    Stock,
    /// It races with this version, with any of these.
    Race(Vec<Delivery>),
}

/// Why this game can't race on a server, for the player to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unusable {
    /// It was a server of this protocol before and says nothing now. It is
    /// not taken for a stock one.
    Changed,
    /// It only speaks newer versions: the game needs an update.
    GameTooOld,
    /// It only speaks older versions, or can do nothing this game can.
    ServerTooOld,
    /// The fields make no sense.
    Unreadable,
}

/// What to do with a server that said `offer`. `known` is whether it spoke
/// this protocol the last time, or the player said that it does.
pub fn choose(offer: Offer, known: bool) -> Result<Server, Unusable> {
    let Some(versions) = offer.versions else {
        return if known {
            Err(Unusable::Changed)
        } else {
            Ok(Server::Stock)
        };
    };
    let versions: Vec<u16> = (versions.split(','))
        .map(|v| v.parse().map_err(|_| Unusable::Unreadable))
        .collect::<Result<_, _>>()?;
    if !versions.contains(&VERSION) {
        return Err(if versions.iter().any(|v| *v > VERSION) {
            Unusable::GameTooOld
        } else {
            Unusable::ServerTooOld
        });
    }
    let words: Vec<&str> = offer.capabilities.unwrap_or("").split(',').collect();
    let both = DELIVERIES.iter().filter(|(word, _)| words.contains(word));
    let both: Vec<Delivery> = both.map(|(_, d)| *d).collect();
    if both.is_empty() {
        return Err(Unusable::ServerTooOld);
    }
    Ok(Server::Race(both))
}
