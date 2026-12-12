//! Whole races: the scripts of the fixtures, what each state takes, and
//! races over links that lose, repeat and reorder packets.

mod json;

use json::{array, bytes, int, list, name, text, wide};
use serde_json::{json, Value};
use ssx3_net_proto::*;
use std::time::Duration;

const RACE: [u8; 16] = *b"0123456789abcdef";

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

// ---- the scripts of the fixtures ----

fn player_phase(p: &Player) -> String {
    match p.phase() {
        PlayerPhase::Closed(End::Closed(v)) => format!("closed:{}", verdict(v)),
        PlayerPhase::Closed(End::Out(why)) => format!("closed:out:{}", name(why)),
        PlayerPhase::Closed(End::LinkLost) => "closed:link-lost".into(),
        phase => name(phase),
    }
}

fn relay_phase(r: &Relay) -> String {
    match r.phase() {
        RelayPhase::Closed(v) => format!("closed:{}", verdict(v)),
        phase => name(phase),
    }
}

fn verdict(v: Verdict) -> String {
    text(&json::verdict(&v)["verdict"]).to_string()
}

fn report(v: &Value) -> RaceResult {
    use Outcome::*;
    let standing = |s: &Value| Standing {
        outcome: json::named(
            &s["outcome"],
            &[Finished, DidNotFinish, Riding, Quit, Dropped],
        ),
        finish_tick: int(&s["finish_tick"]),
        score: s["score"].as_i64().unwrap() as i32,
    };
    RaceResult {
        state: StateHash {
            ticks: int(&v["ticks"]),
            hash: wide(&v["hash"]),
        },
        standings: list(&v["standings"]).iter().map(standing).collect(),
    }
}

/// The control message among `packets`.
fn control<'a>(packets: impl IntoIterator<Item = &'a Packet>) -> Value {
    let found: Vec<&str> = (packets.into_iter())
        .filter(|p| p.message.is_control())
        .map(|p| json::kind(&p.message))
        .collect();
    assert!(found.len() < 2, "one at a time: {found:?}");
    json!(found.first())
}

/// What a script says is sent at a step, where it says it to the byte.
fn assert_sent(step: &Value, sent: &[(Option<u8>, Packet)], what: &str) {
    let Some(out) = step["out"].as_array() else {
        return;
    };
    let want: Vec<(Option<u8>, Packet)> = out
        .iter()
        .map(|p| {
            let packet = Packet::decode(&bytes(&p["hex"])).unwrap();
            (p["to"].as_u64().map(|to| to as u8), packet)
        })
        .collect();
    assert_eq!(sent, want, "{what}");
}

fn act(player: &mut Player, act: &Value, now: Duration) -> Result<(), Violation> {
    match text(&act["action"]) {
        "nothing" => Ok(()),
        "loaded" => {
            let characters: Vec<u8> = list(&act["characters"]).iter().map(int).collect();
            player.loaded(&characters, wide(&act["opening"]), now)
        }
        "refuse" => {
            player.refuse(json::named(&act["why"], &[Mismatch::Event]), now);
            Ok(())
        }
        "quit" => {
            player.quit(now);
            Ok(())
        }
        "push" => {
            let mut samples = json::samples(&act["samples"]).into_iter();
            samples.try_for_each(|sample| player.push(sample))
        }
        "run" => {
            // These ticks, and then there is nothing to run the next one with.
            let want: Vec<Inputs> = list(&act["inputs"]).iter().map(json::inputs).collect();
            let got: Vec<Inputs> = std::iter::from_fn(|| player.next_inputs()).collect();
            assert_eq!(got, want);
            Ok(())
        }
        "start" => {
            let start = Duration::from_micros(int(&act["start"]));
            assert_eq!(player.start(), Some(start));
            Ok(())
        }
        "sampled" => {
            assert_eq!(player.sampled(), int::<u32>(&act["tick"]));
            Ok(())
        }
        "lead" => {
            assert_eq!(json!(player.lead()), act["lead"]);
            Ok(())
        }
        "finish" => player.finish(report(&act["report"]), now),
        other => panic!("{other}"),
    }
}

fn play_player(script: &Value) {
    let place = json::read_assignment(array(&script["race"]), &script["place"]);
    let hello = json::read_hello(&script["hello"]);
    let mut player = Player::new(place, hello, None, ms(0)).unwrap();
    for step in list(&script["steps"]) {
        let now = ms(int(&step["at"]));
        let what = format!("{} at {now:?}", script["name"]);
        let got = match step["receive"]["hex"].as_str() {
            Some(_) => {
                let p = Packet::decode(&bytes(&step["receive"]["hex"])).unwrap();
                player.receive(&p, now)
            }
            None => act(&mut player, &step["do"], now),
        };
        let sent = player.poll(now);
        let got = json!([outcome(got), player_phase(&player), control(&sent)]);
        let want = json!([step["result"], step["phase"], step["sending"]]);
        assert_eq!(got, want, "{what}");
        let sent: Vec<_> = sent.into_iter().map(|p| (None, p)).collect();
        assert_sent(step, &sent, &what);
    }
}

fn play_relay(script: &Value) {
    let personas: Vec<u64> = list(&script["personas"]).iter().map(wide).collect();
    let event = json::read_event(&script["event"]);
    let mut relay = Relay::new(array(&script["race"]), event, &personas, ms(0)).unwrap();
    for step in list(&script["steps"]) {
        let now = ms(int(&step["at"]));
        let what = format!("{} at {now:?}", script["name"]);
        let got = match step["receive"]["hex"].as_str() {
            Some(_) => {
                let p = Packet::decode(&bytes(&step["receive"]["hex"])).unwrap();
                relay.receive(int(&step["receive"]["from"]), &p, now)
            }
            None => Ok(()),
        };
        let sent = relay.poll(now);
        let to = |slot: u8| control(sent.iter().filter(|(s, _)| *s == slot).map(|(_, p)| p));
        let got = json!([outcome(got), relay_phase(&relay), [to(0), to(1)]]);
        let want = json!([step["result"], step["phase"], step["sending"]]);
        assert_eq!(got, want, "{what}");
        let sent: Vec<_> = sent.into_iter().map(|(to, p)| (Some(to), p)).collect();
        assert_sent(step, &sent, &what);
    }
}

fn outcome(got: Result<(), Violation>) -> String {
    got.map_or_else(name, |()| "ok".to_string())
}

#[test]
fn the_scripts_play_as_written() {
    let file = json::file(include_str!("fixtures/sessions.json"));
    for script in list(&file["sessions"]) {
        match text(&script["end"]) {
            "player" => play_player(script),
            "relay" => play_relay(script),
            other => panic!("{other}"),
        }
    }
}

// ---- values ----

fn hello(character: u8) -> Hello {
    Hello {
        identity: Identity {
            simulation: [1; 32],
            content: [2; 32],
            settings: 3,
        },
        fast_math: false,
        pick: Pick {
            character,
            loadout: Loadout::Preset(0),
        },
    }
}

fn event() -> Event {
    Event {
        profile: Profile::Play,
        delivery: Delivery::Forwarded,
        tick_rate: 120,
        ticks_per_sample: 3,
        channels: 10,
        course: 5,
        mode: Mode::Race,
        rules: 0,
        ranked: false,
        difficulty: 1,
        cpus: vec![],
        random: [1, 2, 3, 4, 5, 6],
    }
}

fn race(event: Event) -> Race {
    let human = |persona, character| Human {
        persona,
        pick: hello(character).pick,
    };
    Race {
        identity: hello(0).identity,
        event,
        humans: vec![human(10, 0), human(11, 1)],
    }
}

/// Where the lobby put the player in `slot` of `event`'s race.
fn place(slot: u8, event: &Event) -> Assignment {
    Assignment {
        race: RACE,
        slot,
        persona: 10 + u64::from(slot),
        profile: event.profile,
        ranked: event.ranked,
        delivery: event.delivery,
    }
}

fn player(slot: u8, event: &Event) -> Player {
    Player::new(place(slot, event), hello(slot), None, ms(0)).unwrap()
}

/// One sample for each player there is.
fn frame(samples: &[Sample], filled: u8) -> Frame {
    let mut all = Inputs::default();
    (all.iter_mut().zip(samples)).for_each(|(to, sample)| *to = Some(*sample));
    Frame {
        samples: all,
        filled,
    }
}

fn pad(n: u32) -> Sample {
    let mut values = [0; 10];
    values[..4].copy_from_slice(&n.to_le_bytes());
    Sample::new(&values).unwrap()
}

