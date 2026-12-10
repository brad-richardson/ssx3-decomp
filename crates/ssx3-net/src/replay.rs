//! Replay: the network service fed from a session record instead of sockets, so one headless
//! game can re-run a recorded two-player race as a referee.
//!
//! A session record (`ssx3_lobby_proto::record`) is what a lobby's relay saw of one paired race: the
//! `+ses` fields it sent to each player, every game packet it forwarded from each, and the
//! players' post-race reports. The game here plays the part of one of the two (the "twin",
//! by default the player who was not the host):
//!
//! - The lobby conversation is answered from a script ([`Lobby`]): the same replies the lobby
//!   gives, and the record's `+ses` for the twin once it asks for a match.
//! - The race link carries the other player's recorded packets in, in their recorded order
//!   and never before the twin is where the recorded player was ([`Race::release`]). Nothing
//!   is sent anywhere.
//! - The twin's own pad samples are the recorded ones ([`Race::sample`]): the game packs its
//!   pad as always, and the recorded sample takes the packed bytes' place before they are used.
//! - Every sync checksum the game takes ([`Race::check`]) is kept and compared with the ones
//!   both players sent each other during the race.
//!
//! The result is the referee's report ([`Race::report`]): what the record holds, whether it
//! parses, whether this simulation agrees with each player's checksums, and where it does not.

use std::collections::{BTreeMap, HashMap};

use ssx3_lobby_proto::link::{self as wire, GamePacket};
use ssx3_lobby_proto::record::Record;
use ssx3_lobby_proto::{decode_one, encode, types};

/// The ports the scripted lobby names and is then dialled on.
const GAME_PORT: u16 = 10901;
const BUDDY_PORT: u16 = 13505;
const ADDRESS: &str = "127.0.0.1";
/// The lobby's four rooms (name, peak).
const ROOMS: [(&str, u32); 4] = [
    ("Beginner", 1),
    ("Advanced", 2),
    ("Elite", 3),
    ("Intermediate", 4),
];
const STAMP: &str = "2026.01.01 00:00:00";

/// The other player's input packets are handed over this many samples ahead of the twin's own,
/// so the game's 32-packet channel ring never fills and the simulation never waits on a packet
/// that the record has.
const INPUT_LEAD: usize = 4;
/// A set-up packet that the recorded order holds back is let through after this many idle
/// pumps (VBlanks): the twin's own set-up chatter need not match the recorded player's count.
const STARVED_PUMPS: u32 = 180;
/// The replay is over this many quiet pumps after the record's packets ran out.
const TAIL_PUMPS: u32 = 240;
/// With post-race reports in the record, the replay goes on this long for its own.
const REPORT_PUMPS: u32 = 36_000;
/// A VBlank in a record's microseconds.
const VBLANK_MICROS: f64 = 16_683.35;
/// More riders than a race has.
const MAX_RIDERS: usize = 8;
/// A set-up data packet of this size is a latency sample.
const LATENCY_BYTES: usize = 4;

/// The scripted lobby: one reply (or a few) per message, by connection.
pub struct Lobby {
    name: String,
    ses: Vec<(String, String)>,
    ports: HashMap<u32, u16>,
    /// The twin's own post-race report, if it sent one.
    pub report: Option<Vec<(String, String)>>,
}

impl Lobby {
    /// The connection `handle` was made to `port`.
    pub fn connected(&mut self, handle: u32, port: u16) {
        self.ports.insert(handle, port);
    }

