//! The fixtures' JSON, read and compared with the crate's types. The files
//! are a copy of `spec/fixtures` of the specification's repository, where a
//! separate program writes them; they are not edited here.
#![allow(dead_code)]

use serde_json::{json, Map, Value};
use ssx3_net_proto::*;

pub fn file(text: &str) -> Value {
    let file: Value = serde_json::from_str(text).unwrap();
    assert_eq!(file["version"], VERSION);
    file
}

pub fn list(v: &Value) -> &[Value] {
    v.as_array().unwrap()
}

pub fn text(v: &Value) -> &str {
    v.as_str().unwrap()
}

pub fn int<T: TryFrom<u64, Error: std::fmt::Debug>>(v: &Value) -> T {
    T::try_from(v.as_u64().unwrap()).unwrap()
}

pub fn bytes(v: &Value) -> Vec<u8> {
    let hex = text(v);
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

pub fn array<const N: usize>(v: &Value) -> [u8; N] {
    bytes(v).try_into().unwrap()
}

/// A 64-bit number, which the files have as text.
pub fn wide(v: &Value) -> u64 {
    u64::from_str_radix(text(v).strip_prefix("0x").unwrap(), 16).unwrap()
}

pub fn sample(v: &Value) -> Sample {
    let values: Vec<u8> = list(v).iter().map(int).collect();
    Sample::new(&values).unwrap()
}

pub fn samples(v: &Value) -> Vec<Sample> {
    list(v).iter().map(sample).collect()
}

/// The name of a variant as the files write it: `BigAir` is `big-air`.
pub fn name(variant: impl std::fmt::Debug) -> String {
    let mut out = String::new();
    for c in format!("{variant:?}").chars() {
        if c.is_uppercase() && !out.is_empty() {
            out.push('-');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

/// The one of `all` with that name.
pub fn named<T: Copy + std::fmt::Debug>(v: &Value, all: &[T]) -> T {
    *all.iter().find(|t| name(t) == text(v)).unwrap()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn wide_text(v: u64) -> String {
    format!("{v:#018x}")
}

fn join(a: Value, b: Value) -> Value {
    let (Value::Object(a), Value::Object(b)) = (a, b) else {
        panic!("two objects")
    };
    Value::Object(a.into_iter().chain(b).collect::<Map<_, _>>())
}

fn identity(i: &Identity) -> Value {
    json!({
        "simulation": hex(&i.simulation),
        "content": hex(&i.content),
        "settings": wide_text(i.settings),
    })
}

fn pick(p: &Pick) -> Value {
    let loadout = match p.loadout {
        Loadout::Preset(n) => json!({ "preset": n }),
        Loadout::Block(hash) => json!({ "block": wide_text(hash) }),
    };
    json!({ "character": p.character, "loadout": loadout })
}

pub fn read_hello(v: &Value) -> Hello {
    let loadout = match &v["loadout"]["preset"] {
        Value::Null => Loadout::Block(wide(&v["loadout"]["block"])),
        number => Loadout::Preset(int(number)),
    };
    Hello {
        identity: Identity {
            simulation: array(&v["simulation"]),
            content: array(&v["content"]),
            settings: wide(&v["settings"]),
        },
        fast_math: v["fast_math"].as_bool().unwrap(),
        pick: Pick {
            character: int(&v["character"]),
            loadout,
        },
    }
}

pub fn read_assignment(race: [u8; 16], v: &Value) -> Assignment {
    Assignment {
        race,
        slot: int(&v["slot"]),
        persona: wide(&v["persona"]),
        profile: named(&v["profile"], &[Profile::Play, Profile::Test]),
        ranked: v["ranked"].as_bool().unwrap(),
        delivery: named(&v["delivery"], &[Delivery::Forwarded, Delivery::Framed]),
    }
}

/// Samples by slot, as an object with the slots as its keys.
pub fn inputs(v: &Value) -> Inputs {
    let mut all = Inputs::default();
    for (slot, values) in v.as_object().unwrap() {
        all[slot.parse::<usize>().unwrap()] = Some(sample(values));
    }
    all
}

pub fn read_event(v: &Value) -> Event {
    let random: Vec<u32> = list(&v["random"]).iter().map(int).collect();
    Event {
        profile: named(&v["profile"], &[Profile::Play, Profile::Test]),
        delivery: named(&v["delivery"], &[Delivery::Forwarded, Delivery::Framed]),
        tick_rate: int(&v["tick_rate"]),
        ticks_per_sample: int(&v["ticks_per_sample"]),
        channels: int(&v["channels"]),
        course: int(&v["course"]),
        mode: named(&v["mode"], &[Mode::Race, Mode::RivalTime]),
        rules: int(&v["rules"]),
        ranked: v["ranked"].as_bool().unwrap(),
        difficulty: int(&v["difficulty"]),
        cpus: list(&v["cpus"]).iter().map(int).collect(),
        random: random.try_into().unwrap(),
    }
}

pub fn race(r: &Race) -> Value {
    let e = &r.event;
    let human = |h: &Human| join(json!({ "persona": wide_text(h.persona) }), pick(&h.pick));
    join(
        identity(&r.identity),
        json!({
            "profile": name(e.profile),
            "delivery": name(e.delivery),
            "tick_rate": e.tick_rate,
            "ticks_per_sample": e.ticks_per_sample,
            "channels": e.channels,
            "course": e.course,
            "mode": name(e.mode),
            "rules": e.rules,
            "ranked": e.ranked,
            "difficulty": e.difficulty,
            "cpus": e.cpus,
            "random": e.random,
            "humans": r.humans.iter().map(human).collect::<Vec<_>>(),
        }),
    )
}

fn input(i: &Input) -> Value {
    let samples: Vec<&[u8]> = i.samples.iter().map(Sample::values).collect();
    json!({ "first_tick": i.first_tick, "samples": samples })
}

pub fn dropped(m: &Dropped) -> Value {
    json!({ "slot": m.slot, "tick": m.tick, "reason": name(m.reason) })
}

pub fn frame(f: &Frame) -> Value {
    let there = (f.samples.iter().enumerate()).filter_map(|(i, s)| Some((i, s.as_ref()?)));
    let samples: Map<_, _> = there
        .map(|(i, s)| (i.to_string(), json!(s.values())))
        .collect();
    let filled: Vec<u8> = (0..8).filter(|i| f.filled >> i & 1 != 0).collect();
    json!({ "samples": samples, "filled": filled })
}

fn frames(m: &Frames) -> Value {
    let frames: Vec<Value> = m.frames.iter().map(frame).collect();
    json!({ "first_tick": m.first_tick, "lead": m.lead, "frames": frames })
}

fn state(s: &StateHash) -> Value {
    json!({ "ticks": s.ticks, "hash": wide_text(s.hash) })
}

pub fn verdict(v: &Verdict) -> Value {
    match v {
        Verdict::Refused(why) => json!({ "verdict": "refused", "why": name(why) }),
        v => json!({ "verdict": name(v) }),
    }
}

/// The message's name in the files, and its fields.
fn message(m: &Message) -> (&'static str, Value) {
    match m {
        Message::Hello(m) => {
            let game = join(identity(&m.identity), pick(&m.pick));
            ("hello", join(game, json!({ "fast_math": m.fast_math })))
        }
        Message::Refuse(why) => ("refuse", json!({ "why": name(why) })),
        Message::PlayerData(m) => (
            "player-data",
            json!({ "slot": m.slot, "piece": m.piece, "bytes": hex(&m.bytes) }),
        ),
        Message::Race(m) => ("race", race(m)),
        Message::Ready(m) => (
            "ready",
            json!({ "race": wide_text(m.race), "opening": wide_text(m.opening) }),
        ),
        Message::Start(m) => ("start", json!({ "at": m.at })),
        Message::Input(m) => ("input", input(m)),
        Message::PeerInput(m) => (
            "peer-input",
            join(json!({ "slot": m.slot }), input(&m.input)),
        ),
        Message::Frames(m) => ("frames", frames(m)),
        Message::StateHash(m) => ("state-hash", state(m)),
        Message::KeepAlive => ("keep-alive", json!({})),
        Message::Quit => ("quit", json!({})),
        Message::Dropped(m) => (
            "dropped",
            json!({ "slot": m.slot, "tick": m.tick, "reason": name(m.reason) }),
        ),
        Message::Result(m) => {
            let standing = |s: &Standing| {
                json!({
                    "outcome": name(s.outcome),
                    "finish_tick": s.finish_tick,
                    "score": s.score,
                })
            };
            let standings: Vec<Value> = m.standings.iter().map(standing).collect();
            (
                "result",
                join(state(&m.state), json!({ "standings": standings })),
            )
        }
        Message::Closed(v) => ("closed", verdict(v)),
    }
}

pub fn kind(m: &Message) -> &'static str {
    message(m).0
}

pub fn packet(p: &Packet) -> Value {
    let (kind, message) = message(&p.message);
    json!({
        "race": hex(&p.race),
        "sender": p.sender,
        "number": p.number,
        "received": p.received,
        "need_tick": p.need_tick,
        "sent": p.sent,
        "echo": p.echo.map(|e| json!({ "sent": e.sent, "held": e.held })),
        "kind": kind,
        "message": message,
    })
}
