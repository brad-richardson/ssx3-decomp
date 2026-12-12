//! What the two ends of a race, [`Player`](crate::Player) and
//! [`Relay`](crate::Relay), share: the times they go by, what they refuse,
//! and the delivery of control messages.
//!
//! Neither does any I/O or reads a clock. The caller hands over each packet
//! received and the time, and sends what `poll` gives it. Times count from
//! anywhere, the same for every call. Limits are looked at in `poll`: what
//! comes in at the very moment one passes still counts.

use crate::wire::Error;
use crate::{Delivery, Dropped, Echo, Message, Outcome, Packet, Race, RaceResult, Start};
use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

/// A control message is sent again this often until it is acknowledged.
pub const CONTROL_REPEAT: Duration = Duration::from_millis(100);
/// Unacknowledged input is sent again this often when there is none newer.
/// It is also the longest an acknowledgement of input waits for a packet
/// that goes out anyway.
pub const INPUT_REPEAT: Duration = Duration::from_millis(25);
/// A side that has nothing to send sends [`Message::KeepAlive`] this often.
pub const KEEP_ALIVE: Duration = Duration::from_millis(250);
/// A link on which nothing was heard for this long, or a control message
/// wasn't acknowledged, is lost.
pub const LINK_LIMIT: Duration = Duration::from_secs(10);
/// Every player's `Hello` and data has to be there this long after the
/// relay opened.
pub const JOIN_LIMIT: Duration = Duration::from_secs(15);
/// Every player has to be ready this long after the relay sent the race.
pub const LOAD_LIMIT: Duration = Duration::from_secs(60);
/// From the last player's `Ready` to tick 0.
pub const START_WAIT: Duration = Duration::from_secs(2);
/// The player whose input is furthest behind is out when none of it came for
/// this long.
pub const SILENCE_LIMIT: Duration = Duration::from_secs(2);
/// The most input that can be under way: no side keeps more that the other
/// hasn't acknowledged, and a player takes no more ahead of the tick it is at.
/// Whoever is further behind is out, whatever else still comes from it.
pub const WINDOW: Duration = Duration::from_secs(4);
/// How far ahead of the race's clock a player's input may reach.
pub const INPUT_AHEAD: Duration = Duration::from_secs(1);
/// Every report has to be there this long after the first one, or after the
/// race ended because a player left.
pub const REPORT_LIMIT: Duration = Duration::from_secs(10);

/// A packet that breaks the protocol. It changes nothing at all: what it
/// acknowledges isn't looked at, and its control message's number is still
/// free. Loss, repeats and reordering never look like this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Violation {
    /// Another race's, or from a slot that is not the sender's.
    Address,
    /// A control message's number was skipped, or used for another message.
    Number,
    /// It acknowledges what was never sent.
    Acknowledgement,
    /// The message has no place in this state.
    Phase,
    /// It contradicts what was accepted before.
    Conflict,
    /// Its first tick is inside a sample.
    Unaligned,
    /// Input further ahead than the race can be.
    TooFarAhead,
    /// Samples of another pad than the race's.
    Channels,
    /// A report that this race can't have.
    Report,
    /// A field outside its limits. Decoding lets none of these through.
    Limits(Error),
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Violation::Address => "another race or sender",
            Violation::Number => "control message out of order",
            Violation::Acknowledgement => "acknowledges what was not sent",
            Violation::Phase => "message out of place",
            Violation::Conflict => "contradicts an earlier message",
            Violation::Unaligned => "input starts inside a sample",
            Violation::TooFarAhead => "input too far ahead",
            Violation::Channels => "samples of another pad",
            Violation::Report => "not a result of this race",
            Violation::Limits(e) => return e.fmt(f),
        })
    }
}

impl std::error::Error for Violation {}

/// A clock's time as packets carry it.
pub(crate) fn micros(t: Duration) -> u32 {
    t.as_micros() as u32
}

/// [`WINDOW`] in ticks.
pub(crate) fn window(tick_rate: u16) -> u32 {
    ticks_in(WINDOW, tick_rate)
}

/// The ticks that begin within `t` of tick 0.
pub(crate) fn ticks_in(t: Duration, tick_rate: u16) -> u32 {
    let ticks = t.as_micros() * u128::from(tick_rate) / 1_000_000;
    u32::try_from(ticks).unwrap_or(u32::MAX)
}

impl Start {
    /// When tick 0 runs on this side's clock, from the packet `p` that came
    /// at `now`. The way here is taken as half the round trip, rounded down,
    /// and as 0 when the packet has no echo that makes sense.
    pub(crate) fn here(self, p: &Packet, now: Duration) -> Duration {
        let left = self.at.wrapping_sub(p.sent) as i32;
        let way = p.echo.and_then(|e| e.round_trip(micros(now))).unwrap_or(0) / 2;
        let wait = i64::from(left) - i64::from(way);
        let by = Duration::from_micros(wait.unsigned_abs());
        if wait >= 0 {
            now + by
        } else {
            now.saturating_sub(by)
        }
    }
}

