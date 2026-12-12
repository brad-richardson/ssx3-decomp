//! A player's end of a race.

use crate::session::{ticks_in, Link, Violation, INPUT_REPEAT, SILENCE_LIMIT};
use crate::{
    Delivery, Departure, Dropped, Frame, Hello, Input, Loadout, Message, Mismatch, Packet,
    PlayerData, Race, RaceResult, Ready, Sample, StateHash, Track, Verdict, MAX_PLAYERS,
    PLAYER_DATA_BYTES, RELAY,
};
use std::time::Duration;

/// Where a [`Player`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerPhase {
    /// Its `Hello` is sent; the relay waits for the other players'.
    Joining,
    /// The race is here: check that the game has all of it, take
    /// [`Player::block`] of the others, load, then say [`Player::loaded`].
    Loading,
    /// Loaded. The relay waits for the other players.
    Ready,
    /// The start is known: run a tick for each [`Player::next_inputs`].
    Racing,
    /// The race ended here and the report is sent.
    Reporting,
    /// It said that it leaves.
    Leaving,
    /// Over. Go on with [`Player::receive`] and [`Player::poll`] for a second
    /// or two, so that the relay learns that its last message came.
    Closed(End),
}

/// How a race ended for a player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// For everyone who was still in it.
    Closed(Verdict),
    /// The player itself was out of it.
    Out(Departure),
    /// The relay can't be reached.
    LinkLost,
}

/// Everyone's samples for one tick, by slot.
pub type Inputs = [Option<Sample>; MAX_PLAYERS as usize];

pub struct Player {
    slot: u8,
    hello: Hello,
    link: Link,
    phase: PlayerPhase,
    race: Option<Race>,
    /// The other players' data, as far as it is here.
    blocks: [Vec<u8>; MAX_PLAYERS as usize],
    start: Option<Duration>,
    /// The next tick to run.
    tick: u32,
    /// By slot, this player's own among them.
    tracks: [Track<Sample>; MAX_PLAYERS as usize],
    frames: Track<Frame>,
    lead: Option<i32>,
    /// The next tick of its own input the relay needs.
    relay_needs: u32,
    /// The end of the input sent last, and when.
    input_sent: (u32, Duration),
    hash: Option<StateHash>,
    gone: Vec<Dropped>,
}

impl Player {
    /// The player in `slot` of `race`, which the lobby named. `block` is its
    /// data when the pick's loadout is one.
    pub fn new(
        race: [u8; 16],
        slot: u8,
        hello: Hello,
        block: Option<&[u8; PLAYER_DATA_BYTES]>,
        now: Duration,
    ) -> Player {
        let mut link = Link::new(race, slot, now);
        link.send(Message::Hello(hello.clone()), now);
        for piece in block.map_or(Vec::new(), |b| PlayerData::split(slot, b)) {
            link.send(Message::PlayerData(piece), now);
        }
        Player {
            slot,
            hello,
            link,
            phase: PlayerPhase::Joining,
            race: None,
            blocks: Default::default(),
            start: None,
            tick: 0,
            tracks: std::array::from_fn(|_| Track::new(1)),
            frames: Track::new(1),
            lead: None,
            relay_needs: 0,
            input_sent: (0, now),
            hash: None,
            gone: Vec::new(),
        }
    }

    pub fn phase(&self) -> PlayerPhase {
        self.phase
    }

    /// The race, from [`PlayerPhase::Loading`] on.
    pub fn race(&self) -> Option<&Race> {
        self.race.as_ref()
    }

    /// The data of the player in `slot`, when all of it is here and is what
    /// the race says. The game's limits are still to be checked.
    pub fn block(&self, slot: u8) -> Option<&[u8; PLAYER_DATA_BYTES]> {
        let human = self.race.as_ref()?.humans.get(usize::from(slot))?;
        let block = self.blocks[usize::from(slot)].as_slice().try_into().ok()?;
        (human.pick.loadout == Loadout::of_block(block)).then_some(block)
    }

    /// When tick 0 runs, or ran. Tick n is n ticks later.
    pub fn start(&self) -> Option<Duration> {
        self.start
    }

    /// The players that are out, in the order they went.
    pub fn gone(&self) -> &[Dropped] {
        &self.gone
    }

    /// How early the relay had this player's latest sample, in microseconds
    /// ([`Frames::lead`](crate::Frames::lead)).
    pub fn lead(&self) -> Option<i32> {
        self.lead
    }

    /// The game can't play the race.
    pub fn refuse(&mut self, why: Mismatch, now: Duration) {
        if self.phase == PlayerPhase::Loading {
            self.phase = PlayerPhase::Leaving;
            self.link.send(Message::Refuse(why), now);
        }
    }

    /// The race is loaded, with this hash ([`StateChain::new`](crate::StateChain::new)).
    pub fn loaded(&mut self, opening: u64, now: Duration) {
        if let (PlayerPhase::Loading, Some(race)) = (self.phase, &self.race) {
            let race = race.digest(&self.link.race);
            self.phase = PlayerPhase::Ready;
            self.link.send(Message::Ready(Ready { race, opening }), now);
        }
    }

