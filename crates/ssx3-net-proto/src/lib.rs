//! The online race protocol, version 1: what a player's game and the relay
//! between the players send each other, as bytes and as Rust types, and the
//! state of a race at both ends. No sockets, clocks or game code: the client
//! and the server share this crate.
//!
//! A race is a lockstep: every game runs the same ticks from the same inputs,
//! and only inputs are sent. In order:
//!
//! 1. [`Hello`] from each player: its game and its pick.
//! 2. [`Race`] from the relay: everything about the race, which each player
//!    compares with its own game and loads, or answers with
//!    [`Message::Refuse`].
//! 3. [`Ready`] from each player, with the hash of what it loaded, then one
//!    [`Start`] from the relay when all are the same.
//! 4. [`Input`] packets. Each carries every sample the other side hasn't
//!    acknowledged, so a lost packet is made up by the next one.
//! 5. A [`StateHash`] every [`HASH_EVERY`] ticks: equal hashes, equal races.
//! 6. [`RaceResult`] from each player, and the relay's [`Verdict`] on them.
//!
//! 1 to 3 and 6 are control messages: numbered, and repeated until received.
//! [`Player`] and [`Relay`] are the two ends of all this.
//!
//! All numbers are little-endian. Decoding takes any bytes and never panics;
//! what it accepts, encoding gives back byte for byte. The specification and
//! the source of `tests/fixtures` are in
//! <https://github.com/brad-richardson/ssx3-decomp-server>, under `spec`.

#![forbid(unsafe_code)]

mod input;
mod lobby;
mod packet;
mod player;
mod race;
mod relay;
mod session;
mod settings;
mod state;
mod track;
mod wire;

pub use input::{Frame, Frames, Input, PeerInput, Sample, CHANNELS, MAX_SAMPLES};
pub use lobby::{choose, Offer, Server, Unusable, CAPABILITIES_KEY, VERSIONS_KEY};
pub use packet::{
    Departure, Dropped, Echo, Message, Outcome, Packet, PlayerData, RaceResult, Ready, Standing,
    Start, StateHash, Verdict, HEADER_BYTES, MAX_PACKET, MAX_PLAYERS, MAX_TICK, PLAYER_DATA_BYTES,
    RELAY, VERSION,
};
pub use player::{End, Inputs, Player, PlayerPhase};
pub use race::{
    Delivery, Event, Hello, Human, Identity, Loadout, Mismatch, Mode, Pick, Profile, Race,
};
pub use relay::{Relay, RelayPhase};
pub use session::{
    Violation, CONTROL_REPEAT, INPUT_AHEAD, INPUT_REPEAT, JOIN_LIMIT, KEEP_ALIVE, LINK_LIMIT,
    LOAD_LIMIT, REPORT_LIMIT, SILENCE_LIMIT, START_WAIT,
};
pub use settings::{settings_hash, GAME_DATA, GUEST_AFFECTING};
pub use state::{RaceState, RiderState, StateChain, HASH_EVERY};
pub use track::Track;
pub use wire::Error;
