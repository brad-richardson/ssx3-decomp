//! The relay's end of a race, for all of its players.

use crate::race::check_personas;
use crate::session::{
    micros, ticks_in, window, Link, Violation, INPUT_AHEAD, INPUT_REPEAT, JOIN_LIMIT, LOAD_LIMIT,
    REPORT_LIMIT, SILENCE_LIMIT, START_WAIT,
};
use crate::wire::Error;
use crate::{
    Delivery, Departure, Dropped, Event, Hello, Human, Input, Loadout, Message, Mismatch, Packet,
    PeerInput, PlayerData, Race, RaceResult, Sample, Start, StateHash, Track, Verdict, HASH_EVERY,
    MAX_PLAYERS, PLAYER_DATA_BYTES, RELAY,
};
use std::collections::BTreeMap;
use std::time::Duration;

/// Where a [`Relay`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayPhase {
    /// It waits for every player's `Hello` and data.
    Joining,
    /// The race is described; it waits for every player's `Ready`.
    Loading,
    /// The start is decided, or the race runs.
    Racing,
    /// The race is over for someone; it waits for the reports.
    Reporting,
    Closed(Verdict),
}

/// The hashes kept to compare others with, the latest ones: 32 s of them at
/// 120 Hz. An older one isn't compared.
const HASHES_KEPT: usize = 64;

/// One player, as the relay has it.
struct Seat {
    persona: u64,
    link: Link,
    hello: Option<Hello>,
    /// Its data, as far as it is here.
    block: Vec<u8>,
    opening: Option<u64>,
    track: Track<Sample>,
    /// When its input last got further.
    moved: Duration,
    /// The next tick of the others' input it needs.
    needs: u32,
    /// By slot, the end of the others' input that was sent to it at all.
    emitted: [u32; MAX_PLAYERS as usize],
    /// The ticks of the others' input there were, added up, when it was last
    /// sent some, and when that was.
    fed: (u32, Duration),
    gone: Option<Dropped>,
    result: Option<RaceResult>,
}

impl Seat {
    fn has_joined(&self) -> bool {
        match self.hello.as_ref().map(|h| h.pick.loadout) {
            None => false,
            Some(Loadout::Preset(_)) => true,
            Some(Loadout::Block(_)) => self.block.len() == PLAYER_DATA_BYTES,
        }
    }

    /// Its pick is for this race, and its data is what the pick says.
    fn pick_is_whole(&self) -> bool {
        match (&self.hello, self.block.as_slice().try_into()) {
            (Some(hello), Ok(block)) => hello.pick.loadout == Loadout::of_block(block),
            _ => true,
        }
    }
}

/// The relay between the players of one race. It forwards their input
/// ([`Delivery::Forwarded`]), decides the start and who is out, and compares
/// what they report; it runs no game.
pub struct Relay {
    event: Event,
    seats: Vec<Seat>,
    race: Option<Race>,
    phase: RelayPhase,
    /// When the phase's limit began to count.
    since: Duration,
    start: Duration,
    gone: Vec<Dropped>,
    hashes: BTreeMap<u32, u64>,
    differs: bool,
}

impl Relay {
    /// The relay of `race` with a player of the lobby in each slot. Another
    /// delivery than the one it does, and an event outside the limits, is an
    /// error.
    pub fn new(
        race: [u8; 16],
        event: Event,
        personas: &[u64],
        now: Duration,
    ) -> Result<Relay, Error> {
        if event.delivery != Delivery::Forwarded {
            return Err(Error::Value("delivery"));
        }
        check_personas(personas)?;
        event.check(personas.len())?;
        let track = Track::new(event.ticks_per_sample)?;
        let seat = |persona: &u64| Seat {
            persona: *persona,
            link: Link::new(race, RELAY, now),
            hello: None,
            block: Vec::new(),
            opening: None,
            track: track.clone(),
            moved: now,
            needs: 0,
            emitted: Default::default(),
            fed: (0, now),
            gone: None,
            result: None,
        };
        Ok(Relay {
            seats: personas.iter().map(seat).collect(),
            event,
            race: None,
            phase: RelayPhase::Joining,
            since: now,
            start: now,
            gone: Vec::new(),
            hashes: BTreeMap::new(),
            differs: false,
        })
    }

