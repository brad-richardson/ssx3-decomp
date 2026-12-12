//! The protocol's bytes, hashes and input rules, against the fixtures.

mod json;

use json::{array, bytes, int, list, name, samples, text, wide};
use serde_json::Value;
use ssx3_net_proto::*;

fn packets() -> Value {
    json::file(include_str!("fixtures/packets.json"))
}

fn hex_of(packets: &Value, wanted: &str) -> Vec<u8> {
    let found = list(&packets["packets"])
        .iter()
        .find(|p| p["name"] == wanted);
    bytes(&found.unwrap()["hex"])
}

#[test]
fn every_packet_has_its_bytes_both_ways() {
    let file = packets();
    for case in list(&file["packets"]) {
        let packet = Packet::decode(&bytes(&case["hex"])).unwrap();
        assert_eq!(json::packet(&packet), case["packet"]);
        assert_eq!(packet.encode(), Ok(bytes(&case["hex"])), "{packet:?}");
    }
}

/// The numbers of the messages, so that none is missing above.
#[test]
fn the_fixtures_have_every_message() {
    let file = packets();
    let kinds = list(&file["packets"]).iter().map(|p| bytes(&p["hex"])[6]);
    let kinds: std::collections::BTreeSet<u8> = kinds.collect();
    let all = (0x01..=0x06).chain(0x10..=0x14).chain(0x20..=0x23);
    assert_eq!(kinds, all.collect());
}

#[test]
fn what_is_not_a_packet_is_refused_for_its_reason() {
    for case in list(&packets()["invalid"]) {
        let got = match Packet::decode(&bytes(&case["hex"])) {
            Err(Error::Length) => "length",
            Err(Error::Magic) => "magic",
            Err(Error::Version(_)) => "version",
            Err(Error::Kind(_)) => "kind",
            Err(Error::Sender(_)) => "sender",
            Err(Error::Value(_)) => "value",
            Ok(_) => "accepted",
        };
        assert_eq!(got, case["error"], "{}", case["name"]);
    }
}

#[test]
fn a_cut_packet_is_refused() {
    for case in list(&packets()["packets"]) {
        let bytes = bytes(&case["hex"]);
        for end in 0..bytes.len() {
            let cut = Packet::decode(&bytes[..end]);
            assert!(cut.is_err(), "{} cut at {end}", case["name"]);
        }
    }
}

/// Whatever is accepted is written back as the same bytes, so two decoders
/// can't read one packet differently. Every bit of every packet is turned,
/// and every byte of the small ones has every value.
#[test]
fn what_is_accepted_is_written_back_the_same() {
    let mut accepted = 0;
    for case in list(&packets()["packets"]) {
        let mut bytes = bytes(&case["hex"]);
        for at in 0..bytes.len() {
            let was = bytes[at];
            let values: Vec<u8> = match bytes.len() {
                0..=200 => (0..=255).collect(),
                _ => (0..8).map(|bit| was ^ 1 << bit).collect(),
            };
            for value in values {
                bytes[at] = value;
                if let Ok(p) = Packet::decode(&bytes) {
                    accepted += 1;
                    assert_eq!(p.encode().as_ref(), Ok(&bytes), "{} {at}", case["name"]);
                }
            }
            bytes[at] = was;
        }
    }
    assert!(accepted > 10_000, "{accepted}");
}

/// A packet that can't be read can't be written either.
#[test]
fn what_is_outside_the_limits_is_not_written() {
    let file = packets();
    let race = Packet::decode(&hex_of(&file, "race")).unwrap();
    let with = |message| Packet {
        message,
        ..race.clone()
    };
    let Message::Race(good) = &race.message else {
        panic!()
    };
    let mut slow = good.clone();
    slow.event.tick_rate = 60;
    let slow = with(Message::Race(slow)).encode();
    assert_eq!(slow, Err(Error::Value("tick rate")));
    let from_a_player = Packet {
        sender: 0,
        ..race.clone()
    };
    assert_eq!(from_a_player.encode(), Err(Error::Sender(0)));
    // The lead that stands for none is none.
    let frames = Frames {
        first_tick: 0,
        lead: Some(u32::MAX),
        frames: vec![Frame {
            samples: [Some(Sample::new(&[0]).unwrap()); MAX_PLAYERS as usize],
            filled: 0,
        }],
    };
    let from_the_relay = Packet {
        sender: RELAY,
        number: 0,
        message: Message::Frames(frames),
        ..from_a_player
    };
    assert_eq!(from_the_relay.encode(), Err(Error::Value("lead")));
    assert!(with(Message::Start(Start { at: 0 })).encode().is_ok());
    let unnumbered = with(Message::KeepAlive).encode();
    assert_eq!(unnumbered, Err(Error::Value("control number")));
}