    /// The account the twin logs in with: the recorded player's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The replies to `message` sent on connection `handle`.
    pub fn sent(&mut self, handle: u32, message: &[u8]) -> Vec<Vec<u8>> {
        let Some(typ) = message.get(..4) else {
            return Vec::new();
        };
        let typ: [u8; 4] = typ.try_into().unwrap();
        // A message whose body does not decode (the masked password) still has its type.
        let pairs = decode_one(message)
            .map(|(m, _)| m.pairs)
            .unwrap_or_default();
        let refs: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let get = |key: &str| refs.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
        let zero = types::SUB_ZERO;
        let name = self.name.as_str();
        let port = self.ports.get(&handle).copied().unwrap_or(GAME_PORT);
        if port == BUDDY_PORT {
            return match &typ {
                b"DISC" => vec![encode(types::DISC, zero, &[], &[])],
                b"AUTH" => vec![encode(types::BAUTH, zero, &refs, &[])],
                b"PSET" if get("SHOW") == Some("DISC") => {
                    vec![encode(types::DISC, zero, &[], &[])]
                }
                b"PSET" => {
                    let renamed: Vec<(&str, &str)> = refs
                        .iter()
                        .map(|(k, v)| (if *k == "RSRC" { "PSRC" } else { *k }, *v))
                        .collect();
                    vec![encode(types::PSET, zero, &renamed, &[])]
                }
                b"RGET" => vec![encode(
                    types::RGET,
                    zero,
                    &[("ID", get("ID").unwrap_or("")), ("SIZE", "0")],
                    &[],
                )],
                b"PING" => vec![encode(types::PING, zero, &[], &[])],
                _ => Vec::new(),
            };
        }
        match &typ {
            b"@dir" => vec![encode(
                types::DIR,
                zero,
                &[
                    ("ADDR", ADDRESS),
                    ("PORT", &GAME_PORT.to_string()),
                    ("SESS", "1"),
                    ("MASK", "00000000000000000000000000000000"),
                ],
                &[],
            )],
            b"addr" => vec![encode(
                types::ADDR,
                zero,
                &[
                    ("ADDR", get("ADDR").unwrap_or("")),
                    ("PORT", get("PORT").unwrap_or("")),
                ],
                &[],
            )],
            b"skey" => vec![encode(
                types::SKEY,
                zero,
                &[("SKEY", "$00000000000000000000000000000000")],
                &[],
            )],
            b"sele" => vec![encode(
                types::SELE,
                zero,
                &[("MORE", "0"), ("SLOTS", "0")],
                &[],
            )],
            b"auth" => {
                let mut replies = vec![encode(
                    types::AUTH,
                    zero,
                    &[
                        ("TOS", "1"),
                        ("MAIL", ""),
                        ("PERSONAS", name),
                        ("BORN", "1990.01.01"),
                        ("GEND", "m"),
                        ("FROM", "US"),
                        ("LANG", "en"),
                        ("SPAM", "0"),
                        ("SINCE", STAMP),
                        ("CPAT", "1"),
                    ],
                    &[],
                )];
                for (i, (room, peak)) in ROOMS.iter().enumerate() {
                    replies.push(encode(
                        types::ROM,
                        zero,
                        &[
                            ("A", ADDRESS),
                            ("I", &(i + 1).to_string()),
                            ("N", &format!("{room}.Peak {peak}")),
                            ("H", "Mcomm"),
                            ("F", "CK"),
                            ("T", "01"),
                            ("L", "32"),
                            ("P", "10"),
                        ],
                        &[],
                    ));
                }
                replies
            }
            b"pers" => vec![encode(
                types::PERS,
                zero,
                &[
                    ("A", ADDRESS),
                    ("LA", ADDRESS),
                    ("LOC", "enUS"),
                    ("MA", ADDRESS),
                    ("NAME", name),
                    ("PERS", name),
                    ("LAST", STAMP),
                    ("PLAST", STAMP),
                    ("SINCE", STAMP),
                    ("LKEY", "00000000000000000000000000000000"),
                ],
                &[],
            )],
            b"onln" => vec![encode(types::ONLN, zero, &[("PERS", name)], &[])],
            b"news" => vec![encode(
                types::NEWS,
                types::SUB_NEW0,
                &[
                    ("BUDDYSERVERNAME", ADDRESS),
                    ("BUDDYPORT", &BUDDY_PORT.to_string()),
                    ("BUDDYRESOURCE", "SSX-PS2-2004"),
                    ("BUDDYUSERNAME", name),
                    ("BUDDYMSGTIMEOUT", "864000"),
                ],
                &["replay"],
            )],
            b"quik" => {
                // The search is echoed; the pairing the record holds follows it.
                let mut replies = vec![encode(types::QUIK, zero, &refs, &[])];
                if get("KIND") != Some("*") {
                    let ses: Vec<(&str, &str)> = self
                        .ses
                        .iter()
                        .map(|(k, v)| (k.as_str(), v.as_str()))
                        .collect();
                    replies.push(encode(types::SES, zero, &ses, &[]));
                }
                replies
            }
            b"rank" => {
                self.report = Some(pairs.clone());
                vec![encode(types::RANK, zero, &[], &[])]
            }
            b"~png" => vec![encode(types::PNG, zero, &[], &[])],
            b"chal" => vec![encode(types::CHAL, zero, &refs, &[])],
            _ => Vec::new(),
        }
    }
}

/// One recorded link packet of a role, with the game packet's place in it.
struct Recorded {
    bytes: Vec<u8>,
    channel: u8,
    /// How many of the twin's recorded packets the relay forwarded before this one.
    after: usize,
    /// How many of the twin's recorded race inputs and control packets (pause, ready, quit;
    /// not sync checks, whose number depends on timing) the relay forwarded before this one,
    /// and how long after the last of them this one came, in VBlanks.
    own_inputs: usize,
    own_controls: usize,
    gap: u32,
}

/// Is `game` a control packet whose sending is the player's doing (not a sync check)?
fn is_control(game: &GamePacket) -> bool {
    game.channel == wire::CHANNEL_CONTROL && game.sync_check().is_none()
}

impl Recorded {
    fn payload(&self) -> &[u8] {
        let body = self.bytes[3] as usize;
        &self.bytes[wire::LINK_HEADER + wire::GAME_HEADER..wire::LINK_HEADER + body]
    }
}

/// The race link's side of a replay.
pub struct Race {
    role: u8,
    /// What the record is, for the report.
    session: String,
    /// The other player's packets, in recorded order; `other_race` is where its race inputs
    /// start (its first channel-0 packet after its set-up data).
    other: Vec<Recorded>,
    other_race: usize,
    next_other: usize,
    other_inputs: usize,
    other_inputs_released: usize,
    /// The twin's recorded packets by channel; `own_race` is where its race inputs start in
    /// channel 0.
    own: [Vec<Recorded>; wire::CHANNELS],
    own_race: usize,
    cursor: [usize; wire::CHANNELS],
    /// A sample handed to the game whose packet has not been sent yet.
    pending: Option<Vec<u8>>,
    samples: usize,
    /// VBlanks so far, and the VBlank at which each sample was taken.
    pumps: u32,
    sample_pumps: Vec<u32>,
    /// The twin's control packets (not sync checks) so far, and the VBlank of each.
    controls: usize,
    control_pumps: Vec<u32>,
    sent: usize,
    /// Pumps since a packet was handed over, a sample taken or a packet sent.
    quiet: u32,
    /// Pumps since the twin closed its packet link after the race.
    closed: u32,
    /// The sync checks each role sent the other: frame -> checksum.
    recorded_checks: [BTreeMap<u32, u32>; 2],
    /// The sync checks this simulation took, and the frame of the latest.
    checks: BTreeMap<u32, u32>,
    frame: u32,
    /// Per rider: (frame, finish time as a float's bits) each time it changed.
    finish: Vec<Vec<(u32, u32)>>,
    malformed: Vec<String>,
    /// The twin's set-up data packets that equalled the recorded player's, and the others.
    setup_equal: usize,
    setup_data: Vec<String>,
    notes: Vec<String>,
    ranks: Vec<(String, Vec<(String, String)>)>,
}