    pub fn phase(&self) -> RelayPhase {
        self.phase
    }

    /// The race, once it is described.
    pub fn race(&self) -> Option<&Race> {
        self.race.as_ref()
    }

    /// The report of the player in `slot`, which never changes.
    pub fn result(&self, slot: u8) -> Option<&RaceResult> {
        self.seats.get(usize::from(slot))?.result.as_ref()
    }

    /// The players that are out, in the order they went.
    pub fn gone(&self) -> &[Dropped] {
        &self.gone
    }

    /// The race is closed and every player knows, or can't be reached.
    pub fn is_done(&self, now: Duration) -> bool {
        let told = |s: &Seat| s.link.is_idle() || s.link.is_lost(now);
        matches!(self.phase, RelayPhase::Closed(_)) && self.seats.iter().all(told)
    }

    /// Take in a packet that came from the player in `slot`. A caller that
    /// keeps getting violations from a player takes it out with
    /// [`Relay::remove`].
    pub fn receive(&mut self, slot: u8, p: &Packet, now: Duration) -> Result<(), Violation> {
        if p.sender != slot {
            return Err(Violation::Address);
        }
        let i = usize::from(slot);
        let seat = self.seats.get(i).ok_or(Violation::Address)?;
        let new = seat.link.check(p)?;
        let ticks = u32::from(self.event.ticks_per_sample);
        if p.need_tick > self.delivered(i) || !p.need_tick.is_multiple_of(ticks) {
            return Err(Violation::Acknowledgement);
        }
        let closed = matches!(self.phase, RelayPhase::Closed(_));
        if new && !closed && seat.gone.is_none() {
            self.act(i, p, now)?;
        }
        let seat = &mut self.seats[i];
        seat.link.accept(p, now);
        seat.needs = seat.needs.max(p.need_tick);
        self.forget_acknowledged();
        Ok(())
    }

    /// Do what a message says. When it can't be, nothing has changed.
    fn act(&mut self, i: usize, p: &Packet, now: Duration) -> Result<(), Violation> {
        match &p.message {
            Message::KeepAlive => Ok(()),
            Message::Hello(hello) => self.joined(i, hello, now),
            Message::PlayerData(piece) => self.piece(i, piece, now),
            Message::Refuse(why) => match self.phase {
                RelayPhase::Loading => {
                    self.close(Verdict::Refused(*why), now);
                    Ok(())
                }
                _ => Err(Violation::Phase),
            },
            Message::Ready(ready) => {
                let race = self.race.as_ref().map(|r| r.digest(&p.race));
                if self.phase != RelayPhase::Loading || self.seats[i].opening.is_some() {
                    return Err(Violation::Phase);
                }
                // It can't have loaded what it doesn't have.
                if !self.seats[i].link.is_settled_by(p) {
                    return Err(Violation::Acknowledgement);
                }
                if race != Some(ready.race) {
                    return Err(Violation::Conflict);
                }
                self.seats[i].opening = Some(ready.opening);
                self.start_when_ready(now);
                Ok(())
            }
            Message::Quit => {
                self.remove(p.sender, Departure::Quit, now);
                Ok(())
            }
            Message::Input(input) => self.input(i, input, now),
            Message::StateHash(hash) => self.hash(i, *hash),
            Message::Result(result) => self.report(i, result, now),
            _ => Err(Violation::Phase),
        }
    }

    /// Take the player in `slot` out. Before the start this ends the race;
    /// after its report it changes nothing.
    pub fn remove(&mut self, slot: u8, reason: Departure, now: Duration) {
        let i = usize::from(slot);
        if i >= self.seats.len() {
            return;
        }
        match self.phase {
            RelayPhase::Joining | RelayPhase::Loading => {
                let left = reason == Departure::Quit;
                self.close(if left { Verdict::Left } else { Verdict::Silent }, now);
            }
            RelayPhase::Racing | RelayPhase::Reporting => {
                if self.seats[i].gone.is_some() || self.seats[i].result.is_some() {
                    return;
                }
                let tick = self.seats[i].track.next();
                let gone = Dropped { slot, tick, reason };
                self.seats[i].gone = Some(gone);
                self.gone.push(gone);
                for seat in &mut self.seats {
                    if seat.gone.is_none_or(|g| g == gone) {
                        seat.link.send(Message::Dropped(gone), now);
                    }
                }
                self.wait_for_reports(now);
                self.close_when_reported(now, false);
            }
            RelayPhase::Closed(_) => {}
        }
    }