/// The protocol's own numbers: changing one needs a new [`VERSION`].
#[test]
fn the_protocols_numbers() {
    assert_eq!((VERSION, MAX_PACKET, HEADER_BYTES), (1, 1176, 42));
    assert_eq!((MAX_TICK, MAX_PLAYERS), (16_777_215, 6));
    assert_eq!((MAX_SAMPLES, HASH_EVERY), (64, 60));
    let ms = |d: std::time::Duration| d.as_millis();
    assert_eq!(
        [
            ms(CONTROL_REPEAT),
            ms(INPUT_REPEAT),
            ms(KEEP_ALIVE),
            ms(LINK_LIMIT)
        ],
        [100, 25, 250, 10_000]
    );
    assert_eq!(
        [
            ms(JOIN_LIMIT),
            ms(LOAD_LIMIT),
            ms(START_WAIT),
            ms(REPORT_LIMIT)
        ],
        [15_000, 60_000, 2_000, 10_000]
    );
    let input = [ms(SILENCE_LIMIT), ms(INPUT_AHEAD), ms(WINDOW)];
    assert_eq!(input, [2_000, 1_000, 4_000]);
}

#[test]
fn input_is_taken_by_the_rules() {
    let file = json::file(include_str!("fixtures/input.json"));
    let mut track = Track::new(int(&file["ticks_per_sample"])).unwrap();
    let limit = int(&file["limit"]);
    for step in list(&file["steps"]) {
        let got = track.accept(int(&step["first_tick"]), &samples(&step["samples"]), limit);
        let got = match got {
            Ok(true) => "new".to_string(),
            Ok(false) => "nothing".to_string(),
            Err(e) => name(e),
        };
        assert_eq!(got, step["result"], "{}", step["why"]);
        assert_eq!(track.next(), int::<u32>(&step["next"]), "{}", step["why"]);
    }
    let mut track = Track::new(int(&file["ticks_per_sample"])).unwrap();
    for step in list(&file["settled"]) {
        if let Some(tick) = step["forget"].as_u64() {
            track.forget(tick as u32);
        } else if let Some(tick) = step["skip"].as_u64() {
            track.skip(tick as u32);
        } else {
            let got = track.accept(int(&step["first_tick"]), &samples(&step["samples"]), limit);
            let got = match got {
                Ok(true) => "new".to_string(),
                Ok(false) => "nothing".to_string(),
                Err(e) => name(e),
            };
            assert_eq!(got, step["result"], "{}", step["why"]);
        }
        assert_eq!(track.next(), int::<u32>(&step["next"]), "{}", step["why"]);
    }
}

/// Two seconds at 120 Hz, four times the game's own ring, can be sent again.
#[test]
fn a_track_keeps_what_it_is_not_told_to_forget() {
    let one = |n: u8| Sample::new(&[n]).unwrap();
    let mut track = Track::new(3).unwrap();
    (0..80).for_each(|n| track.push(one(n)).unwrap());
    assert_eq!(track.next(), 240);
    track.forget(8);
    let (first, kept) = track.from(0);
    assert_eq!((first, kept.count()), (6, 78));
    assert_eq!(track.at(5), None);
    assert_eq!(track.at(6), Some(&one(2)));
    assert_eq!(track.at(239), Some(&one(79)));
    assert_eq!(track.at(240), None);
    let (first, kept) = track.from(200);
    assert_eq!((first, kept.copied().next()), (198, Some(one(66))));
    // What is no longer kept can't be compared, and is no news either.
    assert_eq!(track.accept(0, &[one(9)], 1_000), Ok(false));
    track.forget(1_000);
    assert_eq!((track.next(), track.at(239)), (240, None));

    let mut each = Track::default();
    each.push(one(0)).unwrap();
    assert_eq!(each.next(), 1);
}

#[test]
fn no_input_reaches_past_the_last_tick() {
    let one = Sample::new(&[0]).unwrap();
    let mut track = Track::new(8).unwrap();
    let last = MAX_TICK - 15;
    assert_eq!(track.accept(last, &[one], u32::MAX), Ok(false), "a gap");
    let past = track.accept(last, &[one; 2], u32::MAX);
    assert_eq!(past, Err(Violation::TooFarAhead));
    // Its own neither: from here one more fits.
    track.skip(last);
    assert_eq!(track.push(one), Ok(()));
    assert_eq!(track.push(one), Err(Violation::TooFarAhead));
    assert_eq!(track.next(), last + 8);

    // The last tick there is can be the end.
    let mut track = Track::new(3).unwrap();
    track.skip(MAX_TICK - 3);
    assert_eq!(track.push(one), Ok(()));
    assert_eq!(track.next(), MAX_TICK);
    assert_eq!(track.push(one), Err(Violation::TooFarAhead));

    let without_ticks = Track::<Sample>::new(0).err();
    assert_eq!(without_ticks, Some(Error::Value("ticks per sample")));
    assert!(Track::<Sample>::new(9).is_err());
}

