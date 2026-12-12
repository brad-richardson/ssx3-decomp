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
    assert_eq!([ms(SILENCE_LIMIT), ms(INPUT_AHEAD)], [2_000, 1_000]);
}

#[test]
fn input_is_taken_by_the_rules() {
    let file = json::file(include_str!("fixtures/input.json"));
    let mut track = Track::new(int(&file["ticks_per_sample"]));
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
}

/// Two seconds at 120 Hz, four times the game's own ring, can be sent again.
#[test]
fn a_track_keeps_what_it_is_not_told_to_forget() {
    let one = |n: u8| Sample::new(&[n]).unwrap();
    let mut track = Track::new(3);
    (0..80).for_each(|n| track.push(one(n)));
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
}

#[test]
fn no_input_reaches_past_the_last_tick() {
    let one = Sample::new(&[0]).unwrap();
    let mut track = Track::new(8);
    let last = MAX_TICK - 15;
    assert_eq!(track.accept(last, &[one], u32::MAX), Ok(false), "a gap");
    let past = track.accept(last, &[one; 2], u32::MAX);
    assert_eq!(past, Err(Violation::TooFarAhead));
}

/// The oldest samples go first, and only as many as a packet holds.
#[test]
fn a_packet_takes_the_samples_that_fit() {
    let dense = |n: u8| Sample::new(&[n + 1; CHANNELS]).unwrap();
    let packet = |track: &Track<Sample>, tick| {
        let input = Input::of(track, tick);
        let peer = Message::PeerInput(PeerInput { slot: 0, input });
        let bytes = Packet {
            race: [0; 16],
            sender: RELAY,
            number: 0,
            received: 0,
            need_tick: 0,
            sent: 0,
            echo: None,
            message: peer.clone(),
        }
        .encode();
        let Message::PeerInput(p) = peer else {
            panic!()
        };
        (
            p.input.first_tick,
            p.input.samples.len(),
            bytes.unwrap().len(),
        )
    };
    let mut track = Track::new(1);
    (0..100).for_each(|n| track.push(dense(n)));
    assert_eq!(packet(&track, 0), (0, 40, 1168));
    assert_eq!(packet(&track, 95), (95, 5, 188));
    // To the byte: 8 are left after 40 of these, and one of 9 stays out.
    for (pressed, count, size) in [(4, 41, 1176), (5, 40, 1168)] {
        let mut track = Track::new(1);
        (0..40).for_each(|n| track.push(dense(n)));
        let mut last = [0; CHANNELS];
        last[..pressed].fill(1);
        track.push(Sample::new(&last).unwrap());
        assert_eq!(packet(&track, 0), (0, count, size));
    }
    let mut track = Track::new(3);
    (0..100).for_each(|_| track.push(Sample::new(&[0]).unwrap()));
    assert_eq!(packet(&track, 30), (30, 64, 115));
}

#[test]
fn the_hashes_are_the_specified_ones() {
    let file = json::file(include_str!("fixtures/hashes.json"));
    let Message::Race(race) = Packet::decode(&hex_of(&packets(), "race")).unwrap().message else {
        panic!()
    };
    for case in list(&file["races"]) {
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
    for case in list(&file["states"]) {
        let random: Vec<u32> = list(&case["random"]).iter().map(int).collect();
        let riders: Vec<RiderState> = list(&case["riders"]).iter().map(rider).collect();
        let state = RaceState {
            random: random.try_into().unwrap(),
            riders: &riders,
        };
        match &mut chain {
            None => chain = Some(StateChain::new(&state)),
            Some(chain) => chain.push(&state),
        }
        let want = StateHash {
            ticks: int(&case["ticks"]),
            hash: wide(&case["hash"]),
        };
        assert_eq!(chain.as_ref().unwrap().so_far(), want);
    }
}

#[test]
fn a_server_is_what_its_first_reply_says() {
    let file = json::file(include_str!("fixtures/lobby.json"));
    for case in list(&file["cases"]) {
        let offer = Offer {
            versions: case[VERSIONS_KEY].as_str(),
            capabilities: case[CAPABILITIES_KEY].as_str(),
        };
        let got = match choose(offer, case["known"].as_bool().unwrap()) {
            Ok(Server::Stock) => "stock".to_string(),
            Ok(Server::Race(how)) => {
                let words: Vec<String> = how.iter().map(name).collect();
                format!("race:{}", words.join(","))
            }
            Err(e) => name(e),
        };
        assert_eq!(got, text(&case["result"]), "{}", case["why"]);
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