fn standing(outcome: Outcome) -> Standing {
    Standing {
        outcome,
        finish_tick: u32::from(outcome == Outcome::Finished),
        score: 0,
    }
}

fn result(ticks: u32, hash: u64, outcomes: &[Outcome]) -> RaceResult {
    RaceResult {
        state: StateHash { ticks, hash },
        standings: outcomes.iter().map(|o| standing(*o)).collect(),
    }
}

fn packet(sender: u8, number: u8, received: u8, message: Message) -> Packet {
    Packet {
        race: RACE,
        sender,
        number,
        received,
        need_tick: 0,
        sent: 0,
        echo: None,
        message,
    }
}

fn input(samples: &[Sample]) -> Input {
    Input {
        first_tick: 0,
        samples: samples.to_vec(),
    }
}

// ---- what each state takes ----

/// One message of each kind the relay sends, as it would be right.
fn from_the_relay() -> Vec<Message> {
    vec![
        Message::Race(race(event())),
        Message::PlayerData(PlayerData::split(1, &[0; PLAYER_DATA_BYTES]).remove(0)),
        Message::Start(Start { at: 0 }),
        Message::PeerInput(PeerInput {
            slot: 1,
            input: input(&[pad(0)]),
        }),
        Message::Frames(Frames {
            first_tick: 0,
            lead: None,
            frames: vec![frame(&[pad(0); 2], 0)],
        }),
        Message::KeepAlive,
        Message::Dropped(Dropped {
            slot: 1,
            tick: 0,
            reason: Departure::Quit,
        }),
        Message::Closed(Verdict::Agreed),
    ]
}

/// A player taken to a phase, and the number of the relay's next control
/// message.
fn player_in(phase: &str, event: Event) -> (Player, u8) {
    let mut p = player(0, &event);
    let get = |p: &mut Player, number, message| {
        p.poll(ms(0));
        p.receive(&packet(RELAY, number, 1, message), ms(0))
            .unwrap();
    };
    if phase == "joining" {
        p.poll(ms(0));
        return (p, 1);
    }
    let characters = race(event.clone()).characters();
    get(&mut p, 1, Message::Race(race(event)));
    match phase {
        "loading" => return (p, 2),
        "leaving" => {
            p.quit(ms(0));
            return (p, 2);
        }
        _ => p.loaded(&characters, 7, ms(0)).unwrap(),
    }
    if phase == "ready" {
        return (p, 2);
    }
    get(&mut p, 2, Message::Start(Start { at: 0 }));
    if phase == "racing" {
        return (p, 3);
    }
    let others = input(&[pad(0)]);
    get(
        &mut p,
        0,
        Message::PeerInput(PeerInput {
            slot: 1,
            input: others,
        }),
    );
    p.push(pad(0)).unwrap();
    (0..3).for_each(|_| assert!(p.next_inputs().is_some()));
    p.finish(result(3, 0, &[Outcome::Finished; 2]), ms(0))
        .unwrap();
    if phase == "closed:agreed" {
        get(&mut p, 3, Message::Closed(Verdict::Agreed));
        return (p, 4);
    }
    (p, 3)
}

/// Every message of the relay in every state of a player: the state after
/// it, or `-` where the message has no place and changes nothing.
#[test]
fn a_player_takes_what_its_state_allows() {
    let end = "closed:agreed";
    let table = [
        // race, data, start, peer input, frames, keep alive, dropped, closed
        (
            "joining",
            ["loading", "-", "-", "-", "-", "joining", "-", end],
        ),
        (
            "loading",
            // The other player's pick is a preset.
            ["-", "-", "-", "-", "-", "loading", "-", end],
        ),
        (
            "ready",
            ["-", "-", "racing", "ready", "-", "ready", "-", end],
        ),
        (
            "racing",
            ["-", "-", "-", "racing", "-", "racing", "racing", end],
        ),
        // The other player can't go before input of it that was run here.
        (
            "reporting",
            ["-", "-", "-", "reporting", "-", "reporting", "-", end],
        ),
        (
            "leaving",
            [
                "leaving", "leaving", "leaving", "leaving", "leaving", "leaving", "leaving", end,
            ],
        ),
        (end, [end; 8]),
    ];
    for (from, row) in table {
        for (message, want) in from_the_relay().into_iter().zip(row) {
            let (mut p, next) = player_in(from, event());
            assert_eq!(player_phase(&p), from);
            let number = if message.is_control() { next } else { 0 };
            let got = p.receive(&packet(RELAY, number, 0, message.clone()), ms(0));
            let what = format!("{from}: {message:?}");
            assert_eq!(got.is_err(), want == "-", "{what}: {got:?}");
            let after = if want == "-" { from } else { want };
            assert_eq!(player_phase(&p), after, "{what}");
        }
    }
    let framed = Event {
        delivery: Delivery::Framed,
        ..event()
    };
    for (from, frames, forwarded) in [
        ("loading", false, false),
        ("ready", true, false),
        ("racing", true, false),
    ] {
        for (at, want) in [(3, forwarded), (4, frames)] {
            let (mut p, _) = player_in(from, framed.clone());
            let got = p.receive(&packet(RELAY, 0, 0, from_the_relay().remove(at)), ms(0));
            assert_eq!(got.is_ok(), want, "{from} {at}");
        }
    }
}

/// One message of each kind the player in slot 0 sends, as it would be right.
fn from_a_player() -> Vec<Message> {
    vec![
        Message::Hello(hello(0)),
        Message::Refuse(Mismatch::Event),
        Message::PlayerData(PlayerData::split(0, &[0; PLAYER_DATA_BYTES]).remove(0)),
        Message::Ready(Ready {
            race: race(event()).digest(&RACE),
            opening: 7,
        }),
        Message::Input(input(&[pad(0)])),
        Message::StateHash(StateHash { ticks: 0, hash: 7 }),
        Message::KeepAlive,
        Message::Quit,
        Message::Result(result(3, 7, &[Outcome::Finished; 2])),
    ]
}

/// A relay taken to a phase, and the number of the next control message of
/// the player in slot 0. From `racing` on there is one sample of each.
fn relay_in(phase: &str) -> (Relay, u8) {
    let mut r = Relay::new(RACE, event(), &[10, 11], ms(0)).unwrap();
    let ready = Message::Ready(Ready {
        race: race(event()).digest(&RACE),
        opening: 7,
    });
    let get = |r: &mut Relay, slot, number, message| {
        let received = u8::from(r.race().is_some());
        r.receive(slot, &packet(slot, number, received, message), ms(0))
            .unwrap();
        r.poll(ms(0));
    };
    get(&mut r, 1, 1, Message::Hello(hello(1)));
    if phase == "joining" {
        return (r, 1);
    }
    get(&mut r, 0, 1, Message::Hello(hello(0)));
    get(&mut r, 1, 2, ready.clone());
    if phase == "loading" {
        return (r, 2);
    }
    get(&mut r, 0, 2, ready);
    get(&mut r, 0, 0, Message::Input(input(&[pad(0)])));
    get(&mut r, 1, 0, Message::Input(input(&[pad(0)])));
    let report = Message::Result(result(3, 7, &[Outcome::Finished; 2]));
    if phase != "racing" {
        get(&mut r, 1, 3, report.clone());
    }
    if phase == "closed:agreed" {
        get(&mut r, 0, 3, report);
        return (r, 4);
    }
    (r, 3)
}

/// As above, for the relay.
#[test]
fn the_relay_takes_what_its_state_allows() {
    let (no, left, end) = ("closed:refused", "closed:left", "closed:agreed");
    let table = [
        // hello, refuse, data, ready, input, state hash, keep alive, quit, result
        (
            "joining",
            ["loading", "-", "-", "-", "-", "-", "joining", left, "-"],
        ),
        (
            "loading",
            ["-", no, "-", "racing", "-", "-", "loading", left, "-"],
        ),
        (
            "racing",
            [
                "-",
                "-",
                "-",
                "-",
                "racing",
                "racing",
                "racing",
                "reporting",
                "reporting",
            ],
        ),
        // The other player has reported: without this one it is settled.
        (
            "reporting",
            [
                "-",
                "-",
                "-",
                "-",
                "reporting",
                "reporting",
                "reporting",
                "closed:unconfirmed",
                end,
            ],
        ),
        (end, [end, end, end, end, end, end, end, end, end]),
    ];
    for (from, row) in table {
        for (message, want) in from_a_player().into_iter().zip(row) {
            let (mut r, next) = relay_in(from);
            assert_eq!(relay_phase(&r), from);
            let number = if message.is_control() { next } else { 0 };
            let received = u8::from(from != "joining");
            let got = r.receive(0, &packet(0, number, received, message.clone()), ms(0));
            let what = format!("{from}: {message:?}");
            assert_eq!(got.is_err(), want == "-", "{what}: {got:?}");
            let after = if want == "-" { from } else { want };
            assert_eq!(relay_phase(&r), after, "{what}");
        }
    }
}