/// The two halves of a replay from a record's text: the scripted lobby and the race link.
/// `Err` names the record's first line that does not parse.
pub fn load(text: &str) -> Result<(Lobby, Race), String> {
    let record = Record::parse(text).map_err(|e| e.to_string())?;
    let host = record.ses_field(0, "HOST").unwrap_or("").to_string();
    // The twin is the player the host is not: it receives the host's random state as the
    // recorded player did, so nothing of the set-up has to be forced.
    let role = if record.ses_field(0, "SELF") == Some(host.as_str()) {
        1
    } else {
        0
    };
    let name = record
        .ses_field(role, "SELF")
        .ok_or("record has no +ses for the replayed player")?
        .to_string();
    let lobby = Lobby {
        name,
        ses: record.ses[role as usize].clone(),
        ports: HashMap::new(),
        report: None,
    };
    let mut race = Race {
        role,
        session: format!(
            "session {} course {} kind {} host {} ({} v {})",
            record.ses_field(0, "NAME").unwrap_or("?"),
            record.ses_field(0, "P1").unwrap_or("?"),
            record.ses_field(0, "P2").unwrap_or("?"),
            host,
            record.ses_field(0, "SELF").unwrap_or("?"),
            record.ses_field(1, "SELF").unwrap_or("?"),
        ),
        other: Vec::new(),
        other_race: 0,
        next_other: 0,
        other_inputs: 0,
        other_inputs_released: 0,
        own: Default::default(),
        own_race: 0,
        cursor: [0; wire::CHANNELS],
        pending: None,
        samples: 0,
        pumps: 0,
        sample_pumps: Vec::new(),
        controls: 0,
        control_pumps: Vec::new(),
        sent: 0,
        quiet: 0,
        closed: 0,
        recorded_checks: Default::default(),
        checks: BTreeMap::new(),
        frame: 0,
        finish: Vec::new(),
        malformed: Vec::new(),
        setup_equal: 0,
        setup_data: Vec::new(),
        notes: Vec::new(),
        ranks: record
            .ranks
            .iter()
            .map(|r| (r.persona.clone(), r.fields.clone()))
            .collect(),
    };
    let mut own_seen = 0;
    let mut own_inputs = 0;
    let mut own_controls = 0;
    let mut own_event_at = 0u64;
    // Where each role's race inputs start: after its last set-up data packet.
    let mut last_setup = [None::<usize>; 2];
    let mut index = [0usize; 2];
    for p in &record.packets {
        let r = p.role as usize;
        if let Ok(g) = GamePacket::parse(&p.bytes) {
            if g.channel == wire::CHANNEL_SETUP {
                last_setup[r] = Some(index[r]);
            }
        }
        index[r] += 1;
    }
    let mut index = [0usize; 2];
    for p in &record.packets {
        let r = p.role as usize;
        let i = index[r];
        index[r] += 1;
        let game = match GamePacket::parse(&p.bytes) {
            Ok(g) => g,
            Err(e) => {
                race.malformed.push(format!(
                    "role {r} packet {i}: {e} ({} bytes)",
                    p.bytes.len()
                ));
                continue;
            }
        };
        let racing = last_setup[r].is_some_and(|s| i > s);
        if game.channel == wire::CHANNEL_INPUT && racing {
            if let Err(e) = wire::check_sample(game.payload) {
                race.malformed.push(format!("role {r} packet {i}: {e}"));
                continue;
            }
        }
        if let Some((frame, checksum)) = game.sync_check() {
            race.recorded_checks[r].insert(frame, checksum);
        }
        let recorded = Recorded {
            bytes: p.bytes.clone(),
            channel: game.channel,
            after: own_seen,
            own_inputs,
            own_controls,
            gap: (p.micros.saturating_sub(own_event_at) as f64 / VBLANK_MICROS) as u32,
        };
        if p.role == role {
            own_seen += 1;
            let list = &mut race.own[game.channel as usize];
            if game.channel == wire::CHANNEL_INPUT && racing {
                if own_inputs == 0 {
                    race.own_race = list.len();
                }
                own_inputs += 1;
                own_event_at = p.micros;
            }
            if is_control(&game) {
                own_controls += 1;
                own_event_at = p.micros;
            }
            list.push(recorded);
        } else {
            if game.channel == wire::CHANNEL_INPUT && racing {
                if race.other_inputs == 0 {
                    race.other_race = race.other.len();
                }
                race.other_inputs += 1;
            }
            race.other.push(recorded);
        }
    }
    if race.other_inputs == 0 {
        race.other_race = race.other.len();
    }
    if own_inputs == 0 {
        race.own_race = race.own[0].len();
    }
    Ok((lobby, race))
}