    fn joined(&mut self, i: usize, hello: &Hello, now: Duration) -> Result<(), Violation> {
        if self.seats[i].hello.is_some() {
            return Err(Violation::Phase);
        }
        self.seats[i].hello = Some(hello.clone());
        self.describe_when_joined(now);
        Ok(())
    }

    fn piece(&mut self, i: usize, p: &PlayerData, now: Duration) -> Result<(), Violation> {
        let seat = &mut self.seats[i];
        let loadout = seat.hello.as_ref().map(|h| h.pick.loadout);
        if !matches!(loadout, Some(Loadout::Block(_))) || seat.has_joined() {
            return Err(Violation::Phase);
        }
        if usize::from(p.slot) != i {
            return Err(Violation::Address);
        }
        if seat.block.len() != usize::from(p.piece) * PlayerData::PIECE {
            return Err(Violation::Conflict);
        }
        seat.block.extend_from_slice(&p.bytes);
        self.describe_when_joined(now);
        Ok(())
    }

    /// With every player there, describe the race, or close it when they
    /// can't play each other.
    fn describe_when_joined(&mut self, now: Duration) {
        if !self.seats.iter().all(Seat::has_joined) {
            return;
        }
        let hellos: Vec<&Hello> = self.seats.iter().filter_map(|s| s.hello.as_ref()).collect();
        let identity = hellos[0].identity.clone();
        let different = hellos
            .iter()
            .find_map(|h| h.identity.check(&identity).err());
        let human = |(seat, hello): (&Seat, &&Hello)| Human {
            persona: seat.persona,
            pick: hello.pick,
        };
        let race = Race {
            identity,
            event: self.event.clone(),
            humans: self.seats.iter().zip(&hellos).map(human).collect(),
        };
        let why = if different.is_some() {
            different
        } else if !self.seats.iter().all(Seat::pick_is_whole) {
            Some(Mismatch::PlayerData)
        } else {
            race.check().is_err().then_some(Mismatch::Pick)
        };
        if let Some(why) = why {
            return self.close(Verdict::Refused(why), now);
        }
        let blocks: Vec<_> = (0..)
            .zip(&self.seats)
            .flat_map(|(slot, s)| pieces(slot, s))
            .collect();
        for (slot, seat) in (0..).zip(&mut self.seats) {
            seat.link.send(Message::Race(race.clone()), now);
            for piece in blocks.iter().filter(|p| p.slot != slot) {
                seat.link.send(Message::PlayerData(piece.clone()), now);
            }
        }
        self.race = Some(race);
        (self.phase, self.since) = (RelayPhase::Loading, now);
    }

    fn start_when_ready(&mut self, now: Duration) {
        let Some(first) = self.seats[0].opening else {
            return;
        };
        if self.seats.iter().any(|s| s.opening.is_none()) {
            return;
        }
        if self.seats.iter().any(|s| s.opening != Some(first)) {
            return self.close(Verdict::Refused(Mismatch::Opening), now);
        }
        self.compare(StateHash {
            ticks: 0,
            hash: first,
        });
        self.start = now + START_WAIT;
        let at = micros(self.start);
        for seat in &mut self.seats {
            seat.link.send(Message::Start(Start { at }), now);
            seat.moved = self.start;
        }
        self.phase = RelayPhase::Racing;
    }

