//! The packet around every message, and the messages that are only a few
//! numbers. One packet is one datagram.

use crate::input::{Frames, Input, PeerInput};
use crate::race::{choice, Hello, Mismatch, Race};
use crate::wire::{limit, Error, Reader};

const MAGIC: &[u8; 4] = b"S3NP";
/// The protocol's version. The magic and the version keep their place in
/// every version, so any two can tell that they differ.
pub const VERSION: u16 = 1;
/// The bytes before the message.
pub const HEADER_BYTES: usize = 42;
/// The largest packet. Any usual path carries a datagram of 1200 bytes in one
/// piece; 24 of them are kept free for the number and the tag that a sealed
/// packet would add.
pub const MAX_PACKET: usize = 1176;
/// The riders a race can have. Two of them are players in a race people play.
pub const MAX_PLAYERS: u8 = 6;
/// The sender number of the relay; players are 0 to [`MAX_PLAYERS`] - 1.
pub const RELAY: u8 = 0xff;
/// No race reaches this tick (38 hours at 120 Hz); tick arithmetic below it
/// can't overflow.
pub const MAX_TICK: u32 = 0xff_ffff;
/// The block the game exchanges about each player (`BENetworkInt_PackPlayerData`).
pub const PLAYER_DATA_BYTES: usize = 0xc44;

/// `held` in a packet sent before anything was received.
const NOTHING_HELD: u32 = u32::MAX;

/// One packet between a player and the relay: players never hear from each
/// other directly. Times are the sender's own clock in microseconds, which
/// may start anywhere and wraps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    /// The race. Never used twice, also not for a rematch.
    pub race: [u8; 16],
    /// The player's slot, or [`RELAY`].
    pub sender: u8,
    /// The number of the control message in this packet: 1 for the first one
    /// this sender sends in the race, and one more for each. 0 with every
    /// other message ([`Message::is_control`]).
    pub number: u8,
    /// The number of the last control message received from the other side.
    pub received: u8,
    /// The next input tick the sender still wants from the receiver. From a
    /// player it is about the others' input, or the relay's frames; from the
    /// relay about that player's own input, and with
    /// [frames](crate::Delivery::Framed) it also moves past what came too
    /// late. Nothing below it is sent again.
    pub need_tick: u32,
    /// When the packet was sent.
    pub sent: u32,
    /// The latest packet received from the other side, once there is one.
    pub echo: Option<Echo>,
    pub message: Message,
}

/// What a packet says about the latest one received.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Echo {
    /// Its `sent`.
    pub sent: u32,
    /// How long ago it arrived, in microseconds.
    pub held: u32,
}

impl Echo {
    /// The round trip, for the side whose `sent` was echoed, on its clock
    /// `now`. `None` when the times contradict each other.
    pub fn round_trip(self, now: u32) -> Option<u32> {
        now.wrapping_sub(self.sent).checked_sub(self.held)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// Player: its game and its pick.
    Hello(Hello),
    /// Player: it can't play this race, and why.
    Refuse(Mismatch),
    /// Both: a piece of a player's data, to the relay and on to the others.
    PlayerData(PlayerData),
    /// Relay: the race. Sent once every player's `Hello` is there.
    Race(Race),
    /// Player: it has loaded the race.
    Ready(Ready),
    /// Relay: when the race starts.
    Start(Start),
    /// Player: its samples.
    Input(Input),
    /// Relay: another player's samples ([`Delivery::Forwarded`](crate::Delivery)).
    PeerInput(PeerInput),
    /// Relay: everyone's samples ([`Delivery::Framed`](crate::Delivery)).
    Frames(Frames),
    /// Player: its race so far.
    StateHash(StateHash),
    /// Both: nothing but the packet's own fields, when nothing else is due.
    KeepAlive,
    /// Player: it leaves.
    Quit,
    /// Relay: a player is out of the race.
    Dropped(Dropped),
    /// Player: the race as it ended here.
    Result(RaceResult),
    /// Relay: the last word about the race.
    Closed(Verdict),
}

/// One piece of a player's data block: [`PLAYER_DATA_BYTES`] in order, in
/// pieces of [`PlayerData::PIECE`] bytes and a shorter last one. The block is
/// the game's and is not checked here: a receiver must range-check it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerData {
    /// Whose it is.
    pub slot: u8,
    pub piece: u8,
    pub bytes: Vec<u8>,
}

impl PlayerData {
    pub const PIECE: usize = 1100;

    /// The whole block as its pieces.
    pub fn split(slot: u8, block: &[u8; PLAYER_DATA_BYTES]) -> Vec<PlayerData> {
        (0..)
            .zip(block.chunks(Self::PIECE))
            .map(|(piece, bytes)| PlayerData {
                slot,
                piece,
                bytes: bytes.to_vec(),
            })
            .collect()
    }