/// The oldest samples go first, and as many as fit to the byte.
#[test]
fn a_packet_takes_the_samples_that_fit() {
    let track = |ticks, all: &[Sample]| {
        let mut track = Track::new(ticks).unwrap();
        all.iter().for_each(|s| track.push(*s).unwrap());
        track
    };
    let packet = |track: &Track<Sample>, tick| {
        let size = |sender, message| {
            let packet = Packet {
                race: [0; 16],
                sender,
                number: 0,
                received: 0,
                need_tick: 0,
                sent: 0,
                echo: None,
                message,
            };
            packet.encode().unwrap().len()
        };
        let own = Input::of(track, tick);
        let PeerInput { input, .. } = PeerInput::of(0, track, tick);
        assert_eq!(own.first_tick, input.first_tick);
        let counts = [own.samples.len(), input.samples.len()];
        let peer = Message::PeerInput(PeerInput { slot: 0, input });
        (counts, [size(0, Message::Input(own)), size(RELAY, peer)])
    };
    let dense = |n: u8| Sample::new(&[n + 1; CHANNELS]).unwrap();
    let hundred: Vec<Sample> = (0..100).map(dense).collect();
    let all = track(1, &hundred);
    assert_eq!(packet(&all, 0), ([40; 2], [1167, 1168]));
    assert_eq!(packet(&all, 95), ([5; 2], [187, 188]));
    // 9 bytes are left after 40 of these, and 8 next to a slot.
    for (pressed, times, counts, sizes) in [
        (4, 1, [41, 41], [1175, 1176]),
        (4, 2, [42, 41], [1176, 1176]),
        (5, 1, [41, 40], [1176, 1168]),
        (6, 1, [40, 40], [1167, 1168]),
    ] {
        let mut last = [0; CHANNELS];
        last[..pressed].fill(1);
        let last = Sample::new(&last).unwrap();
        let all = track(1, &[&hundred[..40], &vec![last; times]].concat());
        assert_eq!(packet(&all, 0), (counts, sizes));
    }
    // One that repeats is a single byte, also when the first is a large one.
    assert_eq!(
        packet(&track(3, &[dense(0); 100]), 0),
        ([64; 2], [138, 139])
    );
    let off = Sample::new(&[0]).unwrap();
    assert_eq!(packet(&track(3, &[off; 100]), 30), ([64; 2], [114, 115]));
}

#[test]
fn the_hashes_are_the_specified_ones() {
    let file = json::file(include_str!("fixtures/hashes.json"));
    for case in list(&file["races"]) {
        let datagram = hex_of(&packets(), text(&case["packet"]));
        let Message::Race(race) = Packet::decode(&datagram).unwrap().message else {
            panic!()
        };
        assert_eq!(race.digest(&array(&case["race"])), wide(&case["digest"]));
    }
    let block = std::array::from_fn(|i| (i % 251) as u8);
    let hash = wide(&file["block"]["hash"]);
    assert_eq!(Loadout::of_block(&block), Loadout::Block(hash));

    let float = |v: &Value| v.as_f64().unwrap() as f32;
    let floats = |v: &Value| list(v).iter().map(float).collect::<Vec<f32>>();
    let rider = |r: &Value| RiderState {
        position: floats(&r["position"]).try_into().unwrap(),
        rotation: floats(&r["rotation"]).try_into().unwrap(),
        velocity: floats(&r["velocity"]).try_into().unwrap(),
        score: r["score"].as_i64().unwrap() as i32,
        finish_tick: int(&r["finish_tick"]),
        did_not_finish: r["did_not_finish"].as_bool().unwrap(),
    };
    let mut chain: Option<StateChain> = None;
    for case in list(&file["states"]).iter().chain(list(&file["zeros"])) {
        let random: Vec<u32> = list(&case["random"]).iter().map(int).collect();
        let riders: Vec<RiderState> = list(&case["riders"]).iter().map(rider).collect();
        let state = RaceState {
            random: random.try_into().unwrap(),
            riders: &riders,
        };
        match &mut chain {
            Some(chain) if case["ticks"] != 0 => chain.push(&state),
            _ => chain = Some(StateChain::new(&state)),
        }
        let want = StateHash {
            ticks: int(&case["ticks"]),
            hash: wide(&case["hash"]),
        };
        assert_eq!(chain.as_ref().unwrap().so_far(), want);
    }
}