    fn input(&mut self, i: usize, input: &Input, now: Duration) -> Result<(), Violation> {
        if !matches!(self.phase, RelayPhase::Racing | RelayPhase::Reporting) {
            return Err(Violation::Phase);
        }
        if (input.samples.iter()).any(|s| s.channels() != self.event.channels) {
            return Err(Violation::Channels);
        }
        let run = now.saturating_sub(self.start) + INPUT_AHEAD;
        let limit = ticks_in(run, self.event.tick_rate);
        let seat = &mut self.seats[i];
        if seat.track.accept(input.first_tick, &input.samples, limit)? {
            seat.moved = now.max(self.start);
        }
        Ok(())
    }

    /// The tick up to which the player in seat `i` was sent everyone else's
    /// input: it can acknowledge that much, and can have run that far. Its own
    /// may be still on its way here.
    fn delivered(&self, i: usize) -> u32 {
        let others = (0..self.seats.len()).filter(|other| *other != i);
        let emitted = others.map(|other| self.seats[i].emitted[other]);
        emitted.min().unwrap_or(0)
    }

    /// The tick up to which there is everyone else's input for seat `i`.
    fn there_for(&self, i: usize) -> u32 {
        let others = (self.seats.iter().enumerate()).filter(|(other, _)| *other != i);
        others.map(|(_, s)| s.track.next()).min().unwrap_or(0)
    }

    fn hash(&mut self, i: usize, hash: StateHash) -> Result<(), Violation> {
        if !matches!(self.phase, RelayPhase::Racing | RelayPhase::Reporting) {
            return Err(Violation::Phase);
        }
        if hash.ticks > self.delivered(i) || !hash.ticks.is_multiple_of(HASH_EVERY) {
            return Err(Violation::TooFarAhead);
        }
        self.compare(hash);
        Ok(())
    }

    /// Hold a hash against every other there is for the same tick: of the
    /// loaded race, on the way, or of a report.
    fn compare(&mut self, state: StateHash) {
        let known = *self.hashes.entry(state.ticks).or_insert(state.hash);
        self.differs |= known != state.hash;
        if self.hashes.len() > HASHES_KEPT {
            self.hashes.pop_first();
        }
    }

    fn report(&mut self, i: usize, result: &RaceResult, now: Duration) -> Result<(), Violation> {
        let (Some(race), RelayPhase::Racing | RelayPhase::Reporting) = (&self.race, self.phase)
        else {
            return Err(Violation::Phase);
        };
        match &self.seats[i].result {
            Some(known) if known == result => return Ok(()),
            Some(_) => return Err(Violation::Conflict),
            None => {}
        }
        if result.state.ticks > self.delivered(i) || !result.fits(race, &self.gone) {
            return Err(Violation::Report);
        }
        self.compare(result.state);
        self.seats[i].result = Some(result.clone());
        self.wait_for_reports(now);
        self.close_when_reported(now, false);
        Ok(())
    }

    fn wait_for_reports(&mut self, now: Duration) {
        if self.phase == RelayPhase::Racing {
            (self.phase, self.since) = (RelayPhase::Reporting, now);
        }
    }

    /// With every report there that can still come, or `late` without them,
    /// say what they are worth.
    fn close_when_reported(&mut self, now: Duration, late: bool) {
        let missing = |s: &Seat| s.gone.is_none() && s.result.is_none();
        if !late && self.seats.iter().any(missing) {
            return;
        }
        let results: Vec<&RaceResult> = self
            .seats
            .iter()
            .filter_map(|s| s.result.as_ref())
            .collect();
        let verdict = if self.differs || results.windows(2).any(|r| r[0] != r[1]) {
            Verdict::Disputed
        } else if results.is_empty() {
            Verdict::NoResult
        } else if results.len() < self.seats.len() {
            Verdict::Unconfirmed
        } else {
            Verdict::Agreed
        };
        self.close(verdict, now);
    }

    fn close(&mut self, verdict: Verdict, now: Duration) {
        self.phase = RelayPhase::Closed(verdict);
        for seat in self.seats.iter_mut().filter(|s| s.gone.is_none()) {
            seat.link.send(Message::Closed(verdict), now);
        }
    }

    fn forget_acknowledged(&mut self) {
        for i in 0..self.seats.len() {
            let others = self.seats.iter().enumerate();
            let others = others.filter(|(other, s)| *other != i && s.gone.is_none());
            if let Some(needs) = others.map(|(_, s)| s.needs).min() {
                self.seats[i].track.forget(needs);
            }
        }
    }