    fn check(&self) -> Result<(), Error> {
        limit(self.slot < MAX_PLAYERS, "slot")?;
        let before = usize::from(self.piece) * Self::PIECE;
        limit(before < PLAYER_DATA_BYTES, "player data piece")?;
        let want = (PLAYER_DATA_BYTES - before).min(Self::PIECE);
        (self.bytes.len() == want)
            .then_some(())
            .ok_or(Error::Length)
    }
}

/// The player's race is loaded: its riders are the described ones, in their
/// slots, and it waits before tick 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ready {
    /// [`Race::digest`] of the race that is loaded.
    pub race: u64,
    /// The hash of the loaded race ([`crate::StateChain::new`]).
    pub opening: u64,
}

/// The start, decided once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Start {
    /// When tick 0 runs, on the clock of the packet's `sent`. The receiver
    /// has the difference left, less the packet's way here. A player that
    /// hears of it late starts late and catches up: the ticks don't move.
    pub at: u32,
}

/// A player's race after `ticks` ticks ([`crate::StateChain`]). Two players'
/// hashes for the same number of ticks must be equal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateHash {
    pub ticks: u32,
    pub hash: u64,
}

/// The race as it ended, after the last tick that every player ran.
///
/// The last tick is the one after which no player is
/// [still riding](Outcome::Riding). Without [frames](crate::Delivery::Framed)
/// the race also ends where a player that left stops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RaceResult {
    /// The ticks run, and the race's hash after them.
    pub state: StateHash,
    /// Every rider's, by slot, the computer's too.
    pub standings: Vec<Standing>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Standing {
    pub outcome: Outcome,
    /// The game's finish time in ticks, penalties included, 0 without a
    /// finish. The game counts it from the start line, not from tick 0.
    pub finish_tick: u32,
    pub score: i32,
}

/// The first of these that happened to a rider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Outcome {
    Finished = 0,
    /// Gave up the event or ran out of time, as the game decides it.
    DidNotFinish = 1,
    /// Neither, when the race ended.
    Riding = 2,
    /// The player left.
    Quit = 3,
    /// The relay took the player out.
    Dropped = 4,
}

/// A player is out of the race, for everyone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dropped {
    pub slot: u8,
    /// The first tick without it: the end of the input the relay has of it.
    pub tick: u32,
    pub reason: Departure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Departure {
    /// It sent [`Message::Quit`].
    Quit = 0,
    /// Its input, or its acknowledgements, stopped coming.
    Silent = 1,
    /// Its packets broke the protocol.
    BadPackets = 2,
}

impl Departure {
    /// The outcome of a rider that left before anything else happened to it.
    pub fn outcome(self) -> Outcome {
        match self {
            Departure::Quit => Outcome::Quit,
            Departure::Silent | Departure::BadPackets => Outcome::Dropped,
        }
    }
}

/// How the race closed. It says what the reports are worth, not who won or
/// whether the race is ranked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Every player reported, and all the same.
    Agreed,
    /// The reports there are agree, but a player's is missing.
    Unconfirmed,
    /// The races or the reports differed.
    Disputed,
    /// It started, and no one reported.
    NoResult,
    /// It never started: a player could not play it, or left, or was silent
    /// or taken out.
    Refused(Mismatch),
    Left,
    Silent,
}

impl StateHash {
    fn check(&self) -> Result<(), Error> {
        limit(self.ticks <= MAX_TICK, "ticks")
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.ticks.to_le_bytes());
        out.extend_from_slice(&self.hash.to_le_bytes());
    }

    fn read(r: &mut Reader) -> Result<StateHash, Error> {
        Ok(StateHash {
            ticks: r.u32()?,
            hash: r.u64()?,
        })
    }
}

impl RaceResult {
    pub(crate) fn check(&self) -> Result<(), Error> {
        self.state.check()?;
        limit(
            (2..=usize::from(MAX_PLAYERS)).contains(&self.standings.len()),
            "standings",
        )?;
        for s in &self.standings {
            let finished = s.outcome == Outcome::Finished;
            limit(s.finish_tick <= MAX_TICK, "finish tick")?;
            limit(finished == (s.finish_tick != 0), "finish tick")?;
        }
        Ok(())
    }

    fn write(&self, out: &mut Vec<u8>) {
        self.state.write(out);
        out.push(self.standings.len() as u8);
        for s in &self.standings {
            out.push(s.outcome as u8);
            out.extend_from_slice(&s.finish_tick.to_le_bytes());
            out.extend_from_slice(&s.score.to_le_bytes());
        }
    }