// ---- races over bad links ----

/// A generator for what the links do to packets; the same seed, the same race.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// What the network does, from how long after the links opened.
type Cut = fn(Duration, Way, &Packet) -> bool;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    Up(u8),
    Down(u8),
}

struct Network {
    dice: Dice,
    /// In a hundred.
    loss: u64,
    cut: Cut,
    /// When each packet arrives, as bytes.
    air: Vec<(Duration, Way, Vec<u8>)>,
    /// Datagrams and bytes per way up, with 28 bytes of IP and UDP headers.
    sent: [(u64, u64); 3],
}

impl Network {
    fn send(&mut self, now: Duration, way: Way, p: &Packet) {
        let bytes = p.encode().unwrap();
        if let Way::Up(slot) = way {
            let (packets, total) = &mut self.sent[usize::from(slot)];
            *packets += 1;
            *total += bytes.len() as u64 + 28;
        }
        if (self.cut)(now, way, p) || self.dice.below(100) < self.loss {
            return;
        }
        let copies = 1 + u64::from(self.loss > 0 && self.dice.below(20) == 0);
        for _ in 0..copies {
            // Wide enough for packets to overtake each other.
            let way_there = ms(30
                + if self.loss > 0 {
                    self.dice.below(30)
                } else {
                    0
                });
            self.air.push((now + way_there, way, bytes.clone()));
        }
    }

    fn arrived(&mut self, now: Duration) -> Vec<(Way, Packet)> {
        let (here, air) = self.air.drain(..).partition(|(at, ..)| *at <= now);
        self.air = air;
        let here: Vec<(Duration, Way, Vec<u8>)> = here;
        here.into_iter()
            .map(|(_, way, bytes)| (way, Packet::decode(&bytes).unwrap()))
            .collect()
    }
}

/// A game that only knows its inputs: its state is the hash of them all.
struct Game {
    player: Player,
    /// Ticks from reading the pad to using it.
    ahead: u32,
    read: u32,
    idle: bool,
    inputs: Vec<Inputs>,
    hash: u64,
    /// Updates that had to wait, in ticks.
    stalled: u32,
}

impl Game {
    fn new(slot: u8, event: &Event, idle: bool) -> Game {
        let player = player(slot, event);
        Game {
            player,
            ahead: 12,
            read: 0,
            idle,
            inputs: Vec::new(),
            hash: 7,
            stalled: 0,
        }
    }

    /// Run what is due at `now` of a race that is `length` ticks long.
    fn run(&mut self, slot: u8, now: Duration, length: u32) {
        if self.player.phase() == PlayerPhase::Loading && now >= ms(300) {
            let characters = self.player.race().unwrap().characters();
            self.player.loaded(&characters, 7, now).unwrap();
        }
        if self.player.phase() != PlayerPhase::Racing {
            return;
        }
        // Nothing was pressed before the race: that can be sent right away.
        while self.player.sampled() < self.ahead {
            self.player.push(pad(0)).unwrap();
        }
        let Some(start) = self.player.start().filter(|s| *s <= now) else {
            return;
        };
        let due = ((now - start).as_micros() * 120 / 1_000_000) as u32;
        while self.player.sampled() < self.player.tick() + self.ahead + 3 {
            self.read += 1;
            let pressed = self.read * 2 + u32::from(slot);
            let sample = pad(if self.idle { 0 } else { pressed });
            self.player.push(sample).unwrap();
        }
        while self.player.tick() < due.min(length) {
            let Some(inputs) = self.player.next_inputs() else {
                self.stalled += 1;
                break;
            };
            for sample in inputs.iter().flatten() {
                for v in sample.values() {
                    self.hash = (self.hash ^ u64::from(*v)).wrapping_mul(0x0100_0000_01b3);
                }
            }
            self.inputs.push(inputs);
            let ticks = self.player.tick();
            if ticks.is_multiple_of(HASH_EVERY) {
                let hash = self.hash;
                self.player.hash(StateHash { ticks, hash }).unwrap();
            }
        }
        let ticks = self.player.tick();
        let players = self.player.race().unwrap().humans.len();
        let outcomes = if ticks == length {
            vec![Outcome::Finished; players]
        } else if self.player.ends_at() == Some(ticks) {
            let mut gone = self.player.gone().iter();
            let gone = gone.find(|d| d.tick == ticks).unwrap();
            let mut all = vec![Outcome::Riding; players];
            all[usize::from(gone.slot)] = gone.reason.outcome();
            all
        } else {
            return;
        };
        self.player
            .finish(result(ticks, self.hash, &outcomes), now)
            .unwrap();
        // Back to the menu, with the last packets still on their way.
        self.player.quit(now);
    }
}

struct Ended {
    relay: Relay,
    games: Vec<Game>,
    sent: [(u64, u64); 3],
    at: Duration,
}

/// A race over a network: 30 ms each way, and whatever else is asked for.
struct Trial {
    seed: u64,
    /// In a hundred.
    loss: u64,
    /// Ticks to the finish of both.
    length: u32,
    cut: Cut,
    /// When players leave, by slot.
    quits: Vec<(Duration, usize)>,
    /// Two or three.
    players: u8,
    event: Event,
    /// Nobody touches a pad.
    idle: bool,
}

fn trial(seed: u64, loss: u64, length: u32) -> Trial {
    Trial {
        seed,
        loss,
        length,
        cut: |_, _, _| false,
        quits: vec![],
        players: 2,
        event: event(),
        idle: false,
    }
}

/// Play it to the end. Nothing in it may look like a broken protocol.
fn play(trial: Trial) -> Ended {
    let Trial { seed, length, .. } = trial;
    let mut net = Network {
        dice: Dice(seed * 2 + 1),
        loss: trial.loss,
        cut: trial.cut,
        air: Vec::new(),
        sent: [(0, 0); 3],
    };
    let mut relay = Relay::new(
        RACE,
        trial.event.clone(),
        &[10, 11, 12][..usize::from(trial.players)],
        ms(0),
    )
    .unwrap();
    let event = trial.event.clone();
    let game = |slot| Game::new(slot, &event, trial.idle);
    let mut games: Vec<Game> = (0..trial.players).map(game).collect();
    for t in (0..).step_by(4) {
        let now = ms(t);
        for (way, p) in net.arrived(now) {
            match way {
                Way::Up(slot) => relay.receive(slot, &p, now),
                Way::Down(slot) => games[usize::from(slot)].player.receive(&p, now),
            }
            .unwrap_or_else(|e| panic!("seed {seed}, {now:?}, {way:?}: {e}: {p:?}"));
        }
        for (slot, game) in (0..).zip(&mut games) {
            game.run(slot, now, length);
            for p in game.player.poll(now) {
                net.send(now, Way::Up(slot), &p);
            }
        }
        for (_, slot) in trial.quits.iter().filter(|(at, _)| *at == now) {
            games[*slot].player.quit(now);
        }
        for (slot, p) in relay.poll(now) {
            net.send(now, Way::Down(slot), &p);
        }
        let over = |g: &Game| matches!(g.player.phase(), PlayerPhase::Closed(_));
        if relay.is_done(now) && games.iter().all(over) {
            let sent = net.sent;
            let at = now;
            return Ended {
                relay,
                games,
                sent,
                at,
            };
        }
        assert!(t < 200_000, "seed {seed}: no end, {:?}", relay.phase());
    }
    unreachable!()
}

#[test]
fn lost_repeated_and_overtaken_packets_change_nothing() {
    let clean = play(trial(0, 0, 600));
    assert_eq!(clean.games[0].stalled, 0);
    for seed in 0..200 {
        let e = play(trial(seed, 20, 600));
        assert_eq!(
            e.relay.phase(),
            RelayPhase::Closed(Verdict::Agreed),
            "{seed}"
        );
        for game in &e.games {
            assert!(game.inputs == clean.games[0].inputs, "seed {seed}");
            let end = PlayerPhase::Closed(End::Closed(Verdict::Agreed));
            assert_eq!(game.player.phase(), end);
        }
        assert_eq!(e.relay.result(0), e.relay.result(1));
    }
}

