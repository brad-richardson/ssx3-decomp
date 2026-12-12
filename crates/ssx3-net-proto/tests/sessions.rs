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

fn play_player(script: &Value) {
    let (race, slot) = (array(&script["race"]), int(&script["slot"]));
    let hello = json::read_hello(&script["hello"]);
    let mut player = Player::new(race, slot, hello, None, ms(0));
    for step in list(&script["steps"]) {
        let now = ms(int(&step["at"]));
        let act = &step["do"];
        let got = match step["receive"]["hex"].as_str() {
            Some(_) => {
                let p = Packet::decode(&bytes(&step["receive"]["hex"])).unwrap();
                player.receive(&p, now)
            }
            None => match text(&act["action"]) {
                "nothing" => Ok(()),
                "loaded" => {
                    player.loaded(wide(&act["opening"]), now);
                    Ok(())
                }
                "refuse" => {
                    player.refuse(json::named(&act["why"], &[Mismatch::Event]), now);
                    Ok(())
                }
                "quit" => {
                    player.quit(now);
                    Ok(())
                }
                "finish" => player.finish(report(&act["report"]), now),
                other => panic!("{other}"),
            },
        };
        let sent = player.poll(now);
        let got = json!([outcome(got), player_phase(&player), control(&sent)]);
        let want = json!([step["result"], step["phase"], step["sending"]]);
        assert_eq!(got, want, "{} at {now:?}", script["name"]);
    }
}