    fn read(r: &mut Reader) -> Result<RaceResult, Error> {
        use Outcome::*;
        let outcomes = [Finished, DidNotFinish, Riding, Quit, Dropped];
        let state = StateHash::read(r)?;
        let n = r.u8()?;
        let standings = (0..n)
            .map(|_| {
                Ok(Standing {
                    outcome: choice(r.u8()?, &outcomes, |o| o as u8, "outcome")?,
                    finish_tick: r.u32()?,
                    score: r.u32()? as i32,
                })
            })
            .collect::<Result<_, Error>>()?;
        Ok(RaceResult { state, standings })
    }
}

impl Verdict {
    fn write(self, out: &mut Vec<u8>) {
        let (number, mismatch) = match self {
            Verdict::Agreed => (0, 0),
            Verdict::Unconfirmed => (1, 0),
            Verdict::Disputed => (2, 0),
            Verdict::NoResult => (3, 0),
            Verdict::Refused(m) => (4, m as u8),
            Verdict::Left => (5, 0),
            Verdict::Silent => (6, 0),
        };
        out.extend_from_slice(&[number, mismatch]);
    }

    fn read(r: &mut Reader) -> Result<Verdict, Error> {
        Ok(match (r.u8()?, r.u8()?) {
            (0, 0) => Verdict::Agreed,
            (1, 0) => Verdict::Unconfirmed,
            (2, 0) => Verdict::Disputed,
            (3, 0) => Verdict::NoResult,
            (4, m) => Verdict::Refused(Mismatch::from_number(m)?),
            (5, 0) => Verdict::Left,
            (6, 0) => Verdict::Silent,
            _ => return Err(Error::Value("verdict")),
        })
    }
}

/// Who may send a message.
enum From {
    Player,
    Relay,
    Both,
}

impl Message {
    fn kind(&self) -> (u8, From) {
        match self {
            Message::Hello(_) => (0x01, From::Player),
            Message::Refuse(_) => (0x02, From::Player),
            Message::PlayerData(_) => (0x03, From::Both),
            Message::Race(_) => (0x04, From::Relay),
            Message::Ready(_) => (0x05, From::Player),
            Message::Start(_) => (0x06, From::Relay),
            Message::Input(_) => (0x10, From::Player),
            Message::PeerInput(_) => (0x11, From::Relay),
            Message::Frames(_) => (0x12, From::Relay),
            Message::StateHash(_) => (0x13, From::Player),
            Message::KeepAlive => (0x14, From::Both),
            Message::Quit => (0x20, From::Player),
            Message::Dropped(_) => (0x21, From::Relay),
            Message::Result(_) => (0x22, From::Player),
            Message::Closed(_) => (0x23, From::Relay),
        }
    }

    /// Control messages are numbered, and each is repeated until the other
    /// side has received it. The others make up for a lost one by themselves.
    pub fn is_control(&self) -> bool {
        !matches!(
            self,
            Message::Input(_)
                | Message::PeerInput(_)
                | Message::Frames(_)
                | Message::StateHash(_)
                | Message::KeepAlive
        )
    }

    /// The limits of every field, the same for writing and reading.
    fn check(&self) -> Result<(), Error> {
        match self {
            Message::Hello(m) => m.check(),
            Message::PlayerData(m) => m.check(),
            Message::Race(m) => m.check(),
            Message::Input(m) => m.check(),
            Message::PeerInput(m) => {
                limit(m.slot < MAX_PLAYERS, "slot")?;
                m.input.check()
            }
            Message::Frames(m) => m.check(),
            Message::StateHash(m) => m.check(),
            Message::Dropped(m) => {
                limit(m.slot < MAX_PLAYERS, "slot")?;
                limit(m.tick <= MAX_TICK, "tick")
            }
            Message::Result(m) => m.check(),
            Message::Refuse(_)
            | Message::Ready(_)
            | Message::Start(_)
            | Message::KeepAlive
            | Message::Quit
            | Message::Closed(_) => Ok(()),
        }
    }