/// The first 5 seconds of one player's packets to the relay are lost.
#[test]
fn a_hello_lost_one_way_comes_through_later() {
    let cut: Cut = |now, way, _| now < ms(5_000) && way == Way::Up(1);
    let e = play(Trial {
        cut,
        ..trial(1, 0, 300)
    });
    assert_eq!(e.relay.phase(), RelayPhase::Closed(Verdict::Agreed));
    assert!(e.at > ms(5_000));
}

#[test]
fn an_outage_shorter_than_the_limit_is_made_up() {
    // Everything of player 1 is lost for 1.9 s, from 4 s on.
    let cut: Cut = |now, way, _| {
        (ms(4_000)..ms(5_900)).contains(&now) && matches!(way, Way::Up(1) | Way::Down(1))
    };
    let clean = play(trial(0, 0, 900));
    let e = play(Trial {
        cut,
        ..trial(0, 0, 900)
    });
    assert_eq!(e.relay.phase(), RelayPhase::Closed(Verdict::Agreed));
    assert!(e.games[0].stalled > 0);
    for game in &e.games {
        assert!(game.inputs == clean.games[0].inputs);
    }
}

/// The player that is cut off is the one that goes, whichever way it is cut,
/// and the other one's race ends at the last tick there is input for.
#[test]
fn a_longer_outage_takes_out_the_player_it_is_on() {
    let cuts: [Cut; 4] = [
        |now, way, _| now >= ms(4_000) && matches!(way, Way::Up(1) | Way::Down(1)),
        |now, way, _| now >= ms(4_000) && way == Way::Up(1),
        |now, way, _| now >= ms(4_000) && way == Way::Down(1),
        // 2.1 s, then it is there again.
        |now, way, _| {
            (ms(4_000)..ms(6_100)).contains(&now) && matches!(way, Way::Up(1) | Way::Down(1))
        },
    ];
    for (i, cut) in cuts.into_iter().enumerate() {
        let e = play(Trial {
            cut,
            ..trial(0, 0, 6_000)
        });
        assert_eq!(
            e.relay.phase(),
            RelayPhase::Closed(Verdict::Unconfirmed),
            "cut {i}"
        );
        let gone = e.relay.gone();
        assert_eq!((gone.len(), gone[0].slot), (1, 1), "cut {i}");
        assert_eq!(gone[0].reason, Departure::Silent);
        let report = e.relay.result(0).unwrap();
        assert_eq!(report.state.ticks, gone[0].tick, "cut {i}");
        assert_eq!(report.standings[1].outcome, Outcome::Dropped);
        assert_eq!(e.relay.result(1), None);
        let end = e.games[1].player.phase();
        // It hears of it when it can hear at all.
        if i == 1 || i == 3 {
            assert_eq!(end, PlayerPhase::Closed(End::Out(Departure::Silent)));
        } else {
            assert_eq!(end, PlayerPhase::Closed(End::LinkLost));
        }
    }
}

#[test]
fn a_player_that_leaves_ends_the_race_for_both() {
    for seed in 0..50 {
        let e = play(Trial {
            quits: vec![(ms(5_000), 1)],
            ..trial(seed, 20, 6_000)
        });
        let verdict = RelayPhase::Closed(Verdict::Unconfirmed);
        assert_eq!(e.relay.phase(), verdict, "seed {seed}");
        let report = e.relay.result(0).unwrap();
        assert_eq!(report.standings[1].outcome, Outcome::Quit);
        let out = PlayerPhase::Closed(End::Out(Departure::Quit));
        assert_eq!(e.games[1].player.phase(), out, "seed {seed}");
    }
}

/// More than two players, as the format allows. Whoever of the two that
/// leave goes first, the third one's report is one the race can have.
#[test]
fn three_players_race_by_the_same_rules() {
    let three = |seed, length| Trial {
        players: 3,
        event: Event {
            profile: Profile::Test,
            ..event()
        },
        ..trial(seed, 20, length)
    };
    let (mut both, mut overtaken) = (0, 0);
    for seed in 0..50 {
        let e = play(three(seed, 600));
        let agreed = RelayPhase::Closed(Verdict::Agreed);
        assert_eq!(e.relay.phase(), agreed, "seed {seed}");
        assert!(e.games.iter().all(|g| g.inputs == e.games[0].inputs));

        let late = ms(seed % 5 * 40);
        let quits = vec![(ms(5_000), 1), (ms(5_000) + late, 2)];
        let e = play(Trial {
            quits,
            ..three(seed, 6_000)
        });
        let verdict = RelayPhase::Closed(Verdict::Unconfirmed);
        assert_eq!(e.relay.phase(), verdict, "seed {seed}");
        let gone = e.relay.gone();
        let report = e.relay.result(0).unwrap();
        let first = gone.iter().min_by_key(|d| d.tick).unwrap();
        both += usize::from(gone.len() == 2);
        overtaken += usize::from(gone[0] != *first);
        assert_eq!(report.state.ticks, first.tick, "seed {seed}");
        let outcomes = [1, 2].map(|slot| report.standings[slot].outcome);
        let want = [1, 2].map(|slot| match slot == first.slot {
            true => Outcome::Quit,
            false => Outcome::Riding,
        });
        assert_eq!(outcomes, want, "seed {seed}");
    }
    assert!(both >= 20 && overtaken >= 2, "{both}, {overtaken}");
}

/// Nothing gets through from just before the race ends, for long enough that
/// the reports and the last samples are sent many times.
#[test]
fn the_last_packets_can_be_lost() {
    let clean = play(trial(3, 0, 600));
    let cut: Cut = |now, _, _| (ms(7_300)..ms(8_900)).contains(&now);
    assert!((ms(7_300)..ms(8_000)).contains(&clean.at), "{:?}", clean.at);
    let e = play(Trial {
        cut,
        ..trial(3, 0, 600)
    });
    assert_eq!(e.relay.phase(), RelayPhase::Closed(Verdict::Agreed));
    assert!(e.at > ms(8_900), "{:?}", e.at);
}

/// A report can come before the last input of the player it is from: the
/// others need that input to finish too, wherever the player has gone since.
#[test]
fn the_last_input_comes_after_the_report() {
    let cut: Cut = |now, way, p| {
        let is_input = matches!((way, &p.message), (Way::Up(1), Message::Input(_)));
        is_input && (ms(7_000)..ms(8_900)).contains(&now)
    };
    let e = play(Trial {
        cut,
        ..trial(3, 0, 600)
    });
    assert_eq!(e.relay.phase(), RelayPhase::Closed(Verdict::Agreed));
    assert!((ms(8_900)..ms(9_500)).contains(&e.at), "{:?}", e.at);
    assert!(e.games[0].stalled > 300, "{}", e.games[0].stalled);
}

/// What a player sends, with the headers of IP and UDP, in bytes a second.
#[test]
fn the_steady_upload_is_small() {
    let upload = |ticks_per_sample, idle| {
        let event = Event {
            profile: Profile::Test,
            ticks_per_sample,
            ..event()
        };
        let sent = |length| {
            let trial = trial(0, 0, length);
            let event = event.clone();
            let e = play(Trial {
                event,
                idle,
                ..trial
            });
            assert_eq!(e.relay.phase(), RelayPhase::Closed(Verdict::Agreed));
            e.sent[0]
        };
        // 20 seconds in the middle of a race.
        let (short, long) = (sent(1_200), sent(3_600));
        ((long.0 - short.0) / 20, (long.1 - short.1) / 20)
    };
    let within = |(packets, bytes), (most_packets, most_bytes)| {
        assert!(
            packets <= most_packets && bytes <= most_bytes,
            "{packets}, {bytes}"
        );
    };
    within(upload(3, true), (45, 3_500));
    within(upload(3, false), (45, 4_000));
    within(upload(1, true), (125, 10_800));
    within(upload(1, false), (125, 15_200));
}

