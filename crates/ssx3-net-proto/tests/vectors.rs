//! The protocol's bytes, through its public API: one packet of each kind
//! against `vectors.txt`, the limits, and what a decoder must refuse.

use ssx3_net_proto::*;

/// Changes one field of a [`Hello`].
type Change = fn(&mut Hello);

const SESSION: [u8; 16] = *b"0123456789abcdef";

fn packet(sender: u8, message: Message) -> Packet {
    Packet {
        session: SESSION,
        sender,
        need_tick: 0x0102,
        sent: 0x1122_3344,
        echo: Some(Echo {
            sent: 0x5566_7788,
            held: 900,
        }),
        message,
    }
}

fn hello() -> Hello {
    Hello {
        build: [0xb1; 32],
        data: [0xd1; 32],
        tick_rate: 120,
        ticks_per_sample: 3,
        players: 2,
        course: 5,
        mode: 1,
        seed: 0xdead_beef,
        settings: 0x0123_4567_89ab_cdef,
        fast_math: true,
    }
}

fn samples(n: usize) -> Vec<Sample> {
    (0..n)
        .map(|i| Sample::new(&[255, 0, i as u8, 0, 0, 0, 0, 0, 0, 127]).unwrap())
        .collect()
}

fn block() -> [u8; PLAYER_DATA_BYTES] {
    std::array::from_fn(|i| (i % 251) as u8)
}

/// Every message, named as in `vectors.txt`.
fn packets() -> Vec<(&'static str, Packet)> {
    let first = Packet {
        need_tick: 0,
        echo: None,
        ..packet(0, Message::Hello(hello()))
    };
    let state = StateHash {
        ticks: 18_060,
        hash: 0xfeed_face_cafe_f00d,
    };
    vec![
        ("hello", first),
        ("refuse", packet(1, Message::Refuse(Mismatch::Settings))),
        (
            "player-data",
            packet(
                0,
                Message::PlayerData(PlayerData::split(&block()).remove(2)),
            ),
        ),
        ("ready", packet(1, Message::Ready)),
        (
            "start",
            packet(
                RELAY,
                Message::Start(Start {
                    tick: 0,
                    wait: 2_000_000,
                }),
            ),
        ),
        (
            "input",
            packet(
                0,
                Message::Input(Input {
                    first_tick: 300,
                    samples: samples(INPUT_REPEAT),
                }),
            ),
        ),
        ("keep-alive", packet(RELAY, Message::KeepAlive)),
        ("state-hash", packet(1, Message::StateHash(state))),
        (
            "result",
            packet(
                0,
                Message::Result(RaceResult {
                    state,
                    standings: vec![
                        Standing {
                            outcome: Outcome::Finished,
                            finish_tick: 18_001,
                            score: 4150,
                        },
                        Standing {
                            outcome: Outcome::Left,
                            finish_tick: 0,
                            score: -1,
                        },
                    ],
                }),
            ),
        ),
        (
            "quit",
            packet(
                1,
                Message::Quit(Quit {
                    tick: 600,
                    reason: EndReason::Left,
                }),
            ),
        ),
        (
            "dropped",
            packet(
                RELAY,
                Message::Dropped(Dropped {
                    slot: 1,
                    tick: 660,
                    reason: EndReason::Silent,
                }),
            ),
        ),
    ]
}

/// `vectors.txt`: a name and the packet's bytes in hex, one packet a line.
fn vectors() -> Vec<(&'static str, Vec<u8>)> {
    include_str!("vectors.txt")
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| {
            let (name, hex) = l.split_once(' ').unwrap();
            let bytes = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                .collect();
            (name, bytes)
        })
        .collect()
}

#[test]
fn every_message_has_its_bytes_both_ways() {
    let (packets, vectors) = (packets(), vectors());
    assert_eq!(packets.len(), vectors.len());
    for ((name, packet), (listed, bytes)) in packets.iter().zip(&vectors) {
        assert_eq!(name, listed);
        assert_eq!(packet.encode().as_ref(), Ok(bytes), "{name}");
        assert_eq!(Packet::decode(bytes).as_ref(), Ok(packet), "{name}");
    }
}

