//! The online race protocol, version 1: what two games (or a game and the
//! relay between them) send each other, as bytes and as Rust types. No
//! sockets, clocks or game code: the client and the server share this crate.
//!
//! A race is a lockstep: both games run the same ticks from the same inputs,
//! and only inputs are sent. In order:
//!
//! 1. [`Hello`]: each side says what it would run; any difference is answered
//!    with [`Message::Refuse`] before anything loads ([`Hello::check`]).
//! 2. [`PlayerData`]: the block the game exchanges about each player.
//! 3. [`Message::Ready`] from both, then one [`Start`] from the relay.
//! 4. [`Input`] packets, each repeating the latest samples, so a lost packet
//!    is made up by the next one and nothing waits for a resend.
//! 5. A [`StateHash`] every [`HASH_EVERY`] ticks: equal hashes, equal races.
//! 6. [`RaceResult`] from both, which counts when they are equal.
//!
//! Every packet also carries the acknowledgement and the three times a
//! round trip is measured from ([`Packet`]).
//!
//! All numbers are little-endian. Decoding takes any bytes and never panics;
//! what it accepts, encoding gives back byte for byte. `tests/vectors.txt`
//! holds one packet of each kind as bytes.

#![forbid(unsafe_code)]

mod handshake;
mod input;
mod packet;
mod settings;
mod state;
mod wire;

pub use handshake::{Hello, Mismatch};
pub use input::{Input, Sample, CHANNELS, INPUT_REPEAT, MAX_SAMPLES};
pub use packet::{
    Dropped, Echo, EndReason, Message, Outcome, Packet, PlayerData, Quit, RaceResult, Standing,
    Start, StateHash, HEADER_BYTES, MAX_PACKET, MAX_PLAYERS, MAX_TICK, PLAYER_DATA_BYTES, RELAY,
    VERSION,
};
pub use settings::{settings_hash, GAME_DATA, GUEST_AFFECTING};
pub use state::{RaceState, RiderState, StateChain, HASH_EVERY};
pub use wire::Error;