/// With frames every game plays what the relay sends, also for itself, and
/// goes on without a player that left, once it was told of it.
#[test]
fn frames_are_the_only_input_there_is() {
    let framed = Event {
        delivery: Delivery::Framed,
        ..event()
    };
    let (mut p, _) = player_in("racing", framed);
    p.push(pad(5)).unwrap();
    assert_eq!(p.next_inputs(), None, "its own sample is not official");
    let first = frame(&[pad(0), pad(7)], 1);
    let second = frame(&[pad(5)], 0);
    let frames = Message::Frames(Frames {
        first_tick: 0,
        lead: Some(20),
        frames: vec![first, second],
    });
    for now in [ms(1), ms(2)] {
        p.receive(&packet(RELAY, 0, 2, frames.clone()), now)
            .unwrap();
    }
    let run: Vec<Inputs> = std::iter::from_fn(|| p.next_inputs()).collect();
    assert_eq!(run, [first.samples; 3]);
    let gone = Dropped {
        slot: 1,
        tick: 3,
        reason: Departure::Silent,
    };
    p.receive(&packet(RELAY, 3, 2, Message::Dropped(gone)), ms(3))
        .unwrap();
    assert_eq!(p.next_inputs(), None, "the frame has to come again");
    p.receive(&packet(RELAY, 0, 2, frames), ms(4)).unwrap();
    assert_eq!((p.lead(), p.ends_at()), (Some(20), None));
    let sent = p.poll(ms(4));
    assert!(sent.iter().all(|p| p.need_tick == 6), "{sent:?}");
    let run: Vec<Inputs> = std::iter::from_fn(|| p.next_inputs()).collect();
    assert_eq!(run, [second.samples; 3]);
    let outcomes = [Outcome::Finished, Outcome::Dropped];
    p.finish(result(6, 0, &outcomes), ms(5)).unwrap();
}

/// A test race with the game's own blocks: each side gets the other's.
#[test]
fn blocks_reach_the_other_player() {
    let event = Event {
        profile: Profile::Test,
        ..event()
    };
    let blocks = [[3; PLAYER_DATA_BYTES], [4; PLAYER_DATA_BYTES]];
    let with_block = |slot: u8, loadout| {
        let mut hello = hello(slot);
        hello.pick.loadout = loadout;
        let block = &blocks[usize::from(slot)];
        Player::new(place(slot, &event), hello, Some(block), ms(0))
    };
    let right = |slot: u8| {
        let loadout = Loadout::of_block(&blocks[usize::from(slot)]);
        with_block(slot, loadout).unwrap()
    };
    let settle = |players: &mut [Player; 2]| {
        let mut relay = Relay::new(RACE, event.clone(), &[10, 11], ms(0)).unwrap();
        for now in (0..40).map(|n| ms(n * 10)) {
            for (slot, player) in (0..).zip(players.iter_mut()) {
                for p in player.poll(now) {
                    relay.receive(slot, &p, now).unwrap();
                }
            }
            for (slot, p) in relay.poll(now) {
                players[usize::from(slot)].receive(&p, now).unwrap();
            }
        }
        relay.phase()
    };
    let mut players = [right(0), right(1)];
    assert_eq!(settle(&mut players), RelayPhase::Loading);
    assert_eq!(players[0].block(1), Some(&blocks[1]));
    assert_eq!(players[1].block(0), Some(&blocks[0]));
    assert_eq!(players[0].block(0), None, "its own is its own");

    // A pick that says another block than the one that comes.
    let wrong = Some(Error::Value("player data"));
    assert_eq!(with_block(1, Loadout::Block(1)).err(), wrong);
    assert_eq!(with_block(1, Loadout::Preset(0)).err(), wrong);
    let mut relay = Relay::new(RACE, event.clone(), &[10, 11], ms(0)).unwrap();
    let mut other = hello(1);
    other.pick.loadout = Loadout::Block(1);
    let hellos = [(0, hello(0)), (1, other)];
    for (slot, hello) in hellos {
        let hello = packet(slot, 1, 0, Message::Hello(hello));
        relay.receive(slot, &hello, ms(0)).unwrap();
    }
    for (number, piece) in (2..).zip(PlayerData::split(1, &blocks[1])) {
        let piece = packet(1, number, 0, Message::PlayerData(piece));
        relay.receive(1, &piece, ms(0)).unwrap();
    }
    let refused = Verdict::Refused(Mismatch::PlayerData);
    assert_eq!(relay.phase(), RelayPhase::Closed(refused));

    // The same from the relay, piece by piece.
    let mut described = race(event.clone());
    described.humans[1].pick.loadout = Loadout::of_block(&blocks[1]);
    for (block, want) in [
        (&blocks[1], PlayerPhase::Loading),
        (&blocks[0], PlayerPhase::Leaving),
    ] {
        let (mut p, _) = player_in("joining", event.clone());
        let race = Message::Race(described.clone());
        p.receive(&packet(RELAY, 1, 1, race), ms(0)).unwrap();
        for (number, piece) in (2..).zip(PlayerData::split(1, block)) {
            assert_eq!(p.block(1), None);
            let early = p.loaded(&[0, 1], 7, ms(0));
            assert_eq!(early, Err(Violation::Phase), "before all of it is here");
            let piece = Message::PlayerData(piece);
            p.receive(&packet(RELAY, number, 1, piece), ms(0)).unwrap();
        }
        assert_eq!(p.phase(), want);
        let is_right = want == PlayerPhase::Loading;
        assert_eq!(p.loaded(&[0, 1], 7, ms(0)).is_ok(), is_right);
    }
    let (mut p, _) = player_in("joining", event.clone());
    let race = Message::Race(described);
    p.receive(&packet(RELAY, 1, 1, race), ms(0)).unwrap();
    for (slot, piece, why) in [
        (0, 0, Violation::Address),
        (2, 0, Violation::Address),
        (1, 1, Violation::Conflict),
    ] {
        let piece = PlayerData::split(slot, &blocks[1]).remove(piece);
        let got = p.receive(&packet(RELAY, 2, 0, Message::PlayerData(piece)), ms(0));
        assert_eq!(got, Err(why));
    }
}

/// Tick 0 is at the same moment for a player whatever time the packet took,
/// when the way there and back are alike, and also when it has passed.
#[test]
fn the_start_is_one_moment() {
    let file = json::file(include_str!("fixtures/times.json"));
    for case in list(&file["starts"]) {
        let (mut p, _) = player_in("ready", event());
        p.poll(ms(0));
        let echo = &case["echo"];
        let start = Packet {
            sent: int(&case["sent"]),
            echo: echo.is_object().then(|| Echo {
                sent: int(&echo["sent"]),
                held: int(&echo["held"]),
            }),
            ..packet(
                RELAY,
                2,
                2,
                Message::Start(Start {
                    at: int(&case["at"]),
                }),
            )
        };
        let now = Duration::from_micros(int(&case["now"]));
        p.receive(&start, now).unwrap();
        let want = Duration::from_micros(int(&case["start"]));
        assert_eq!(p.start(), Some(want), "{}", case["why"]);
        // It comes again later and moves nothing.
        p.receive(&start, now + ms(900)).unwrap();
        assert_eq!(p.start(), Some(want));
    }
}