#[test]
fn a_cut_or_longer_packet_is_refused() {
    for (name, bytes) in vectors() {
        for end in 0..bytes.len() {
            assert!(
                Packet::decode(&bytes[..end]).is_err(),
                "{name} cut at {end}"
            );
        }
        let longer = [&bytes[..], &[0]].concat();
        assert_eq!(Packet::decode(&longer), Err(Error::Length), "{name}");
    }
}

/// Whatever is accepted is written back as the same bytes, so two decoders
/// can't read one packet differently. Every byte of every vector is tried
/// with every value.
#[test]
fn what_is_accepted_is_written_back_the_same() {
    let mut accepted = 0;
    for (name, bytes) in vectors() {
        for at in 0..bytes.len() {
            let mut changed = bytes.clone();
            for value in 0..=255 {
                changed[at] = value;
                if let Ok(p) = Packet::decode(&changed) {
                    accepted += 1;
                    assert_eq!(p.encode().as_ref(), Ok(&changed), "{name} byte {at}");
                }
            }
        }
    }
    assert!(accepted > 10_000, "{accepted}");
}

#[test]
fn another_protocol_or_version_is_named() {
    let (_, bytes) = vectors().remove(0);
    let with = |at: usize, v: u8| {
        let mut b = bytes.clone();
        b[at] = v;
        Packet::decode(&b)
    };
    assert_eq!(with(0, b'X'), Err(Error::Magic));
    assert_eq!(with(4, 2), Err(Error::Version(2)));
    assert_eq!(with(6, 0x7f), Err(Error::Kind(0x7f)));
}

#[test]
fn only_the_relay_starts_and_drops_and_only_players_play() {
    for (name, p) in packets() {
        for sender in [0, MAX_PLAYERS - 1, MAX_PLAYERS, RELAY - 1, RELAY] {
            let ok = match name {
                "start" | "dropped" => sender == RELAY,
                "refuse" | "keep-alive" => sender < MAX_PLAYERS || sender == RELAY,
                _ => sender < MAX_PLAYERS,
            };
            let got = Packet {
                sender,
                ..p.clone()
            }
            .encode();
            assert_eq!(got.is_ok(), ok, "{name} from {sender}");
            if !ok {
                assert_eq!(got, Err(Error::Sender(sender)));
            }
        }
    }
}

/// The protocol's own numbers: changing one needs a new [`VERSION`].
#[test]
fn the_protocols_numbers() {
    assert_eq!((MAX_PACKET, HEADER_BYTES), (1200, 40));
    assert_eq!((MAX_TICK, MAX_PLAYERS), (16_777_215, 6));
    assert_eq!((INPUT_REPEAT, MAX_SAMPLES, HASH_EVERY), (12, 32, 60));
}