impl RaceResult {
    /// Whether this race can have ended like this, with these players gone, in
    /// the order they went.
    pub(crate) fn fits(&self, race: &Race, gone: &[Dropped]) -> bool {
        let ticks = self.state.ticks;
        // Forwarded input ends for everyone where the first player left. Of
        // several it is the one the relay named first, so that it doesn't
        // matter who has heard of the others yet.
        let last = match race.event.delivery {
            Delivery::Forwarded => gone.iter().min_by_key(|d| d.tick),
            Delivery::Framed => None,
        };
        if self.standings.len() != race.riders() || last.is_some_and(|d| ticks > d.tick) {
            return false;
        }
        let ended_by = last.filter(|d| d.tick == ticks);
        self.standings.iter().enumerate().all(|(slot, s)| {
            let is_this = |d: &&Dropped| usize::from(d.slot) == slot;
            match s.outcome {
                // Before the first tick nobody can have done either.
                Outcome::Finished | Outcome::DidNotFinish => ticks > 0,
                // Only a player still has to end its race before all do.
                Outcome::Riding if slot < race.humans.len() => {
                    ended_by.is_some_and(|d| !is_this(&d))
                }
                Outcome::Riding => true,
                Outcome::Quit | Outcome::Dropped => {
                    let left = match race.event.delivery {
                        Delivery::Forwarded => ended_by.filter(is_this),
                        Delivery::Framed => gone.iter().find(is_this).filter(|d| d.tick <= ticks),
                    };
                    left.is_some_and(|d| d.reason.outcome() == s.outcome)
                }
            }
        })
    }
}

/// One end of the link between a player and the relay. It numbers this
/// side's control messages, sends one at a time until it is acknowledged,
/// and lets each of the other side's through once, in order.
pub(crate) struct Link {
    pub race: [u8; 16],
    sender: u8,
    /// Not acknowledged yet; the first is the one being sent.
    waiting: VecDeque<Message>,
    /// The number of the first one waiting, or of the next one to come.
    number: u8,
    /// When the first one waiting became the first, and was last sent.
    since: Duration,
    tried: Option<Duration>,
    /// The other side's last control message, and its number.
    last: Option<Message>,
    received: u8,
    heard: Duration,
    /// The `sent` of the latest packet, which came at `heard`.
    echo: Option<u32>,
    /// When an acknowledgement has to go out, alone if need be.
    answer_by: Option<Duration>,
    /// When anything was last sent.
    spoke: Duration,
}

impl Link {
    pub fn new(race: [u8; 16], sender: u8, now: Duration) -> Link {
        Link {
            race,
            sender,
            waiting: VecDeque::new(),
            number: 1,
            since: now,
            tried: None,
            last: None,
            received: 0,
            heard: now,
            echo: None,
            answer_by: None,
            spoke: now,
        }
    }

    pub fn send(&mut self, control: Message, now: Duration) {
        if self.waiting.is_empty() {
            self.since = now;
        }
        self.waiting.push_back(control);
    }

    /// Look at the fields around a packet's message. `true` when the message
    /// is to be acted on: it is not one that was before. Nothing changes
    /// until [`Link::accept`].
    pub fn check(&self, p: &Packet) -> Result<bool, Violation> {
        p.check().map_err(Violation::Limits)?;
        if p.race != self.race {
            return Err(Violation::Address);
        }
        let first_sent = self.tried.is_some();
        if p.received > self.number || p.received == self.number && !first_sent {
            return Err(Violation::Acknowledgement);
        }
        match p.number.checked_sub(self.received) {
            _ if p.number == 0 => Ok(true),
            Some(0) if self.last.as_ref() == Some(&p.message) => Ok(false),
            Some(1) => Ok(true),
            Some(_) => Err(Violation::Number),
            // Overtaken by a later one, which came only after this one had.
            None => Ok(false),
        }
    }

    /// Whether the other side has all control messages so far, with `p`.
    pub fn is_settled_by(&self, p: &Packet) -> bool {
        let acknowledged = usize::from(p.received == self.number);
        self.waiting.len() <= acknowledged
    }

    /// Take in those fields of a packet that was fine as a whole.
    pub fn accept(&mut self, p: &Packet, now: Duration) {
        if p.received == self.number {
            self.waiting.pop_front();
            // No race needs more than 23 of the 255 there are.
            self.number = self.number.saturating_add(1);
            (self.since, self.tried) = (now, None);
        }
        (self.heard, self.echo) = (now, Some(p.sent));
        if p.number != 0 {
            self.answer_by = Some(now);
            if p.number > self.received {
                self.last = Some(p.message.clone());
                self.received = p.number;
            }
        } else if matches!(p.message, Message::Input(_)) {
            self.answer_by.get_or_insert(now + INPUT_REPEAT);
        }
    }

    /// The packet around `message`, which is sent now.
    pub fn packet(&mut self, message: Message, need_tick: u32, now: Duration) -> Packet {
        (self.spoke, self.answer_by) = (now, None);
        Packet {
            race: self.race,
            sender: self.sender,
            number: if message.is_control() { self.number } else { 0 },
            received: self.received,
            need_tick,
            sent: micros(now),
            echo: self.echo.map(|sent| Echo {
                sent,
                held: micros(now - self.heard),
            }),
            message,
        }
    }

    /// The control message that is due.
    pub fn control(&mut self, need_tick: u32, now: Duration) -> Option<Packet> {
        if self.tried.is_some_and(|t| now - t < CONTROL_REPEAT) {
            return None;
        }
        let message = self.waiting.front()?.clone();
        self.tried = Some(now);
        Some(self.packet(message, need_tick, now))
    }

    /// A packet without a message, when it is time for one.
    pub fn keep_alive(&mut self, need_tick: u32, now: Duration) -> Option<Packet> {
        let due = self.owes_answer(now) || now - self.spoke >= KEEP_ALIVE;
        due.then(|| self.packet(Message::KeepAlive, need_tick, now))
    }

    pub fn owes_answer(&self, now: Duration) -> bool {
        self.answer_by.is_some_and(|by| by <= now)
    }

    /// Everything sent was received.
    pub fn is_idle(&self) -> bool {
        self.waiting.is_empty()
    }

    pub fn is_lost(&self, now: Duration) -> bool {
        now - self.heard >= LINK_LIMIT || !self.is_idle() && now - self.since >= LINK_LIMIT
    }
}