/// Which results a race can have, with and without a player gone.
#[test]
fn a_report_has_to_fit_the_race() {
    let computers = Event {
        cpus: vec![4],
        ..event()
    };
    let gone = |tick, reason| {
        Some(ssx3_net_proto::Dropped {
            slot: 1,
            tick,
            reason,
        })
    };
    let left = gone(3, Departure::Quit);
    use Outcome::*;
    let cases = [
        // ticks, outcomes, who is gone, forwarded, framed
        (1, [Finished, DidNotFinish, Riding], None, true, true),
        (3, [Finished, DidNotFinish, Riding], None, true, true),
        (3, [Finished, Riding, Riding], None, false, false),
        (3, [Finished, Quit, Riding], None, false, false),
        (3, [Finished, Finished, Quit], None, false, false),
        // Where a player leaves the forwarded race ends, the framed one goes
        // on; what the player did before counts.
        (3, [Riding, Quit, Riding], left, true, false),
        (3, [Finished, Quit, Finished], left, true, true),
        (3, [Finished, Finished, Finished], left, true, true),
        (3, [Riding, Riding, Riding], left, false, false),
        (3, [Riding, Dropped, Riding], left, false, false),
        (
            3,
            [Riding, Dropped, Riding],
            gone(3, Departure::Silent),
            true,
            false,
        ),
        (
            3,
            [Riding, Dropped, Riding],
            gone(3, Departure::BadPackets),
            true,
            false,
        ),
        // It left after the race had ended, or before.
        (
            3,
            [Finished, Finished, Riding],
            gone(6, Departure::Quit),
            true,
            true,
        ),
        (
            3,
            [Finished, Quit, Riding],
            gone(6, Departure::Quit),
            false,
            false,
        ),
        (
            3,
            [Riding, Finished, Riding],
            gone(6, Departure::Quit),
            false,
            false,
        ),
        // Before the first tick nobody can have finished.
        (
            0,
            [Riding, Quit, Riding],
            gone(0, Departure::Quit),
            true,
            false,
        ),
        (
            0,
            [Finished, Quit, Riding],
            gone(0, Departure::Quit),
            false,
            false,
        ),
        (0, [Finished, Finished, Riding], None, false, false),
    ];
    for (n, (ticks, outcomes, gone, forwarded, framed)) in cases.into_iter().enumerate() {
        for (delivery, want) in [(Delivery::Forwarded, forwarded), (Delivery::Framed, framed)] {
            let event = Event {
                delivery,
                ..computers.clone()
            };
            let (mut p, _) = player_in("racing", event);
            p.push(pad(1)).unwrap();
            let others = match delivery {
                Delivery::Forwarded => Message::PeerInput(PeerInput {
                    slot: 1,
                    input: input(&[pad(1)]),
                }),
                Delivery::Framed => Message::Frames(Frames {
                    first_tick: 0,
                    lead: None,
                    frames: vec![frame(&[pad(1); 2], 0)],
                }),
            };
            if ticks > 0 {
                p.receive(&packet(RELAY, 0, 0, others), ms(0)).unwrap();
            }
            (0..ticks).for_each(|_| assert!(p.next_inputs().is_some()));
            if let Some(gone) = gone {
                let gone = packet(RELAY, 3, 0, Message::Dropped(gone));
                p.receive(&gone, ms(0)).unwrap();
            }
            let got = p.finish(result(ticks, 7, &outcomes), ms(0));
            assert_eq!(got.is_ok(), want, "case {n}, {delivery:?}");
        }
    }
}

/// A hash is of the tick just run, and goes out once.
#[test]
fn a_hash_is_sent_once() {
    let (mut p, _) = player_in("racing", event());
    let hash = |ticks| StateHash { ticks, hash: 7 };
    assert_eq!(p.hash(hash(60)), Err(Violation::Report));
    p.hash(hash(0)).unwrap();
    let sent = |p: &mut Player, now| {
        let packets = p.poll(now);
        let is_it = |p: &&Packet| p.message == Message::StateHash(hash(0));
        packets.iter().filter(is_it).count()
    };
    assert_eq!([sent(&mut p, ms(1)), sent(&mut p, ms(2))], [1, 0]);
}

/// The relay is done when both have said that they know, or are gone.
#[test]
fn the_relay_stays_until_everyone_knows() {
    let (r, _) = relay_in("joining");
    assert!(!r.is_done(ms(10_000)), "lost, but not closed");
    let (mut r, _) = relay_in("closed:agreed");
    let mut told = Vec::new();
    for now in (0..5).map(|n| ms(n * 100)) {
        for (slot, p) in r.poll(now) {
            assert!(!r.is_done(now));
            if slot == 0 || now >= ms(300) {
                let answer = packet(slot, 0, p.number, Message::KeepAlive);
                r.receive(slot, &answer, now).unwrap();
            }
            told.push(p.message);
        }
    }
    assert!(told.contains(&Message::Closed(Verdict::Agreed)));
    assert!(r.is_done(ms(11_000)), "the rest can't be reached");
}

/// A player that is heard but not ready holds the others up only so long.
#[test]
fn loading_has_a_limit() {
    let (mut r, _) = relay_in("loading");
    let alive = |slot| packet(slot, 0, 1, Message::KeepAlive);
    r.poll(ms(0));
    for now in (1..60).map(|s| ms(s * 1_000)) {
        (0..2).for_each(|slot| r.receive(slot, &alive(slot), now).unwrap());
        r.poll(now);
        assert_eq!(r.phase(), RelayPhase::Loading);
    }
    r.poll(ms(60_000));
    assert_eq!(r.phase(), RelayPhase::Closed(Verdict::Silent));
}

/// What has its place in a state, but not twice, or not like this.
#[test]
fn a_second_or_a_wrong_answer_is_refused() {
    let (mut r, _) = relay_in("joining");
    let hello = Message::Hello(hello(1));
    let again = r.receive(1, &packet(1, 2, 0, hello), ms(0));
    assert_eq!(again, Err(Violation::Phase));

    let (mut r, next) = relay_in("loading");
    let ready = |race| Message::Ready(Ready { race, opening: 7 });
    let wrong = r.receive(0, &packet(0, next, 1, ready(1)), ms(0));
    assert_eq!(wrong, Err(Violation::Conflict));
    let again = ready(race(event()).digest(&RACE));
    let again = r.receive(1, &packet(1, 3, 1, again), ms(0));
    assert_eq!(again, Err(Violation::Phase));
    assert_eq!(r.phase(), RelayPhase::Loading);

    let (mut r, _) = relay_in("racing");
    let mixed = input(&[pad(0), Sample::new(&[0; 9]).unwrap()]);
    let mixed = r.receive(0, &packet(0, 0, 0, Message::Input(mixed)), ms(0));
    assert_eq!(mixed, Err(Violation::Channels));
}

/// The others' input a player takes: from the right slot, with the race's
/// channels, and 4 seconds of it while the player stands still.
#[test]
fn a_player_takes_so_much_of_the_others() {
    let peer = |slot, first_tick, samples: &[Sample]| {
        let samples = samples.to_vec();
        let input = Input {
            first_tick,
            samples,
        };
        packet(RELAY, 0, 0, Message::PeerInput(PeerInput { slot, input }))
    };
    let (mut p, _) = player_in("racing", event());
    for slot in [0, 2] {
        let got = p.receive(&peer(slot, 0, &[pad(0)]), ms(0));
        assert_eq!(got, Err(Violation::Address), "{slot}");
    }
    let mixed = [pad(0), Sample::new(&[0; 9]).unwrap()];
    let got = p.receive(&peer(1, 0, &mixed), ms(0));
    assert_eq!(got, Err(Violation::Channels));
    for first in (0..480).step_by(120) {
        p.receive(&peer(1, first, &[pad(0); 40]), ms(0)).unwrap();
    }
    let more = peer(1, 480, &[pad(0)]);
    assert_eq!(p.receive(&more, ms(0)), Err(Violation::TooFarAhead));
    p.push(pad(0)).unwrap();
    assert!(p.next_inputs().is_some() && p.next_inputs().is_some());
    assert_eq!(p.receive(&more, ms(0)), Err(Violation::TooFarAhead));
    assert!(p.next_inputs().is_some());
    p.receive(&more, ms(0)).unwrap();

    // Where its race has ended it runs nothing more.
    p.push(pad(0)).unwrap();
    p.finish(result(3, 0, &[Outcome::Finished; 2]), ms(0))
        .unwrap();
    assert_eq!(p.next_inputs(), None);
}

/// What the relay sends when: new input at once, the same again after 25 ms,
/// a keep-alive after 250 ms of nothing, and to a player that is out or knows
/// the verdict only what it has to.
#[test]
fn the_relay_sends_no_more_than_it_has_to() {
    let kinds = |r: &mut Relay, slot: u8, now| {
        let all = r.poll(ms(now));
        let to = all.iter().filter(|(to, _)| *to == slot);
        to.map(|(_, p)| json::kind(&p.message)).collect::<Vec<_>>()
    };
    let (mut r, _) = relay_in("racing");
    // Everything up to the start is received, so only input is left.
    for slot in 0..2 {
        let answer = packet(slot, 0, 2, Message::KeepAlive);
        r.receive(slot, &answer, ms(1)).unwrap();
    }
    let first = kinds(&mut r, 0, 100);
    assert_eq!(first, ["peer-input"]);
    assert!(kinds(&mut r, 0, 124).is_empty());
    assert_eq!(kinds(&mut r, 0, 125), ["peer-input"]);
    let mut has_it = packet(0, 0, 2, Message::KeepAlive);
    has_it.need_tick = 3;
    r.receive(0, &has_it, ms(126)).unwrap();
    assert!(kinds(&mut r, 0, 374).is_empty());
    assert_eq!(kinds(&mut r, 0, 375), ["keep-alive"]);

    r.remove(1, Departure::Quit, ms(376));
    assert_eq!(kinds(&mut r, 1, 376), ["dropped"]);
    let knows = packet(1, 0, 3, Message::KeepAlive);
    r.receive(1, &knows, ms(377)).unwrap();
    assert!(kinds(&mut r, 1, 900).is_empty());
    assert_eq!(kinds(&mut r, 0, 1_000), ["dropped"]);
}