/// Each limit: the last value inside it, and the first outside.
#[test]
fn limits() {
    let tick = |t| {
        Message::Quit(Quit {
            tick: t,
            reason: EndReason::Left,
        })
    };
    let input = |first_tick, n| {
        Message::Input(Input {
            first_tick,
            samples: samples(n),
        })
    };
    let hello = |f: Change| {
        let mut h = hello();
        f(&mut h);
        Message::Hello(h)
    };
    let standing = |outcome, finish_tick| Standing {
        outcome,
        finish_tick,
        score: 0,
    };
    let result = |standings| {
        Message::Result(RaceResult {
            state: StateHash {
                ticks: MAX_TICK,
                hash: 1,
            },
            standings,
        })
    };
    let state_hash = |ticks| StateHash { ticks, hash: 1 };
    let finished = |n| result(vec![standing(Outcome::Finished, MAX_TICK); n]);
    let piece = |piece, n| {
        Message::PlayerData(PlayerData {
            piece,
            bytes: vec![0; n],
        })
    };
    for (message, want) in [
        (tick(MAX_TICK), None),
        (tick(MAX_TICK + 1), Some(Error::Value("tick"))),
        (input(MAX_TICK, MAX_SAMPLES), None),
        (input(MAX_TICK + 1, 1), Some(Error::Value("first tick"))),
        (input(0, MAX_SAMPLES + 1), Some(Error::Value("samples"))),
        (input(0, 0), Some(Error::Value("samples"))),
        (hello(|h| h.tick_rate = 30), None),
        (hello(|h| h.tick_rate = 480), None),
        (hello(|h| h.tick_rate = 29), Some(Error::Value("tick rate"))),
        (
            hello(|h| h.tick_rate = 481),
            Some(Error::Value("tick rate")),
        ),
        (hello(|h| h.ticks_per_sample = 8), None),
        (
            hello(|h| h.ticks_per_sample = 9),
            Some(Error::Value("ticks per sample")),
        ),
        (
            hello(|h| h.ticks_per_sample = 0),
            Some(Error::Value("ticks per sample")),
        ),
        (hello(|h| h.players = MAX_PLAYERS), None),
        (hello(|h| h.players = 1), Some(Error::Value("players"))),
        (
            hello(|h| h.players = MAX_PLAYERS + 1),
            Some(Error::Value("players")),
        ),
        (finished(6), None),
        (finished(7), Some(Error::Value("standings"))),
        (finished(1), Some(Error::Value("standings"))),
        (
            result(vec![standing(Outcome::Finished, MAX_TICK + 1); 2]),
            Some(Error::Value("finish tick")),
        ),
        (
            result(vec![standing(Outcome::Unfinished, 1); 2]),
            Some(Error::Value("finish tick")),
        ),
        (
            Message::Result(RaceResult {
                state: state_hash(MAX_TICK + 1),
                standings: vec![standing(Outcome::Finished, 1); 2],
            }),
            Some(Error::Value("ticks")),
        ),
        (Message::StateHash(state_hash(MAX_TICK)), None),
        (
            Message::StateHash(state_hash(MAX_TICK + 1)),
            Some(Error::Value("ticks")),
        ),
        (piece(2, 940), None),
        (piece(2, 941), Some(Error::Length)),
        (piece(3, 0), Some(Error::Value("player data piece"))),
    ] {
        let p = packet(0, message);
        match p.encode() {
            Ok(bytes) => {
                assert_eq!(want, None, "{p:?}");
                assert_eq!(Packet::decode(&bytes), Ok(p));
            }
            Err(e) => assert_eq!(Some(e), want, "{p:?}"),
        }
    }
}

/// The limits of what only the relay sends, and of the packet itself.
#[test]
fn relay_and_packet_limits() {
    let start = |tick| packet(RELAY, Message::Start(Start { tick, wait: 0 }));
    assert!(start(MAX_TICK).encode().is_ok());
    assert_eq!(start(MAX_TICK + 1).encode(), Err(Error::Value("tick")));

    let dropped = |slot, tick| {
        let reason = EndReason::Silent;
        packet(RELAY, Message::Dropped(Dropped { slot, tick, reason })).encode()
    };
    assert!(dropped(MAX_PLAYERS - 1, MAX_TICK).is_ok());
    assert_eq!(dropped(MAX_PLAYERS, 0), Err(Error::Value("slot")));
    assert_eq!(dropped(0, MAX_TICK + 1), Err(Error::Value("tick")));

    let mut p = packet(0, Message::Ready);
    p.need_tick = MAX_TICK;
    assert!(p.encode().is_ok());
    p.need_tick = MAX_TICK + 1;
    assert_eq!(p.encode(), Err(Error::Value("needed tick")));

    // The longest `held` stands for "nothing received yet".
    let mut p = packet(0, Message::Ready);
    p.echo = Some(Echo {
        sent: 0,
        held: u32::MAX,
    });
    assert_eq!(p.encode(), Err(Error::Value("held")));
}