    fn write(&self, out: &mut Vec<u8>) {
        match self {
            Message::Hello(m) => m.write(out),
            Message::Refuse(m) => out.push(*m as u8),
            Message::PlayerData(m) => {
                out.extend_from_slice(&[m.slot, m.piece]);
                out.extend_from_slice(&m.bytes);
            }
            Message::Race(m) => m.write(out),
            Message::Ready(m) => {
                out.extend_from_slice(&m.race.to_le_bytes());
                out.extend_from_slice(&m.opening.to_le_bytes());
            }
            Message::Start(m) => out.extend_from_slice(&m.at.to_le_bytes()),
            Message::Input(m) => m.write(out),
            Message::PeerInput(m) => {
                out.push(m.slot);
                m.input.write(out);
            }
            Message::Frames(m) => m.write(out),
            Message::StateHash(m) => m.write(out),
            Message::Dropped(m) => {
                out.push(m.slot);
                out.extend_from_slice(&m.tick.to_le_bytes());
                out.push(m.reason as u8);
            }
            Message::Result(m) => m.write(out),
            Message::Closed(m) => m.write(out),
            Message::KeepAlive | Message::Quit => {}
        }
    }

    fn read(kind: u8, r: &mut Reader) -> Result<Message, Error> {
        Ok(match kind {
            0x01 => Message::Hello(Hello::read(r)?),
            0x02 => Message::Refuse(Mismatch::from_number(r.u8()?)?),
            0x03 => Message::PlayerData(PlayerData {
                slot: r.u8()?,
                piece: r.u8()?,
                bytes: r.bytes(r.0.len())?.to_vec(),
            }),
            0x04 => Message::Race(Race::read(r)?),
            0x05 => Message::Ready(Ready {
                race: r.u64()?,
                opening: r.u64()?,
            }),
            0x06 => Message::Start(Start { at: r.u32()? }),
            0x10 => Message::Input(Input::read(r)?),
            0x11 => Message::PeerInput(PeerInput {
                slot: r.u8()?,
                input: Input::read(r)?,
            }),
            0x12 => Message::Frames(Frames::read(r)?),
            0x13 => Message::StateHash(StateHash::read(r)?),
            0x14 => Message::KeepAlive,
            0x20 => Message::Quit,
            0x21 => Message::Dropped(Dropped {
                slot: r.u8()?,
                tick: r.u32()?,
                reason: {
                    use Departure::*;
                    choice(r.u8()?, &[Quit, Silent, BadPackets], |d| d as u8, "reason")?
                },
            }),
            0x22 => Message::Result(RaceResult::read(r)?),
            0x23 => Message::Closed(Verdict::read(r)?),
            k => return Err(Error::Kind(k)),
        })
    }
}

impl Packet {
    pub(crate) fn check(&self) -> Result<(), Error> {
        let allowed = match self.message.kind().1 {
            From::Player => self.sender < MAX_PLAYERS,
            From::Relay => self.sender == RELAY,
            From::Both => self.sender < MAX_PLAYERS || self.sender == RELAY,
        };
        if !allowed {
            return Err(Error::Sender(self.sender));
        }
        limit(
            self.message.is_control() == (self.number != 0),
            "control number",
        )?;
        limit(self.need_tick <= MAX_TICK, "needed tick")?;
        limit(self.echo.is_none_or(|e| e.held != NOTHING_HELD), "held")?;
        self.message.check()
    }

    /// The packet's bytes; an error when a field is outside its limits, or
    /// when its samples are more than fit.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        self.check()?;
        let echo = self.echo.unwrap_or(Echo {
            sent: 0,
            held: NOTHING_HELD,
        });
        let mut out = Vec::with_capacity(MAX_PACKET);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.push(self.message.kind().0);
        out.push(self.sender);
        out.extend_from_slice(&self.race);
        out.extend_from_slice(&[self.number, self.received]);
        for v in [self.need_tick, self.sent, echo.sent, echo.held] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        self.message.write(&mut out);
        (out.len() <= MAX_PACKET)
            .then_some(out)
            .ok_or(Error::Length)
    }

    /// The packet in `bytes`, which must be exactly one.
    pub fn decode(bytes: &[u8]) -> Result<Packet, Error> {
        let mut r = Reader(bytes);
        if bytes.len() > MAX_PACKET {
            return Err(Error::Length);
        }
        if &r.array()? != MAGIC {
            return Err(Error::Magic);
        }
        let version = r.u16()?;
        if version != VERSION {
            return Err(Error::Version(version));
        }
        let (kind, sender, race) = (r.u8()?, r.u8()?, r.array()?);
        let (number, received) = (r.u8()?, r.u8()?);
        let (need_tick, sent) = (r.u32()?, r.u32()?);
        let echo = match (r.u32()?, r.u32()?) {
            (0, NOTHING_HELD) => None,
            (sent, held) => Some(Echo { sent, held }),
        };
        let message = Message::read(kind, &mut r)?;
        r.end()?;
        let packet = Packet {
            race,
            sender,
            number,
            received,
            need_tick,
            sent,
            echo,
            message,
        };
        packet.check()?;
        Ok(packet)
    }
}