fn play_relay(script: &Value) {
    let personas: Vec<u64> = list(&script["personas"]).iter().map(wide).collect();
    let event = json::read_event(&script["event"]);
    let mut relay = Relay::new(array(&script["race"]), event, &personas, ms(0)).unwrap();
    for step in list(&script["steps"]) {
        let now = ms(int(&step["at"]));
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
        assert_eq!(got, want, "{} at {now:?}", script["name"]);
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
    let mut samples = [None; MAX_PLAYERS as usize];
    samples[..2].fill(Some(pad(0)));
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
            lead: 0,
            frames: vec![Frame { samples, filled: 0 }],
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
    let mut p = Player::new(RACE, 0, hello(0), None, ms(0));
    let get = |p: &mut Player, number, message| {
        p.poll(ms(0));
        p.receive(&packet(RELAY, number, 1, message), ms(0))
            .unwrap();
    };
    if phase == "joining" {
        p.poll(ms(0));
        return (p, 1);
    }
    get(&mut p, 1, Message::Race(race(event)));
    match phase {
        "loading" => return (p, 2),
        "leaving" => {
            p.quit(ms(0));
            return (p, 2);
        }
        _ => p.loaded(0, ms(0)),
    }
    if phase == "ready" {
        return (p, 2);
    }
    get(&mut p, 2, Message::Start(Start { at: 0 }));
    if phase == "racing" {
        return (p, 3);
    }
    let quit = Dropped {
        slot: 1,
        tick: 0,
        reason: Departure::Quit,
    };
    get(&mut p, 3, Message::Dropped(quit));
    p.finish(result(0, 0, &[Outcome::Riding, Outcome::Quit]), ms(0))
        .unwrap();
    (p, 4)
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
            ["-", "loading", "-", "-", "-", "loading", "-", end],
        ),
        (
            "ready",
            ["-", "-", "racing", "ready", "-", "ready", "-", end],
        ),
        (
            "racing",
            ["-", "-", "-", "racing", "-", "racing", "racing", end],
        ),
        // The other player is out already.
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
        r.receive(slot, &packet(slot, number, 0, message), ms(0))
            .unwrap();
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
    if phase != "racing" {
        let report = Message::Result(result(3, 7, &[Outcome::Finished; 2]));
        get(&mut r, 1, 3, report);
    }
    if phase == "closed:agreed" {
        let report = Message::Result(result(3, 7, &[Outcome::Finished; 2]));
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
            let got = r.receive(0, &packet(0, number, 0, message.clone()), ms(0));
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
type Cut = fn(Duration, Way) -> bool;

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
        if (self.cut)(now, way) || self.dice.below(100) < self.loss {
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
    fn new(slot: u8, idle: bool) -> Game {
        let player = Player::new(RACE, slot, hello(slot), None, ms(0));
        Game {
            player,
            ahead: 12,
            read: 0,
            idle,
            inputs: Vec::new(),
            hash: 0,
            stalled: 0,
        }
    }

    /// Run what is due at `now` of a race that is `length` ticks long.
    fn run(&mut self, slot: u8, now: Duration, length: u32) {
        if self.player.phase() == PlayerPhase::Loading && now >= ms(300) {
            self.player.loaded(7, now);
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
                self.player.hash(StateHash { ticks, hash });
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
        cut: |_, _| false,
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
        trial.event,
        &[10, 11, 12][..usize::from(trial.players)],
        ms(0),
    )
    .unwrap();
    let game = |slot| Game::new(slot, trial.idle);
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
    let cut: Cut = |now, way| now < ms(5_000) && way == Way::Up(1);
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
    let cut: Cut = |now, way| {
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
        |now, way| now >= ms(4_000) && matches!(way, Way::Up(1) | Way::Down(1)),
        |now, way| now >= ms(4_000) && way == Way::Up(1),
        |now, way| now >= ms(4_000) && way == Way::Down(1),
        // 2.1 s, then it is there again.
        |now, way| {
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
    let cut: Cut = |now, _| (ms(7_300)..ms(8_900)).contains(&now);
    assert!((ms(7_300)..ms(8_000)).contains(&clean.at), "{:?}", clean.at);
    let e = play(Trial {
        cut,
        ..trial(3, 0, 600)
    });
    assert_eq!(e.relay.phase(), RelayPhase::Closed(Verdict::Agreed));
    assert!(e.at > ms(8_900), "{:?}", e.at);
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
/// goes on without a player that left.
#[test]
fn frames_are_the_only_input_there_is() {
    let framed = Event {
        delivery: Delivery::Framed,
        ..event()
    };
    let (mut p, _) = player_in("racing", framed);
    p.push(pad(5)).unwrap();
    assert_eq!(p.next_inputs(), None, "its own sample is not official");
    let mut first = Inputs::default();
    (first[0], first[1]) = (Some(pad(0)), Some(pad(7)));
    let mut second = Inputs::default();
    second[0] = Some(pad(5));
    let frames = Message::Frames(Frames {
        first_tick: 0,
        lead: -20,
        frames: vec![
            Frame {
                samples: first,
                filled: 1,
            },
            Frame {
                samples: second,
                filled: 0,
            },
        ],
    });
    p.receive(&packet(RELAY, 0, 2, frames.clone()), ms(1))
        .unwrap();
    p.receive(&packet(RELAY, 0, 2, frames), ms(2)).unwrap();
    let gone = Dropped {
        slot: 1,
        tick: 3,
        reason: Departure::Silent,
    };
    p.receive(&packet(RELAY, 3, 2, Message::Dropped(gone)), ms(3))
        .unwrap();
    assert_eq!((p.lead(), p.ends_at()), (Some(-20), None));
    let sent = p.poll(ms(4));
    assert!(sent.iter().all(|p| p.need_tick == 6), "{sent:?}");
    let run: Vec<Inputs> = std::iter::from_fn(|| p.next_inputs()).collect();
    assert_eq!(run, [first, first, first, second, second, second]);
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
        Player::new(RACE, slot, hello, Some(block), ms(0))
    };
    let right = |slot: u8| with_block(slot, Loadout::of_block(&blocks[usize::from(slot)]));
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
    let mut players = [right(0), with_block(1, Loadout::Block(1))];
    let refused = Verdict::Refused(Mismatch::PlayerData);
    assert_eq!(settle(&mut players), RelayPhase::Closed(refused));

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
            let piece = Message::PlayerData(piece);
            p.receive(&packet(RELAY, number, 1, piece), ms(0)).unwrap();
        }
        assert_eq!(p.phase(), want);
    }
    let (mut p, next) = player_in("loading", event.clone());
    for (n, slot, piece, why) in [
        (0, 0, 0, Violation::Address),
        (1, 2, 0, Violation::Address),
        (2, 1, 1, Violation::Conflict),
    ] {
        let piece = PlayerData::split(slot, &blocks[1]).remove(piece);
        let got = p.receive(
            &packet(RELAY, next + n, 0, Message::PlayerData(piece)),
            ms(0),
        );
        assert_eq!(got, Err(why));
    }
}

/// Tick 0 is at the same moment for a player whatever time the packet took,
/// when the way there and back are alike, and also when it has passed.
#[test]
fn the_start_is_one_moment() {
    let relay_clock = u32::MAX - 500_000;
    for (way, late) in [(0, 0), (40, 0), (40, 1_970), (40, 3_000)] {
        let (mut p, _) = player_in("ready", event());
        // The player sent at 100 ms; the relay answered `late` ms after it
        // came, on its own clock, and had decided on a start 1 s away.
        let echo = Echo {
            sent: 100_000,
            held: late * 1_000,
        };
        let start = Message::Start(Start {
            at: relay_clock.wrapping_add(1_000_000),
        });
        let start = Packet {
            sent: relay_clock.wrapping_add(late * 1_000),
            echo: Some(echo),
            ..packet(RELAY, 2, 2, start)
        };
        p.poll(ms(100));
        let now = ms(u64::from(100 + 2 * way + late));
        p.receive(&start, now).unwrap();
        let want = ms(u64::from(100 + way + 1_000));
        assert_eq!(p.start(), Some(want), "{way} {late}");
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
        (
            3,
            [Finished, Quit, Riding],
            gone(0, Departure::Quit),
            false,
            true,
        ),
    ];
    for (n, (ticks, outcomes, gone, forwarded, framed)) in cases.into_iter().enumerate() {
        for (delivery, want) in [(Delivery::Forwarded, forwarded), (Delivery::Framed, framed)] {
            let event = Event {
                delivery,
                ..computers.clone()
            };
            let (mut p, _) = player_in("racing", event);
            p.push(pad(1)).unwrap();
            let samples = [Some(pad(1)), Some(pad(1)), None, None, None, None];
            let others = match delivery {
                Delivery::Forwarded => Message::PeerInput(PeerInput {
                    slot: 1,
                    input: input(&[pad(1)]),
                }),
                Delivery::Framed => Message::Frames(Frames {
                    first_tick: 0,
                    lead: 0,
                    frames: vec![Frame { samples, filled: 0 }],
                }),
            };
            p.receive(&packet(RELAY, 0, 0, others), ms(0)).unwrap();
            (0..ticks).for_each(|_| assert!(p.next_inputs().is_some()));
            if let Some(gone) = gone {
                let gone = packet(RELAY, 3, 0, Message::Dropped(gone));
                p.receive(&gone, ms(0)).unwrap();
            }
            let got = p.finish(result(ticks, 0, &outcomes), ms(0));
            assert_eq!(got.is_ok(), want, "case {n}, {delivery:?}");
        }
    }
}

/// Equal reports don't make up for hashes that differed on the way, and the
/// relay doesn't stop the race for them.
#[test]
fn hashes_that_differ_once_are_a_dispute() {
    let long = Message::Input(input(&vec![pad(0); 20]));
    let hash = |hash| Message::StateHash(StateHash { ticks: 60, hash });
    for (second, want) in [(5, Verdict::Agreed), (6, Verdict::Disputed)] {
        let (mut r, _) = relay_in("racing");
        for (slot, value) in [(0, 5), (1, second)] {
            r.receive(slot, &packet(slot, 0, 0, long.clone()), ms(1_900))
                .unwrap();
            let early = r.receive(slot, &packet(slot, 0, 0, hash(value)), ms(1_900));
            assert_eq!(early.is_err(), slot == 0, "before the other's input");
            if slot == 1 {
                let first = packet(0, 0, 0, hash(5));
                r.receive(0, &first, ms(1_900)).unwrap();
            }
        }
        assert_eq!(r.phase(), RelayPhase::Racing);
        for slot in 0..2 {
            let report = Message::Result(result(60, 9, &[Outcome::Finished; 2]));
            r.receive(slot, &packet(slot, 3, 0, report), ms(2_500))
                .unwrap();
        }
        assert_eq!(r.phase(), RelayPhase::Closed(want));
    }
    let (mut p, _) = player_in("racing", event());
    p.hash(StateHash { ticks: 60, hash: 5 });
    let sent = |p: &mut Player, now| {
        let packets = p.poll(now);
        packets.iter().filter(|p| p.message == hash(5)).count()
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
    let wrong = r.receive(0, &packet(0, next, 0, ready(1)), ms(0));
    assert_eq!(wrong, Err(Violation::Conflict));
    let again = ready(race(event()).digest(&RACE));
    let again = r.receive(1, &packet(1, 3, 0, again), ms(0));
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
    for now in 0..3 {
        for (slot, p) in r.poll(ms(now)) {
            let answer = packet(slot, 0, p.number, Message::KeepAlive);
            r.receive(slot, &answer, ms(now)).unwrap();
        }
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
    r.remove(0, Departure::BadPackets, ms(0));
    r.remove(0, Departure::Quit, ms(0));
    r.remove(1, Departure::Quit, ms(0));
    let reasons: Vec<Departure> = r.gone().iter().map(|g| g.reason).collect();
    assert_eq!(reasons, [Departure::BadPackets, Departure::Quit]);
    assert_eq!(r.phase(), RelayPhase::Closed(Verdict::NoResult));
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