    /// This player's next sample. The first is for tick 0: a pad that is read
    /// some ticks ahead of the race starts with that many released samples.
    pub fn push(&mut self, sample: Sample) -> Result<(), Violation> {
        let race = self.race.as_ref().ok_or(Violation::Phase)?;
        if self.phase != PlayerPhase::Racing {
            return Err(Violation::Phase);
        }
        if sample.channels() != race.event.channels {
            return Err(Violation::Channels);
        }
        self.tracks[usize::from(self.slot)].push(sample);
        Ok(())
    }

    /// The tick [`Player::next_inputs`] is about.
    pub fn tick(&self) -> u32 {
        self.tick
    }

    /// The tick up to which this player has samples of its own.
    pub fn sampled(&self) -> u32 {
        self.tracks[usize::from(self.slot)].next()
    }

    /// Everyone's samples for the next tick, which is then run. `None` while
    /// one is missing, and for good where the race ends because a player left
    /// ([`Player::ends_at`]).
    pub fn next_inputs(&mut self) -> Option<Inputs> {
        let race = self.race.as_ref()?;
        if self.phase != PlayerPhase::Racing || self.ends_at() == Some(self.tick) {
            return None;
        }
        let inputs = match race.event.delivery {
            Delivery::Framed => self.frames.at(self.tick)?.samples,
            Delivery::Forwarded => {
                let mut inputs = Inputs::default();
                for (input, track) in inputs.iter_mut().zip(&self.tracks[..race.humans.len()]) {
                    *input = Some(*track.at(self.tick)?);
                }
                inputs
            }
        };
        self.tick += 1;
        self.frames.forget(self.tick);
        for (slot, track) in self.tracks.iter_mut().enumerate() {
            let own = slot == usize::from(self.slot);
            track.forget(if own {
                self.tick.min(self.relay_needs)
            } else {
                self.tick
            });
        }
        Some(inputs)
    }

    /// The tick where the race ends because a player left. Only without
    /// frames: with them it goes on.
    pub fn ends_at(&self) -> Option<u32> {
        let race = self.race.as_ref()?;
        let gone = self.gone.iter().map(|d| d.tick);
        gone.min()
            .filter(|_| race.event.delivery == Delivery::Forwarded)
    }

    /// The race's hash, every [`HASH_EVERY`](crate::HASH_EVERY) ticks.
    pub fn hash(&mut self, hash: StateHash) {
        self.hash = Some(hash);
    }

    /// The race ended here.
    pub fn finish(&mut self, result: RaceResult, now: Duration) -> Result<(), Violation> {
        let race = self.race.as_ref().ok_or(Violation::Phase)?;
        if self.phase != PlayerPhase::Racing {
            return Err(Violation::Phase);
        }
        if result.state.ticks != self.tick || !result.fits(race, &self.gone) {
            return Err(Violation::Report);
        }
        self.phase = PlayerPhase::Reporting;
        self.link.send(Message::Result(result), now);
        Ok(())
    }

    /// The player leaves.
    pub fn quit(&mut self, now: Duration) {
        if !matches!(self.phase, PlayerPhase::Leaving | PlayerPhase::Closed(_)) {
            self.phase = PlayerPhase::Leaving;
            self.link.send(Message::Quit, now);
        }
    }

    /// The next tick of the others' input this player needs.
    fn needs(&self) -> u32 {
        let Some(race) = &self.race else { return 0 };
        if race.event.delivery == Delivery::Framed {
            return self.frames.next();
        }
        let others = (0..race.humans.len()).filter(|s| *s != usize::from(self.slot));
        others.map(|s| self.tracks[s].next()).min().unwrap_or(0)
    }

    /// Take in a packet from the relay.
    pub fn receive(&mut self, p: &Packet, now: Duration) -> Result<(), Violation> {
        if p.sender != RELAY {
            return Err(Violation::Address);
        }
        if p.need_tick > self.sampled() {
            return Err(Violation::Acknowledgement);
        }
        if !self.link.receive(p, now)? || matches!(self.phase, PlayerPhase::Closed(_)) {
            return Ok(());
        }
        self.relay_needs = self.relay_needs.max(p.need_tick);
        match &p.message {
            Message::KeepAlive => Ok(()),
            Message::Closed(verdict) => {
                self.phase = PlayerPhase::Closed(End::Closed(*verdict));
                Ok(())
            }
            Message::Dropped(d) => self.dropped(*d),
            // It is on its way out, whatever else the relay still says.
            _ if self.phase == PlayerPhase::Leaving => Ok(()),
            Message::Race(race) => self.described(race, now),
            Message::PlayerData(piece) => self.piece(piece, now),
            Message::Start(start) => {
                if self.phase != PlayerPhase::Ready {
                    return Err(Violation::Phase);
                }
                self.phase = PlayerPhase::Racing;
                self.start = Some(start.here(p, now));
                Ok(())
            }
            Message::PeerInput(m) => {
                let slot = usize::from(m.slot);
                let limit = self.input_limit(Delivery::Forwarded, &m.input.samples)?;
                if m.slot == self.slot || !self.has_player(m.slot) {
                    return Err(Violation::Address);
                }
                let (first, samples) = (m.input.first_tick, &m.input.samples);
                self.tracks[slot].accept(first, samples, limit).map(drop)
            }
            Message::Frames(m) => {
                let samples: Vec<Sample> = (m
                    .frames
                    .iter()
                    .flat_map(|f| f.samples.iter().flatten().copied()))
                .collect();
                let limit = self.input_limit(Delivery::Framed, &samples)?;
                if self.frames.accept(m.first_tick, &m.frames, limit)? {
                    self.lead = Some(m.lead);
                }
                Ok(())
            }
            _ => Err(Violation::Phase),
        }
    }