    /// Act on the limits that have passed.
    fn check_limits(&mut self, now: Duration) {
        for slot in 0..self.seats.len() {
            let seat = &self.seats[slot];
            if seat.gone.is_none() && seat.link.is_lost(now) {
                self.remove(slot as u8, Departure::Silent, now);
            }
        }
        let waited = now - self.since;
        match self.phase {
            RelayPhase::Joining if waited >= JOIN_LIMIT => self.close(Verdict::Silent, now),
            RelayPhase::Loading if waited >= LOAD_LIMIT => self.close(Verdict::Silent, now),
            RelayPhase::Reporting if waited >= REPORT_LIMIT => self.close_when_reported(now, true),
            RelayPhase::Racing => {
                let most = window(self.event.tick_rate);
                for slot in 0..self.seats.len() {
                    if self.there_for(slot) - self.seats[slot].needs > most {
                        self.remove(slot as u8, Departure::Silent, now);
                    }
                }
                let behind = self.seats.iter().map(|s| s.track.next()).min();
                for slot in 0..self.seats.len() {
                    let seat = &self.seats[slot];
                    let silent = now.saturating_sub(seat.moved) >= SILENCE_LIMIT;
                    if Some(seat.track.next()) == behind && silent {
                        self.remove(slot as u8, Departure::Silent, now);
                    }
                }
            }
            _ => {}
        }
    }

    /// What is to be sent now, and to which slot. Call it at least every few
    /// milliseconds, and right after [`Relay::receive`].
    pub fn poll(&mut self, now: Duration) -> Vec<(u8, Packet)> {
        self.check_limits(now);
        let mut out = Vec::new();
        for i in 0..self.seats.len() {
            let inputs = self.due_inputs(i, now);
            let closed = matches!(self.phase, RelayPhase::Closed(_));
            let seat = &mut self.seats[i];
            let need = seat.track.next();
            let mut packets = Vec::from_iter(seat.link.control(need, now));
            for input in inputs {
                let message = Message::PeerInput(input);
                packets.push(seat.link.packet(message, need, now));
            }
            let quiet = closed || seat.gone.is_some();
            if !quiet || seat.link.owes_answer(now) {
                packets.extend(seat.link.keep_alive(need, now));
            }
            out.extend(packets.into_iter().map(|p| (i as u8, p)));
        }
        out
    }

    /// The others' input that the player in seat `i` is to be sent now: what
    /// it hasn't acknowledged, when some of it is new or it is time again.
    fn due_inputs(&mut self, i: usize, now: Duration) -> Vec<PeerInput> {
        let seat = &self.seats[i];
        let running = matches!(self.phase, RelayPhase::Racing | RelayPhase::Reporting);
        if !running || seat.gone.is_some() {
            return Vec::new();
        }
        let others = || {
            (0..)
                .zip(&self.seats)
                .filter(|(slot, _)| *slot as usize != i)
        };
        let there: u32 = others().map(|(_, s)| s.track.next()).sum();
        let (fed, at) = seat.fed;
        if there == fed && now - at < INPUT_REPEAT {
            return Vec::new();
        }
        let wanted = others().filter(|(_, s)| s.track.next() > seat.needs);
        let inputs: Vec<PeerInput> = wanted
            .map(|(slot, s)| PeerInput::of(slot, &s.track, seat.needs))
            .collect();
        let seat = &mut self.seats[i];
        seat.fed = (there, now);
        for PeerInput { slot, input } in &inputs {
            let ticks = input.samples.len() as u32 * u32::from(self.event.ticks_per_sample);
            let emitted = &mut seat.emitted[usize::from(*slot)];
            *emitted = (*emitted).max(input.first_tick + ticks);
        }
        inputs
    }
}

/// The pieces of a seat's data; none when its pick is a preset.
fn pieces(slot: u8, seat: &Seat) -> Vec<PlayerData> {
    let block = seat.block.as_slice().try_into();
    block.map_or(Vec::new(), |b| PlayerData::split(slot, b))
}