/// A count past its limit is refused before anything is read for it.
#[test]
fn a_count_past_its_limit_is_refused_when_read() {
    for (name, at, count, field) in [
        ("input", HEADER_BYTES + 4, MAX_SAMPLES as u8 + 1, "samples"),
        ("result", HEADER_BYTES + 12, MAX_PLAYERS + 1, "standings"),
    ] {
        let (_, mut bytes) = vectors().into_iter().find(|(n, _)| *n == name).unwrap();
        bytes[at] = count;
        assert_eq!(Packet::decode(&bytes), Err(Error::Value(field)), "{name}");
    }
}

#[test]
fn the_largest_packets_fit() {
    let full = Sample::new(&[1; CHANNELS]).unwrap();
    let input = packet(
        0,
        Message::Input(Input {
            first_tick: 0,
            samples: vec![full; MAX_SAMPLES],
        }),
    );
    assert_eq!(input.encode().unwrap().len(), 941);
    for piece in PlayerData::split(&block()) {
        let p = packet(0, Message::PlayerData(piece));
        assert!(p.encode().unwrap().len() <= MAX_PACKET);
    }
    assert_eq!(Packet::decode(&[0; MAX_PACKET + 1]), Err(Error::Length));
}

/// The numbers a packet carries for a mismatch, an outcome and a reason are
/// 1 to 10, 0 to 2 and 0 to 3, in the order of the enums.
#[test]
fn choices_have_their_numbers() {
    use {EndReason::*, Mismatch::*};
    let last = |m: Message| *packet(0, m).encode().unwrap().last().unwrap();
    let mismatches = [
        Build,
        Data,
        TickRate,
        TicksPerSample,
        Players,
        Course,
        Mode,
        Seed,
        Settings,
        PlayerData,
    ];
    for (number, mismatch) in (1..).zip(mismatches) {
        assert_eq!(last(Message::Refuse(mismatch)), number);
    }
    for (number, reason) in (0..).zip([Left, Silent, Desync, BadPackets]) {
        assert_eq!(last(Message::Quit(Quit { tick: 0, reason })), number);
    }
    for (number, outcome) in (0..).zip([Outcome::Finished, Outcome::Unfinished, Outcome::Left]) {
        let standing = Standing {
            outcome,
            finish_tick: 0,
            score: 0,
        };
        let result = Message::Result(RaceResult {
            state: StateHash { ticks: 0, hash: 0 },
            standings: vec![standing; 2],
        });
        let bytes = packet(0, result).encode().unwrap();
        assert_eq!(bytes[HEADER_BYTES + 13], number);
    }
}

#[test]
fn player_data_is_whole_again_from_its_pieces() {
    let pieces = PlayerData::split(&block());
    let numbers: Vec<u8> = pieces.iter().map(|p| p.piece).collect();
    assert_eq!(numbers, [0, 1, 2]);
    let whole: Vec<u8> = pieces.into_iter().flat_map(|p| p.bytes).collect();
    assert_eq!(whole, block());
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

/// Every field that must match is refused by its own name, from both sides.
#[test]
fn a_difference_is_refused_by_name() {
    let ours = hello();
    assert_eq!(ours.check(&ours), Ok(()));
    let cases: [(Change, Mismatch); 9] = [
        (|h| h.build[31] ^= 1, Mismatch::Build),
        (|h| h.data[31] ^= 1, Mismatch::Data),
        (|h| h.tick_rate = 60, Mismatch::TickRate),
        (|h| h.ticks_per_sample = 1, Mismatch::TicksPerSample),
        (|h| h.players = 3, Mismatch::Players),
        (|h| h.course = 6, Mismatch::Course),
        (|h| h.mode = 0, Mismatch::Mode),
        (|h| h.seed ^= 1, Mismatch::Seed),
        (|h| h.settings ^= 1, Mismatch::Settings),
    ];
    for (change, want) in cases {
        let mut theirs = hello();
        change(&mut theirs);
        assert_eq!(ours.check(&theirs), Err(want));
        assert_eq!(theirs.check(&ours), Err(want));
    }
    let fast_math_off = Hello {
        fast_math: false,
        ..hello()
    };
    assert_eq!(ours.check(&fast_math_off), Ok(()), "only reported");
}