impl Race {
    /// The other player's packets the game may have now (called once per VBlank), in their
    /// recorded order and never before the twin is where the recorded player was:
    ///
    /// - until the twin takes its first pad sample, a packet waits for the twin to have sent
    ///   as many packets as the recorded player had when the relay forwarded it, so the
    ///   set-up conversation keeps its order;
    /// - in the race, inputs stay a few samples ahead of the twin's own (early inputs change
    ///   nothing in a lockstep simulation; late ones only stall it);
    /// - any other packet in the race (sync checks, pause, quit) waits for the twin to have
    ///   sent the inputs and the control packets the recorded player had sent before it, and
    ///   then for the time that passed between the last of those and the packet. A quit the
    ///   other player sent after the recorded player's own, minutes after the race, so
    ///   reaches the twin after its own quit too, not in the middle of its race.
    ///
    /// A twin that never gets there (it sent fewer packets than the recorded player) is not
    /// waited for forever: the packet goes through after a while, with a note in the report.
    pub fn release(&mut self) -> Vec<Vec<u8>> {
        self.pumps += 1;
        let mut out = Vec::new();
        while let Some(p) = self.other.get(self.next_other) {
            let racing = self.next_other >= self.other_race && self.samples > 0;
            let input = self.next_other >= self.other_race && p.channel == wire::CHANNEL_INPUT;
            if input && self.other_inputs_released >= self.samples + INPUT_LEAD {
                break;
            }
            // At the end of the record the twin may stop a sample or two short of the
            // recorded player (how far ahead each side samples depends on timing): once the
            // other player's inputs are all handed over, that much is not "behind".
            let short = p.own_inputs.saturating_sub(self.samples);
            let at_the_end = self.other_inputs_released == self.other_inputs;
            let behind = if !racing {
                (self.sent < p.after).then_some(STARVED_PUMPS)
            } else if input {
                None
            } else if self.controls < p.own_controls {
                Some(REPORT_PUMPS)
            } else if short > 0 && !(at_the_end && short <= INPUT_LEAD) {
                Some(STARVED_PUMPS)
            } else {
                None
            };
            if let Some(patience) = behind {
                if self.quiet < patience {
                    break;
                }
                self.notes.push(format!(
                    "packet {} of the other player let through after {patience} quiet VBlanks (the replay had sent {} packets, {} inputs and {} control packets; the recorded player {}, {} and {})",
                    self.next_other, self.sent, self.samples, self.controls, p.after, p.own_inputs, p.own_controls
                ));
            } else if racing && !input {
                // In place; now the recorded delay after the twin's own last packet.
                let at = |pumps: &[u32], n: usize| n.checked_sub(1).map_or(0, |i| pumps[i]);
                let own = at(&self.sample_pumps, p.own_inputs.min(self.samples))
                    .max(at(&self.control_pumps, p.own_controls.min(self.controls)));
                if self.pumps - own < p.gap {
                    break;
                }
            }
            out.push(p.bytes.clone());
            self.next_other += 1;
            self.other_inputs_released += input as usize;
            self.quiet = 0;
        }
        if out.is_empty() {
            self.quiet += 1;
        }
        out
    }

    /// A VBlank without a packet link. After the race that is the twin having left it: what
    /// the other player sent later has nowhere to go.
    pub fn unlinked(&mut self) {
        if self.samples > 0 {
            self.closed += 1;
        }
    }

    /// Has the other player packets left to send? Until its last one it is connected (its
    /// keep-alives are not in the record).
    pub fn other_present(&self) -> bool {
        self.next_other < self.other.len()
    }

    /// The twin sent `packet` (a link packet). Its set-up packets are compared with the
    /// recorded player's; a pad sample is the recorded one already; control packets depend on
    /// timing and are not compared here (their checksums are, by frame).
    pub fn sent(&mut self, packet: &[u8]) {
        self.sent += 1;
        self.quiet = 0;
        let Ok(game) = GamePacket::parse(packet) else {
            self.notes.push(format!(
                "the replay sent a packet that does not parse ({} bytes)",
                packet.len()
            ));
            return;
        };
        let ch = game.channel as usize;
        if game.channel == wire::CHANNEL_CONTROL {
            if is_control(&game) {
                self.controls += 1;
                self.control_pumps.push(self.pumps);
            }
            return;
        }
        if game.channel == wire::CHANNEL_INPUT {
            if let Some(sample) = self.pending.take() {
                if sample != game.payload {
                    self.notes
                        .push("a replayed pad sample was sent changed".to_string());
                }
                return;
            }
        }
        let i = self.cursor[ch];
        self.cursor[ch] += 1;
        // The set-up data must be the recorded player's, byte for byte. The one 4-byte packet
        // among it is the player's own measured link latency: noted, not required.
        let data = game.channel == wire::CHANNEL_SETUP && game.payload.len() != LATENCY_BYTES;
        let list = if data {
            &mut self.setup_data
        } else {
            &mut self.notes
        };
        match self.own[ch].get(i) {
            None => list.push(format!(
                "the replay sent channel {ch} packet {i}, which the recorded player did not"
            )),
            Some(r) if r.payload() != game.payload => {
                let at = r
                    .payload()
                    .iter()
                    .zip(game.payload)
                    .position(|(a, b)| a != b)
                    .unwrap_or(r.payload().len().min(game.payload.len()));
                let hex = |b: &[u8]| -> String {
                    b[at.min(b.len())..]
                        .iter()
                        .take(8)
                        .map(|x| format!("{x:02x}"))
                        .collect()
                };
                list.push(format!(
                    "channel {ch} packet {i} differs from the recorded player's at byte {at} (lengths {} and {}; recorded {}, replay {})",
                    r.payload().len(),
                    game.payload.len(),
                    hex(r.payload()),
                    hex(game.payload)
                ));
            }
            Some(_) => self.setup_equal += data as usize,
        }
    }