    fn has_player(&self, slot: u8) -> bool {
        let humans = self.race.as_ref().map_or(0, |r| r.humans.len());
        usize::from(slot) < humans
    }

    /// The tick up to which input of this kind is taken, when it is at all.
    /// It may overtake the start, which then comes again.
    fn input_limit(&self, delivery: Delivery, samples: &[Sample]) -> Result<u32, Violation> {
        use PlayerPhase::*;
        let (Some(race), Ready | Racing | Reporting) = (&self.race, self.phase) else {
            return Err(Violation::Phase);
        };
        if race.event.delivery != delivery {
            return Err(Violation::Phase);
        }
        if (samples.iter()).any(|s| s.channels() != race.event.channels) {
            return Err(Violation::Channels);
        }
        // What the relay can hold while this player stands still.
        Ok(self.tick + ticks_in(2 * SILENCE_LIMIT, race.event.tick_rate))
    }

    fn described(&mut self, race: &Race, now: Duration) -> Result<(), Violation> {
        if self.phase != PlayerPhase::Joining {
            return Err(Violation::Phase);
        }
        let ticks = race.event.ticks_per_sample;
        self.tracks = std::array::from_fn(|_| Track::new(ticks));
        self.frames = Track::new(ticks);
        self.phase = PlayerPhase::Loading;
        self.race = Some(race.clone());
        if let Err(why) = race.accept(self.slot, &self.hello) {
            self.refuse(why, now);
        }
        Ok(())
    }

    fn piece(&mut self, p: &PlayerData, now: Duration) -> Result<(), Violation> {
        if self.phase != PlayerPhase::Loading {
            return Err(Violation::Phase);
        }
        if p.slot == self.slot || !self.has_player(p.slot) {
            return Err(Violation::Address);
        }
        let block = &mut self.blocks[usize::from(p.slot)];
        if block.len() != usize::from(p.piece) * PlayerData::PIECE {
            return Err(Violation::Conflict);
        }
        block.extend_from_slice(&p.bytes);
        if block.len() == PLAYER_DATA_BYTES && self.block(p.slot).is_none() {
            self.refuse(Mismatch::PlayerData, now);
        }
        Ok(())
    }

    fn dropped(&mut self, d: Dropped) -> Result<(), Violation> {
        use PlayerPhase::*;
        if !matches!(self.phase, Racing | Reporting | Leaving) {
            return Err(Violation::Phase);
        }
        if d.slot == self.slot {
            self.phase = Closed(End::Out(d.reason));
            return Ok(());
        }
        let again = self.gone.iter().any(|g| g.slot == d.slot);
        if again || !self.has_player(d.slot) {
            return Err(Violation::Conflict);
        }
        self.gone.push(d);
        Ok(())
    }

    /// What is to be sent now. Call it at least every few milliseconds, also
    /// while the race loads.
    pub fn poll(&mut self, now: Duration) -> Vec<Packet> {
        if !matches!(self.phase, PlayerPhase::Closed(_)) && self.link.is_lost(now) {
            self.phase = PlayerPhase::Closed(End::LinkLost);
        }
        let need = self.needs();
        if matches!(self.phase, PlayerPhase::Closed(_)) {
            // Only to say that the relay's last message was received.
            let answer = self.link.owes_answer(now);
            return Vec::from_iter(answer.then(|| self.link.packet(Message::KeepAlive, need, now)));
        }
        let mut out = Vec::from_iter(self.link.control(need, now));
        if matches!(self.phase, PlayerPhase::Racing | PlayerPhase::Reporting) {
            let own = &self.tracks[usize::from(self.slot)];
            let (sent, at) = self.input_sent;
            let again = own.next() > self.relay_needs && now - at >= INPUT_REPEAT;
            if own.next() > sent || again {
                let input = Input::of(own, self.relay_needs);
                self.input_sent = (own.next(), now);
                out.push(self.link.packet(Message::Input(input), need, now));
            }
            if let Some(hash) = self.hash.take() {
                out.push(self.link.packet(Message::StateHash(hash), need, now));
            }
        }
        out.extend(self.link.keep_alive(need, now));
        out
    }
}