/// Joining has one too, when a player's data comes too slowly.
#[test]
fn joining_has_a_limit() {
    let (mut r, _) = relay_in("joining");
    let alive = |slot| packet(slot, 0, 0, Message::KeepAlive);
    for now in [ms(7_000), ms(14_999)] {
        (0..2).for_each(|slot| r.receive(slot, &alive(slot), now).unwrap());
        r.poll(now);
        assert_eq!(r.phase(), RelayPhase::Joining);
    }
    r.poll(ms(15_000));
    assert_eq!(r.phase(), RelayPhase::Closed(Verdict::Silent));
}

/// What the caller does with a player that keeps breaking the protocol.
#[test]
fn a_player_can_be_taken_out() {
    for (from, want) in [
        ("loading", RelayPhase::Closed(Verdict::Silent)),
        ("racing", RelayPhase::Reporting),
        ("reporting", RelayPhase::Closed(Verdict::Unconfirmed)),
        ("closed:agreed", RelayPhase::Closed(Verdict::Agreed)),
    ] {
        let (mut r, _) = relay_in(from);
        r.remove(0, Departure::BadPackets, ms(0));
        assert_eq!(r.phase(), want, "{from}");
    }
    // Both, one after the other: nobody is left to report.
    let (mut r, _) = relay_in("racing");
    // Nobody is there.
    r.remove(2, Departure::Quit, ms(0));
    assert_eq!((r.phase(), r.gone().len()), (RelayPhase::Racing, 0));
    r.remove(0, Departure::BadPackets, ms(0));
    r.remove(0, Departure::Quit, ms(0));
    r.remove(1, Departure::Quit, ms(0));
    let reasons: Vec<Departure> = r.gone().iter().map(|g| g.reason).collect();
    assert_eq!(reasons, [Departure::BadPackets, Departure::Quit]);
    assert_eq!(r.phase(), RelayPhase::Closed(Verdict::NoResult));
    let stranger = packet(2, 0, 0, Message::KeepAlive);
    assert_eq!(r.receive(2, &stranger, ms(0)), Err(Violation::Address));
}

/// The input that isn't acknowledged is never more than 4 seconds, whatever
/// else goes on: who doesn't say that it has any is out.
#[test]
fn a_player_that_acknowledges_no_input_is_out() {
    let (mut r, _) = relay_in("racing");
    let last = |slot, n: u32, need_tick| {
        let first_tick = n * 3;
        let samples = vec![pad(0)];
        let input = Message::Input(Input {
            first_tick,
            samples,
        });
        Packet {
            need_tick,
            ..packet(slot, 0, 2, input)
        }
    };
    // Tick 0 is at 2 s. Both send a sample every 25 ms; player 1 has all of
    // player 0's, and player 0 says it has none.
    for n in 1..=160 {
        let now = ms(2_000 + u64::from(n) * 25);
        assert_eq!(r.phase(), RelayPhase::Racing, "{now:?}");
        for slot in 0..2 {
            let need_tick = if slot == 1 { n * 3 } else { 0 };
            r.receive(slot, &last(slot, n, need_tick), now).unwrap();
        }
        r.poll(now);
    }
    let gone = [Dropped {
        slot: 0,
        tick: 483,
        reason: Departure::Silent,
    }];
    assert_eq!((r.phase(), r.gone()), (RelayPhase::Reporting, &gone[..]));

    // The same from the other end, when the relay acknowledges nothing.
    let (mut p, _) = player_in("racing", event());
    (0..160).for_each(|_| p.push(pad(0)).unwrap());
    p.poll(ms(1));
    assert_eq!(p.phase(), PlayerPhase::Racing);
    p.push(pad(0)).unwrap();
    p.poll(ms(2));
    assert_eq!(p.phase(), PlayerPhase::Closed(End::LinkLost));
}

/// A relay whose race of `players` starts at 2 s.
fn racing_relay(players: u8) -> Relay {
    let event = Event {
        profile: Profile::Test,
        ..event()
    };
    let personas: Vec<u64> = (0..players).map(|slot| 10 + u64::from(slot)).collect();
    let mut r = Relay::new(RACE, event, &personas, ms(0)).unwrap();
    for slot in 0..players {
        let hello = packet(slot, 1, 0, Message::Hello(hello(slot)));
        r.receive(slot, &hello, ms(0)).unwrap();
    }
    r.poll(ms(0));
    let race = r.race().unwrap().digest(&RACE);
    for slot in 0..players {
        let ready = Message::Ready(Ready { race, opening: 7 });
        r.receive(slot, &packet(slot, 2, 1, ready), ms(0)).unwrap();
    }
    r.poll(ms(0));
    assert_eq!(r.phase(), RelayPhase::Racing);
    r
}

/// `count` released samples from `first_tick` on.
fn released(slot: u8, first_tick: u32, count: usize, need_tick: u32) -> Packet {
    let samples = vec![pad(0); count];
    let input = Message::Input(Input {
        first_tick,
        samples,
    });
    Packet {
        need_tick,
        ..packet(slot, 0, 2, input)
    }
}

/// Of several others a player has what it has of all of them, and can't be
/// behind on what one of them hasn't sent.
#[test]
fn the_other_that_is_furthest_behind_counts() {
    let mut r = racing_relay(3);
    r.receive(1, &released(1, 0, 2, 0), ms(0)).unwrap();
    r.receive(2, &released(2, 0, 1, 0), ms(0)).unwrap();
    r.poll(ms(0));
    let has = |need_tick| Packet {
        need_tick,
        ..packet(0, 0, 2, Message::KeepAlive)
    };
    let too_much = r.receive(0, &has(6), ms(0));
    assert_eq!(too_much, Err(Violation::Acknowledgement));
    r.receive(0, &has(3), ms(0)).unwrap();

    // Player 2 sends a sample a second: slow, and neither silent nor anyone
    // else's fault.
    let mut r = racing_relay(3);
    let mut slow = 0;
    for n in 0..200 {
        let now = ms(2_000 + u64::from(n) * 25);
        for slot in [0, 1] {
            r.receive(slot, &released(slot, n * 3, 1, slow), now)
                .unwrap();
        }
        if n % 40 == 0 {
            r.receive(2, &released(2, slow, 1, n * 3), now).unwrap();
        }
        r.poll(now);
        slow = n / 40 * 3 + 3;
        assert_eq!(r.phase(), RelayPhase::Racing, "{now:?}");
    }
}

/// The latest 64 ticks with hashes are compared, and none before.
#[test]
fn old_hashes_are_not_compared() {
    let verdict = |last: u32| {
        let mut r = racing_relay(2);
        for second in 0..32 {
            let now = ms(2_000 + u64::from(second) * 1_000);
            for slot in 0..2 {
                let more = released(slot, second * 120, 40, second * 120);
                r.receive(slot, &more, now).unwrap();
            }
            r.poll(now);
        }
        let now = ms(33_000);
        let mut say = |slot, number, message| {
            let p = packet(slot, number, 2, message);
            r.receive(slot, &p, now).unwrap();
        };
        // With the one in ready these are 64, or 65.
        for ticks in (60..=last).step_by(60) {
            say(0, 0, Message::StateHash(StateHash { ticks, hash: 9 }));
        }
        say(1, 0, Message::StateHash(StateHash { ticks: 0, hash: 8 }));
        for slot in 0..2 {
            let report = result(3_840, 9, &[Outcome::Finished; 2]);
            say(slot, 3, Message::Result(report));
        }
        r.phase()
    };
    assert_eq!(verdict(3_780), RelayPhase::Closed(Verdict::Disputed));
    assert_eq!(verdict(3_840), RelayPhase::Closed(Verdict::Agreed));
}