    /// The recorded player's next pad sample (a packed sample), to take the place of the one
    /// the game has just packed. `None` once the record has no more.
    pub fn sample(&mut self) -> Option<Vec<u8>> {
        if self.samples == 0 && self.cursor[0] != self.own_race {
            self.notes.push(format!(
                "the replay sent {} set-up messages on channel 0, the recorded player {}",
                self.cursor[0], self.own_race
            ));
        }
        let i = self.own_race + self.samples;
        let sample = self.own[0].get(i)?.payload().to_vec();
        self.samples += 1;
        self.sample_pumps.push(self.pumps);
        self.quiet = 0;
        self.pending = Some(sample.clone());
        Some(sample)
    }

    /// The game took sync checksum `checksum` at race tick `frame`.
    pub fn check(&mut self, frame: u32, checksum: u32) {
        self.checks.insert(frame, checksum);
        self.frame = frame;
    }

    /// Rider `index`'s finish time (a float's bits; negative: still racing) at the latest
    /// checksum.
    pub fn rider(&mut self, index: usize, finish: u32) {
        if index >= MAX_RIDERS {
            return;
        }
        if self.finish.len() <= index {
            self.finish.resize(index + 1, Vec::new());
        }
        if self.finish[index].last().map(|l| l.1) != Some(finish) {
            self.finish[index].push((self.frame, finish));
        }
    }

    /// Has the record been played out: every packet of the other player handed over (or the
    /// twin's link closed after the race) and nothing more happening? When the record holds
    /// post-race reports the replay goes on until it has sent its own (`reported`), within a
    /// limit.
    pub fn finished(&self, reported: bool) -> bool {
        let wait = if self.ranks.is_empty() || reported {
            TAIL_PUMPS
        } else {
            REPORT_PUMPS
        };
        self.closed >= wait || (self.next_other >= self.other.len() && self.quiet >= wait)
    }