/// The fixtures are the ones of one revision of the specification.
#[test]
fn the_fixtures_are_the_ones_of_the_manifest() {
    let manifest = json::file(include_str!("fixtures/manifest.json"));
    let fnv = |bytes: &[u8]| {
        let step = |h: u64, b: &u8| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        bytes.iter().fold(0xcbf2_9ce4_8422_2325, step)
    };
    let here = [
        ("hashes.json", include_str!("fixtures/hashes.json")),
        ("input.json", include_str!("fixtures/input.json")),
        ("lobby.json", include_str!("fixtures/lobby.json")),
        ("packets.json", include_str!("fixtures/packets.json")),
        ("sessions.json", include_str!("fixtures/sessions.json")),
        ("times.json", include_str!("fixtures/times.json")),
    ];
    let files = manifest["files"].as_object().unwrap();
    for (name, text) in here {
        assert_eq!(wide(&files[name]), fnv(text.as_bytes()), "{name}");
    }
    // And the document itself, which is not copied here.
    assert_eq!(files.len(), here.len() + 1);
    let whole: String = (files.iter())
        .map(|(name, hash)| format!("{name} {}\n", text(hash)))
        .collect();
    assert_eq!(wide(&manifest["revision"]), fnv(whole.as_bytes()));
}

fn fields(case: &Value) -> Fields<'_> {
    Fields {
        versions: case[VERSIONS_KEY].as_str(),
        capabilities: case[CAPABILITIES_KEY].as_str(),
    }
}

/// Run `f` with what a side of the fixtures can do.
fn with_build<T>(v: &Value, f: impl FnOnce(&Build) -> T) -> T {
    let versions: Vec<u16> = list(&v["versions"]).iter().map(int).collect();
    let named = |d| json::named(d, &[Delivery::Forwarded, Delivery::Framed]);
    let deliveries: Vec<Delivery> = list(&v["deliveries"]).iter().map(named).collect();
    f(&Build {
        versions: &versions,
        deliveries: &deliveries,
    })
}

fn terms(v: &Value) -> Terms {
    with_build(v, |build| Terms {
        version: build.versions[0],
        deliveries: build.deliveries.to_vec(),
    })
}

/// The answer is what an admitting server reads back.
fn told(terms: &Terms) -> String {
    let (version, words) = terms.answer();
    format!("{version}:{words}")
}

#[test]
fn the_lobby_settles_the_version_and_the_delivery() {
    let file = json::file(include_str!("fixtures/lobby.json"));
    for case in list(&file["offers"]) {
        let known = case["known"].as_bool().unwrap();
        let got = match with_build(&case["build"], |b| choose(fields(case), known, b)) {
            Ok(Server::Stock) => "stock".to_string(),
            Ok(Server::Race(terms)) => told(&terms),
            Err(e) => name(e),
        };
        assert_eq!(got, case["result"], "{}", case["why"]);
    }
    for case in list(&file["answers"]) {
        let got = match with_build(&case["build"], |b| admit(fields(case), b)) {
            Ok(None) => "stock".to_string(),
            Ok(Some(terms)) => told(&terms),
            Err(e) => name(e),
        };
        assert_eq!(got, case["result"], "{}", case["why"]);
    }
    for case in list(&file["pairs"]) {
        let got = pair(&terms(&case["a"]), &terms(&case["b"]));
        let got = got.map_or("none".into(), |(v, d)| format!("{v}:{}", name(d)));
        assert_eq!(got, case["result"], "{}", case["why"]);
    }
    for case in list(&file["selections"]) {
        let got = terms(&case["build"]).selected(fields(case));
        let got = got.map_or_else(name, name);
        assert_eq!(got, case["result"], "{}", case["why"]);
    }
}

#[test]
fn player_data_is_whole_again_from_its_pieces() {
    let block: [u8; PLAYER_DATA_BYTES] = std::array::from_fn(|i| (i % 251) as u8);
    let pieces = PlayerData::split(4, &block);
    let numbers: Vec<(u8, u8)> = pieces.iter().map(|p| (p.slot, p.piece)).collect();
    assert_eq!(numbers, [(4, 0), (4, 1), (4, 2)]);
    let whole: Vec<u8> = pieces.into_iter().flat_map(|p| p.bytes).collect();
    assert_eq!(whole, block);
}

#[test]
fn a_round_trip_leaves_out_the_time_the_other_side_held_it() {
    let echo = Echo {
        sent: 1_000,
        held: 4_000,
    };
    assert_eq!(echo.round_trip(21_000), Some(16_000));
    assert_eq!(echo.round_trip(4_999), None, "held longer than it was away");
    // The clock wraps between sending and the echo.
    let echo = Echo {
        sent: u32::MAX - 99,
        held: 50,
    };
    assert_eq!(echo.round_trip(200), Some(250));
}