/// Input is sent again, and answered, after 25 ms.
#[test]
fn input_is_repeated_and_answered_in_time() {
    let one_tick = Event {
        profile: Profile::Test,
        ticks_per_sample: 1,
        ..event()
    };
    let (mut p, _) = player_in("racing", one_tick);
    let has_it = Packet {
        need_tick: 1,
        ..packet(RELAY, 0, 2, Message::KeepAlive)
    };
    let nothing_sent = p.receive(&has_it, ms(0));
    assert_eq!(nothing_sent, Err(Violation::Acknowledgement));
    p.push(pad(0)).unwrap();
    let sends = |p: &mut Player, now| {
        let is_input = |p: &Packet| matches!(p.message, Message::Input(_));
        p.poll(ms(now)).iter().any(is_input)
    };
    let sent = [0, 24, 25, 49, 50].map(|now| sends(&mut p, now));
    assert_eq!(sent, [true, false, true, false, true]);
    p.receive(&has_it, ms(51)).unwrap();
    assert!(!sends(&mut p, 200));

    // Player 0 has everything, so there is only its own input to answer.
    let mut r = racing_relay(2);
    r.receive(0, &released(0, 0, 1, 0), ms(50)).unwrap();
    let mut answers = |now| {
        let sent = r.poll(ms(now));
        let to: Vec<_> = sent.iter().filter(|(to, _)| *to == 0).collect();
        to.iter().any(|(_, p)| p.need_tick == 3)
    };
    assert_eq!([50, 74, 75].map(&mut answers), [false, false, true]);
}

/// Values that no packet can have don't get in through the API either.
#[test]
fn limits_hold_without_the_wire() {
    let sixth = place(6, &event());
    let sixth = Player::new(sixth, hello(0), None, ms(0)).err();
    assert_eq!(sixth, Some(Error::Value("slot")));
    let stranger = Player::new(place(0, &event()), hello(10), None, ms(0)).err();
    assert_eq!(stranger, Some(Error::Value("character")));

    for (tick_rate, ticks_per_sample, why) in [(120, 0, "ticks per sample"), (0, 3, "tick rate")] {
        let (mut p, _) = player_in("joining", event());
        let mut slow = race(event());
        (slow.event.tick_rate, slow.event.ticks_per_sample) = (tick_rate, ticks_per_sample);
        let got = p.receive(&packet(RELAY, 1, 1, Message::Race(slow)), ms(0));
        assert_eq!(got, Err(Violation::Limits(Error::Value(why))));
    }

    // A finish without its tick can't be sent, so it isn't taken.
    let (mut p, _) = player_in("racing", event());
    p.push(pad(0)).unwrap();
    let others = PeerInput {
        slot: 1,
        input: input(&[pad(0)]),
    };
    p.receive(&packet(RELAY, 0, 0, Message::PeerInput(others)), ms(0))
        .unwrap();
    (0..3).for_each(|_| assert!(p.next_inputs().is_some()));
    let one_too_many = result(3, 0, &[Outcome::Finished; 3]);
    assert_eq!(p.finish(one_too_many, ms(0)), Err(Violation::Report));
    let mut report = result(3, 0, &[Outcome::Finished; 2]);
    report.standings[0].finish_tick = 0;
    let why = Error::Value("finish tick");
    assert_eq!(p.finish(report, ms(0)), Err(Violation::Limits(why)));
    assert_eq!(p.phase(), PlayerPhase::Racing);
}

/// The rule by which a relay closes frames, done with the crate's tracks. No
/// relay here does it yet: this is for the rule and for [`Track::skip`].
fn close(case: &Value) -> (Vec<Frame>, [Vec<Option<u32>>; 2], Vec<Dropped>) {
    let stride: u8 = int(&case["ticks_per_sample"]);
    let rate: u64 = int(&case["tick_rate"]);
    let neutral = Sample::new(&vec![0; int(&case["channels"])]).unwrap();
    let (mut frames, mut leads, mut gone) = (Vec::new(), [vec![], vec![]], Vec::<Dropped>::new());
    let mut tracks: [Track<Sample>; 2] = std::array::from_fn(|_| Track::new(stride).unwrap());
    let mut came: [Vec<(u32, i64)>; 2] = Default::default();
    let mut fills = [0; 2];
    let deadline = |tick: u32| (u64::from(tick) * 1_000_000).div_ceil(rate) as i64;
    let most = (2 * rate).div_ceil(stride.into());

    let mut events: Vec<&Value> = list(&case["events"]).iter().collect();
    events.sort_by_key(|e| e["at"].as_i64());
    let until = json!({ "at": case["until"].as_i64().unwrap() + 1 });
    for event in events.into_iter().chain([&until]) {
        let now = event["at"].as_i64().unwrap();
        loop {
            let tick = frames.len() as u32 * u32::from(stride);
            let out = |slot: usize| gone.iter().any(|g| usize::from(g.slot) == slot);
            let left: Vec<usize> = (0..2).filter(|slot| !out(*slot)).collect();
            let there = left.iter().all(|slot| tracks[*slot].at(tick).is_some());
            if left.is_empty() || !there && deadline(tick) >= now {
                break;
            }
            let before = frames.last().copied();
            let mut closed = frame(&[], 0);
            for slot in left {
                let own = tracks[slot].at(tick).copied();
                let last = before.map_or(Some(neutral), |f: Frame| f.samples[slot]);
                closed.samples[slot] = own.or(last);
                let at = came[slot].iter().find(|(t, _)| *t == tick);
                leads[slot].push(at.map(|(_, at)| (deadline(tick) - at) as u32));
                fills[slot] = if own.is_some() { 0 } else { fills[slot] + 1 };
                if own.is_none() {
                    closed.filled |= 1 << slot;
                }
                if fills[slot] == most {
                    gone.push(Dropped {
                        slot: slot as u8,
                        tick: tick + u32::from(stride),
                        reason: Departure::Silent,
                    });
                }
                tracks[slot].skip(tick + u32::from(stride));
            }
            frames.push(closed);
        }
        let Some(slot) = event["slot"].as_u64().map(|s| s as usize) else {
            continue;
        };
        if event["quit"] == true {
            gone.push(Dropped {
                slot: slot as u8,
                tick: frames.len() as u32 * u32::from(stride),
                reason: Departure::Quit,
            });
            continue;
        }
        let next = tracks[slot].next();
        let samples = json::samples(&event["samples"]);
        tracks[slot]
            .accept(int(&event["first_tick"]), &samples, MAX_TICK)
            .unwrap();
        let new = (next..tracks[slot].next()).step_by(stride.into());
        came[slot].extend(new.map(|tick| (tick, now)));
    }
    (frames, leads, gone)
}

#[test]
fn frames_close_by_the_rule() {
    let file = json::file(include_str!("fixtures/times.json"));
    for case in list(&file["closings"]) {
        let (frames, leads, gone) = close(case);
        let told = json!({
            "frames": frames.iter().map(json::frame).collect::<Vec<_>>(),
            "leads": leads,
            "dropped": gone.iter().map(json::dropped).collect::<Vec<_>>(),
        });
        for key in ["frames", "leads", "dropped"] {
            assert_eq!(told[key], case[key], "{}: {key}", case["why"]);
        }
        // What was closed is what a player takes.
        let event = Event {
            profile: Profile::Test,
            delivery: Delivery::Framed,
            tick_rate: int(&case["tick_rate"]),
            ticks_per_sample: int(&case["ticks_per_sample"]),
            channels: int(&case["channels"]),
            ..event()
        };
        let (mut p, mut next) = player_in("racing", event);
        for gone in gone {
            p.receive(&packet(RELAY, next, 2, Message::Dropped(gone)), ms(1))
                .unwrap_or_else(|e| panic!("{}: {e}", case["why"]));
            next += 1;
        }
        let mut ran = 0;
        for (n, frames) in (0..).zip(frames.chunks(16)) {
            let frames = Frames {
                first_tick: n * 16 * int::<u32>(&case["ticks_per_sample"]),
                lead: None,
                frames: frames.to_vec(),
            };
            p.receive(&packet(RELAY, 0, 2, Message::Frames(frames)), ms(1))
                .unwrap_or_else(|e| panic!("{}: {e}", case["why"]));
            ran += std::iter::from_fn(|| p.next_inputs()).count();
        }
        assert_eq!(ran, frames.len() * int::<usize>(&case["ticks_per_sample"]));
    }
}

#[test]
fn the_relay_only_forwards_so_far() {
    let framed = Event {
        delivery: Delivery::Framed,
        ..event()
    };
    let new = |event, personas: &[u64]| Relay::new(RACE, event, personas, ms(0)).err();
    assert_eq!(new(framed, &[1, 2]), Some(Error::Value("delivery")));
    assert_eq!(new(event(), &[1]), Some(Error::Value("players")));
    assert_eq!(new(event(), &[1, 1]), Some(Error::Value("persona")));
    assert_eq!(new(event(), &[1, 2, 3]), Some(Error::Value("players")));
    assert_eq!(new(event(), &[1, 2]), None);
}