    /// The referee's report, one `[referee]` line per item, ending in a verdict line.
    pub fn report(&self, own_report: Option<&[(String, String)]>) -> String {
        let mut out = Vec::new();
        let mut failures = Vec::new();
        out.push(format!(
            "record: {}; replaying role {}",
            self.session, self.role
        ));
        let count = |list: &[Recorded], ch: u8| list.iter().filter(|p| p.channel == ch).count();
        let own_total: usize = self.own.iter().map(Vec::len).sum();
        out.push(format!(
            "packets: role {} sent {} (inputs {}), role {} sent {} (inputs {}, set-up data {})",
            1 - self.role,
            self.other.len(),
            self.other_inputs,
            self.role,
            own_total,
            self.own[0].len() - self.own_race,
            count(&self.own[2], wire::CHANNEL_SETUP),
        ));
        if self.malformed.is_empty() {
            out.push("malformed packets: none".to_string());
        } else {
            for m in &self.malformed {
                out.push(format!("malformed: {m}"));
            }
            failures.push(format!(
                "{} malformed packet(s), first: {}",
                self.malformed.len(),
                self.malformed[0]
            ));
        }
        if self.setup_data.is_empty() {
            out.push(format!(
                "set-up data: the replay's own {} packets equal the recorded player's",
                self.setup_equal
            ));
        } else {
            for s in &self.setup_data {
                out.push(format!("set-up data: {s}"));
            }
            failures.push(format!(
                "the replay's set-up data is not the recorded player's ({})",
                self.setup_data[0]
            ));
        }
        for n in &self.notes {
            out.push(format!("note: {n}"));
        }
        let left = self.other.len() - self.next_other;
        if left > 0 && self.closed > 0 {
            out.push(format!(
                "note: the replay closed its link with the other player's last {left} packet(s) not handed over"
            ));
        }
        out.push(format!(
            "inputs: replayed {} of {} recorded samples of role {}; handed over {} of {} of role {}",
            self.samples,
            self.own[0].len() - self.own_race,
            self.role,
            self.other_inputs_released,
            self.other_inputs,
            1 - self.role
        ));
        match (self.checks.keys().next(), self.checks.keys().next_back()) {
            (Some(first), Some(last)) => out.push(format!(
                "checksums: the replay took {} (frames {first}..{last})",
                self.checks.len()
            )),
            _ => {
                out.push("checksums: the replay took none".to_string());
                failures.push("the replay never reached the race".to_string());
            }
        }
        let mut departed = [None::<(u32, u32, u32)>; 2];
        for role in 0..2 {
            let mut equal = 0;
            let mut unreached = 0;
            for (&frame, &theirs) in &self.recorded_checks[role] {
                match self.checks.get(&frame) {
                    Some(&ours) if ours == theirs => equal += 1,
                    Some(&ours) => {
                        departed[role].get_or_insert((frame, theirs, ours));
                    }
                    None => unreached += 1,
                }
            }
            let sent = self.recorded_checks[role].len();
            out.push(match departed[role] {
                None => format!(
                    "checksums: role {role} sent {sent}; {equal} equal the replay's, {unreached} at frames the replay did not reach"
                ),
                Some((frame, theirs, ours)) => format!(
                    "checksums: role {role} sent {sent}; {equal} equal the replay's; FIRST DIFFERENCE at frame {frame}: role {role} {theirs:#010x}, replay {ours:#010x}"
                ),
            });
        }
        match departed {
            [None, None] => {}
            [Some((fa, a, _)), Some((fb, b, _))] if fa == fb && a == b => failures.push(format!(
                "both players agree with each other and not with the replay from frame {fa}: the recorded inputs are not the ones they simulated"
            )),
            [a, b] => {
                for (role, d) in [a, b].into_iter().enumerate() {
                    if let Some((frame, ..)) = d {
                        failures.push(format!(
                            "role {role}'s simulation left the replay's at frame {frame}"
                        ));
                    }
                }
            }
        }
        for (rider, changes) in self.finish.iter().enumerate() {
            let finished = changes
                .iter()
                .find(|(_, bits)| f32::from_bits(*bits) >= 0.0);
            out.push(match finished {
                Some(&(frame, bits)) => format!(
                    "finish: rider {rider} had finished by the checksum of frame {frame} (finish word {bits:#010x})"
                ),
                None => format!("finish: rider {rider} had not finished"),
            });
        }
        // The post-race reports. Every field is compared except the ones that say who
        // reports and how its connection went; a few are shown.
        const NOT_OUTCOME: [&str; 11] = [
            "WHEN", "REPT", "AUTH", "COMMERR", "SCOMERR", "PINGRSLT", "STALLCNT", "CERRSTAT",
            "CERRFLGS", "NAME0", "NAME1",
        ];
        const SHOWN: [&str; 11] = [
            "FINISH0", "FINISH1", "RACETIM0", "RACETIM1", "DNF0", "DNF1", "QUIT0", "QUIT1",
            "POINTS0", "POINTS1", "DESYNC",
        ];
        let mut reports: Vec<(String, &[(String, String)])> = self
            .ranks
            .iter()
            .map(|(p, f)| (format!("player {p}"), f.as_slice()))
            .collect();
        if let Some(own) = own_report {
            reports.insert(0, ("the replay".to_string(), own));
        }
        let field = |fields: &[(String, String)], key: &str| {
            fields
                .iter()
                .find(|(n, _)| n == key)
                .map(|(_, v)| v.clone())
        };
        for (who, fields) in &reports {
            let text: Vec<String> = SHOWN
                .iter()
                .filter_map(|k| field(fields, k).map(|v| format!("{k}={v}")))
                .collect();
            out.push(format!(
                "report of {who} ({} fields): {}",
                fields.len(),
                text.join(" ")
            ));
        }
        if let Some(((_, reference), rest)) = reports.split_first() {
            let mut keys: Vec<&str> = Vec::new();
            for (_, fields) in &reports {
                for (k, _) in fields.iter() {
                    if !NOT_OUTCOME.contains(&k.as_str()) && !keys.contains(&k.as_str()) {
                        keys.push(k);
                    }
                }
            }
            for (who, fields) in rest {
                let differs: Vec<String> = keys
                    .iter()
                    .filter(|k| field(reference, k) != field(fields, k))
                    .map(|k| {
                        let show = |v: Option<String>| v.unwrap_or_else(|| "-".to_string());
                        format!(
                            "{k} ({} v {})",
                            show(field(fields, k)),
                            show(field(reference, k))
                        )
                    })
                    .collect();
                if differs.is_empty() {
                    out.push(format!(
                        "report of {who}: all {} compared fields equal {}'s",
                        keys.len(),
                        reports[0].0
                    ));
                } else {
                    failures.push(format!(
                        "the report of {who} disagrees with {} in {} of {} fields: {}",
                        reports[0].0,
                        differs.len(),
                        keys.len(),
                        differs.join(", ")
                    ));
                }
            }
        }
        if reports.is_empty() {
            out.push("reports: none in the record".to_string());
        }
        out.push(if failures.is_empty() {
            "verdict: CONSISTENT".to_string()
        } else {
            format!("verdict: MISMATCH: {}", failures.join("; "))
        });
        out.iter().map(|l| format!("[referee] {l}\n")).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ssx3_lobby_proto::record as fmt;

    fn link(body: &[u8]) -> Vec<u8> {
        let mut p = ((wire::LINK_HEADER + body.len() + wire::LINK_TRAILER) as u16)
            .to_le_bytes()
            .to_vec();
        p.push(wire::LINK_KIND);
        p.push(body.len() as u8);
        p.extend_from_slice(body);
        p.extend_from_slice(&[0; wire::LINK_TRAILER]);
        p
    }

    fn input(buttons: u8) -> Vec<u8> {
        if buttons == 0 {
            link(&[0, 0, 8, 0, 0x18, 0, 0, 0])
        } else {
            link(&[0, 0, 9, 0, 0x18, 1, 0, 0, buttons])
        }
    }

    fn check(frame: u32, checksum: u32) -> Vec<u8> {
        let mut body = vec![3, 0, 16, 0, 4, 0, 0, 0];
        body.extend_from_slice(&frame.to_le_bytes());
        body.extend_from_slice(&checksum.to_le_bytes());
        link(&body)
    }

    /// A small record: set-up message, set-up data, then inputs and one sync check each.
    fn record(tamper: impl Fn(&mut Vec<(u8, Vec<u8>)>)) -> String {
        let mut packets: Vec<(u8, Vec<u8>)> = vec![
            (0, link(&[0, 0, 8, 0, 0x10, 0, 0, 0])),
            (1, link(&[0, 0, 8, 0, 0x10, 0, 0, 0])),
            (0, link(&[2, 0, 8, 0, 1, 2, 3, 4])),
            (1, link(&[2, 0, 9, 0, 9, 9, 9, 9, 9])),
            (0, input(0)),
            (1, input(0)),
            (0, input(0xff)),
            (1, input(0x80)),
            (0, check(60, 0xaaaa)),
            (1, check(60, 0xaaaa)),
            (0, input(0)),
            (1, input(0)),
        ];
        tamper(&mut packets);
        let mut text = format!("{}\n", fmt::MAGIC);
        text.push_str(&fmt::ses_line(
            0,
            &[("NAME", "g"), ("SELF", "A"), ("HOST", "A"), ("P1", "2")],
        ));
        text.push_str(&fmt::ses_line(
            1,
            &[("NAME", "g"), ("SELF", "B"), ("HOST", "A"), ("P1", "2")],
        ));
        for (i, (role, bytes)) in packets.iter().enumerate() {
            text.push_str(&fmt::packet_line(*role, i as u64, bytes));
        }
        text
    }

    /// Drive a replay as the game would: send the twin's set-up packets, then take samples
    /// and hand over what is released; the game "computes" `checksum` at frame 60.
    fn play(text: &str, checksum: u32) -> (Lobby, Race, Vec<Vec<u8>>) {
        let (lobby, mut race) = load(text).unwrap();
        let mut got = Vec::new();
        got.extend(race.release());
        race.sent(&link(&[0, 0, 8, 0, 0x10, 0, 0, 0]));
        got.extend(race.release());
        race.sent(&link(&[2, 0, 9, 0, 9, 9, 9, 9, 9]));
        for _ in 0..8 {
            got.extend(race.release());
            if let Some(sample) = race.sample() {
                let mut body = vec![0, 0, 4 + sample.len() as u8, 0];
                body.extend_from_slice(&sample);
                race.sent(&link(&body));
            }
        }
        race.check(60, checksum);
        race.rider(0, (-1.0f32).to_bits());
        race.rider(1, 12.5f32.to_bits());
        (lobby, race, got)
    }

    #[test]
    fn replays_the_non_host_and_agrees_with_both() {
        let text = record(|_| {});
        let (lobby, race, got) = play(&text, 0xaaaa);
        assert_eq!(lobby.name(), "B");
        assert_eq!(race.role, 1);
        // The host's six packets arrived, in order; the twin's samples were the recorded ones.
        assert_eq!(got.len(), 6);
        assert_eq!(got[2], input(0));
        assert_eq!(got[3], input(0xff));
        assert_eq!(race.samples, 3);
        assert!(!race.finished(false));
        let mut race = race;
        for _ in 0..TAIL_PUMPS {
            assert!(race.release().is_empty());
        }
        assert!(race.finished(false));
        let report = race.report(None);
        assert!(report.contains("verdict: CONSISTENT"), "{report}");
        assert!(report.contains("role 0 sent 1; 1 equal"), "{report}");
        assert!(report.contains("rider 0 had not finished"), "{report}");
        assert!(
            report.contains("rider 1 had finished by the checksum of frame 60"),
            "{report}"
        );
    }

    #[test]
    fn the_host_packets_wait_for_the_twins_set_up() {
        let (_, mut race) = load(&record(|_| {})).unwrap();
        // The host's hello precedes everything; its set-up data follows the twin's hello.
        assert_eq!(race.release().len(), 1);
        assert!(race.release().is_empty());
        race.sent(&link(&[0, 0, 8, 0, 0x10, 0, 0, 0]));
        assert_eq!(race.release().len(), 1);
        // No race inputs before the twin's set-up data has gone out.
        assert!(race.release().is_empty());
    }

    #[test]
    fn a_late_quit_stays_late() {
        // The host quits ten VBlanks after the twin's only input.
        let quit = link(&[3, 0, 16, 0, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let packets = [
            (0, 0, link(&[0, 0, 8, 0, 0x10, 0, 0, 0])),
            (1, 1, link(&[0, 0, 8, 0, 0x10, 0, 0, 0])),
            (0, 2, link(&[2, 0, 8, 0, 1, 2, 3, 4])),
            (1, 3, link(&[2, 0, 9, 0, 9, 9, 9, 9, 9])),
            (0, 4, input(0)),
            (1, 1000, input(0)),
            (0, 1000 + (10.5 * VBLANK_MICROS) as u64, quit.clone()),
        ];
        let mut text = format!("{}\n", fmt::MAGIC);
        text.push_str(&fmt::ses_line(0, &[("SELF", "A"), ("HOST", "A")]));
        text.push_str(&fmt::ses_line(1, &[("SELF", "B"), ("HOST", "A")]));
        for (role, micros, bytes) in &packets {
            text.push_str(&fmt::packet_line(*role, *micros, bytes));
        }
        let (_, mut race) = load(&text).unwrap();
        race.release();
        race.sent(&link(&[0, 0, 8, 0, 0x10, 0, 0, 0]));
        race.release();
        race.sent(&link(&[2, 0, 9, 0, 9, 9, 9, 9, 9]));
        assert_eq!(race.release(), vec![input(0)]);
        // Not before the twin's input, and then not before the ten VBlanks have passed.
        assert!(race.release().is_empty());
        assert!(race.sample().is_some());
        for _ in 0..9 {
            assert!(race.release().is_empty());
        }
        assert_eq!(race.release(), vec![quit]);
        assert!(!race.finished(false));
    }

    #[test]
    fn a_quit_after_the_players_own_waits_for_the_twins() {
        // The recorded player quit first; the host's quit followed two VBlanks later.
        let quit = link(&[3, 0, 16, 0, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let packets = [
            (0, 0, link(&[2, 0, 8, 0, 1, 2, 3, 4])),
            (1, 1, link(&[2, 0, 9, 0, 9, 9, 9, 9, 9])),
            (0, 2, input(0)),
            (1, 3, input(0)),
            (1, 5_000_000, quit.clone()),
            (0, 5_000_000 + (2.5 * VBLANK_MICROS) as u64, quit.clone()),
        ];
        let mut text = format!("{}\n", fmt::MAGIC);
        text.push_str(&fmt::ses_line(0, &[("SELF", "A"), ("HOST", "A")]));
        text.push_str(&fmt::ses_line(1, &[("SELF", "B"), ("HOST", "A")]));
        for (role, micros, bytes) in &packets {
            text.push_str(&fmt::packet_line(*role, *micros, bytes));
        }
        let (_, mut race) = load(&text).unwrap();
        race.release();
        race.sent(&link(&[2, 0, 9, 0, 9, 9, 9, 9, 9]));
        assert_eq!(race.release(), vec![input(0)]);
        assert!(race.sample().is_some());
        // However long the twin takes to quit, the host's quit is not there before it.
        for _ in 0..1000 {
            assert!(race.release().is_empty());
        }
        race.sent(&quit);
        assert!(race.release().is_empty());
        // The twin may close its link before the host's quit is due: the record is played
        // out then too, and the report says what was left.
        let mut closed = load(&text).unwrap().1;
        closed.samples = 1;
        for _ in 0..TAIL_PUMPS {
            assert!(!closed.finished(false));
            closed.unlinked();
        }
        assert!(closed.finished(false));
        assert!(closed
            .report(None)
            .contains("last 3 packet(s) not handed over"));
        assert_eq!(race.release(), vec![quit]);
        assert!(!race.report(None).contains("not handed over"));
    }

    #[test]
    fn names_the_player_whose_checksum_differs() {
        // Role 0 reported another checksum than role 1 and the replay.
        let text = record(|p| p[8].1 = check(60, 0xbbbb));
        let report = play(&text, 0xaaaa).1.report(None);
        assert!(
            report.contains("role 0's simulation left the replay's at frame 60"),
            "{report}"
        );
        assert!(!report.contains("role 1's simulation"), "{report}");
        // Both players agree and the replay does not: the inputs are not what they simulated.
        let report = play(&record(|_| {}), 0xcccc).1.report(None);
        assert!(
            report.contains(
                "both players agree with each other and not with the replay from frame 60"
            ),
            "{report}"
        );
    }

    #[test]
    fn names_a_malformed_packet_and_a_differing_report() {
        let text = record(|p| p[7].1 = link(&[0, 0, 9, 0, 0x18, 3, 0, 0, 0x80]));
        let (_, race) = load(&text).unwrap();
        let report = race.report(None);
        assert!(
            report.contains("malformed: role 1 packet 3: pad sample mask"),
            "{report}"
        );
        assert!(report.contains("verdict: MISMATCH"), "{report}");
        let mut text = record(|_| {});
        text.push_str(&fmt::rank_line(
            "A",
            &[("FINISH0", "1"), ("RACETIM0", "100")],
        ));
        text.push_str(&fmt::rank_line(
            "B",
            &[("FINISH0", "1"), ("RACETIM0", "90")],
        ));
        let report = play(&text, 0xaaaa).1.report(None);
        assert!(
            report.contains("the report of player B disagrees with player A in 1 of 2 fields: RACETIM0 (90 v 100)"),
            "{report}"
        );
    }

    #[test]
    fn scripted_lobby_answers_and_pairs() {
        let (mut lobby, _) = load(&record(|_| {})).unwrap();
        lobby.connected(1, 11000);
        lobby.connected(2, GAME_PORT);
        lobby.connected(3, BUDDY_PORT);
        let dir = lobby.sent(
            1,
            &encode(types::DIR, types::SUB_ZERO, &[("PROD", "x")], &[]),
        );
        assert!(dir[0].starts_with(b"@dir"));
        assert_eq!(
            lobby
                .sent(
                    2,
                    &encode(types::AUTH, types::SUB_ZERO, &[("NAME", "B")], &[])
                )
                .len(),
            5
        );
        // The poll form of quik pairs nothing; the search is followed by the recorded +ses.
        let poll = lobby.sent(
            2,
            &encode(types::QUIK, types::SUB_ZERO, &[("KIND", "*")], &[]),
        );
        assert_eq!(poll.len(), 1);
        let search = lobby.sent(
            2,
            &encode(types::QUIK, types::SUB_ZERO, &[("KIND", "DeathRace")], &[]),
        );
        assert!(search[1].starts_with(b"+ses"));
        let (ses, _) = decode_one(&search[1]).unwrap();
        assert_eq!(
            (ses.get("SELF"), ses.get("HOST"), ses.get("P1")),
            (Some("B"), Some("A"), Some("2"))
        );
        let pset = lobby.sent(
            3,
            &encode(
                types::PSET,
                types::SUB_ZERO,
                &[("RSRC", "r"), ("SHOW", "CHAT")],
                &[],
            ),
        );
        let (pset, _) = decode_one(&pset[0]).unwrap();
        assert_eq!(pset.get("PSRC"), Some("r"));
        lobby.sent(
            2,
            &encode(types::RANK, types::SUB_ZERO, &[("FINISH0", "1")], &[]),
        );
        assert_eq!(
            lobby.report.as_deref(),
            Some(&[("FINISH0".to_string(), "1".to_string())][..])
        );
    }
}
