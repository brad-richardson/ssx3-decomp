//! The online library's IOP side, natively: the requests the game's DirtySock makes of
//! `DRTYSCKF.IRX` (and through it of the PS2 network stack), answered with host sockets.
//!
//! The game binds each request to a function by a pair of four-character codes (a service and
//! one of its functions, e.g. `sess`/`conn`), found in the table the IOP side hands over at
//! start-up ([`Net::table`]). A request carries two argument words, a block of data and room
//! for an answer; the answer is a status word and the bytes written ([`Net::call`]). Every
//! request is answered at once: connections are polled, never waited on.
//!
//! | service | functions | here |
//! | ------- | --------- | ---- |
//! | `netw` | create, destroy, start, shut down, status, list configurations | the interface is up once started; one broadband configuration on `mc0:` |
//! | `name` | look up, done, free, address | every name resolves to the configured server |
//! | `sess` | create, destroy, status, connect, disconnect, send, receive | a TCP connection to the configured server; receive hands over one lobby message at a time |
//! | `ping` | create, destroy, request, response | a request to the lobby's address is answered two polls later while a lobby connection is open (header, then the payload); no other address answers |
//! | `gmut`, `gmlk` | the race link and its set-up | UDP through the lobby's relay ([`link`]) |
//! | `http`, `mngl` | (web fetch, NAT traversal) | handles only; nothing behind them |
//!
//! The server is `SSX3_ONLINE=<host>:<port>`: the only address this crate ever dials. The port
//! stands in for the game's own lobby port; the ports the lobby then names are dialled as
//! given. Without the variable there is no service. The account it logs in with is generated
//! per run ([`Net::account_name`]); nothing is read from or written to the memory card.
//!
//! A replay ([`Net::replay`], `SSX3_REFEREE=<record>`) is the same service with no sockets at
//! all: the lobby's answers come from a script and the other player's packets from a recorded
//! session ([`replay`]).

pub mod link;
pub mod replay;

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream, ToSocketAddrs};
use std::time::Duration;

/// A four-character code as the game holds it (first character in the high byte).
pub const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

/// The ids below this are not functions: 0 asks whether the service is on, 1 is the table,
/// 2 and 3 are the account the service logs in with (name, password; C strings), 4 is the
/// periodic work ([`Net::pump`]).
pub const FUNCTION_TABLE: u32 = 1;
pub const ACCOUNT_NAME: u32 = 2;
pub const ACCOUNT_PASSWORD: u32 = 3;
pub const PUMP: u32 = 4;
/// Replay only (status 0 and nothing done otherwise). 5: the data is the pad sample the game
/// has just packed; the answer is the recorded player's sample to use in its place (no bytes:
/// keep the game's). 6: the game took a sync checksum: the arguments are the race tick and
/// the checksum; the status is 1. 7: a rider at that checksum: the arguments are its index
/// and its finish time (a float's bits).
pub const REPLAY_SAMPLE: u32 = 5;
pub const REPLAY_CHECK: u32 = 6;
pub const REPLAY_RIDER: u32 = 7;

/// The account's password. The lobby this is for takes any (it keeps no accounts); the game
/// only needs one to be set.
const PASSWORD: &str = "anonymous";
const FIRST_FUNCTION: u32 = 0x100;

/// The functions `DRTYSCKF.IRX` registers, as (service, function); a function's id is
/// `FIRST_FUNCTION` plus its index.
const FUNCTIONS: &[(&[u8; 4], &[u8; 4])] = &[
    (b"netw", b"crea"),
    (b"netw", b"dest"),
    (b"netw", b"star"),
    (b"netw", b"shut"),
    (b"netw", b"stat"),
    (b"netw", b"list"),
    (b"http", b"crea"),
    (b"http", b"dest"),
    (b"http", b"get "),
    (b"http", b"info"),
    (b"http", b"data"),
    (b"sess", b"crea"),
    (b"sess", b"dest"),
    (b"sess", b"stat"),
    (b"sess", b"conn"),
    (b"sess", b"disc"),
    (b"sess", b"send"),
    (b"sess", b"recv"),
    (b"ping", b"crea"),
    (b"ping", b"dest"),
    (b"ping", b"requ"),
    (b"ping", b"resp"),
    (b"name", b"look"),
    (b"name", b"done"),
    (b"name", b"free"),
    (b"name", b"addr"),
    (b"mngl", b"crea"),
    (b"mngl", b"dest"),
    (b"mngl", b"conn"),
    (b"mngl", b"cmpl"),
    (b"gmlk", b"crea"),
    (b"gmlk", b"dest"),
    (b"gmlk", b"stat"),
    (b"gmlk", b"send"),
    (b"gmlk", b"recv"),
    (b"gmlk", b"ctrl"),
    (b"gmut", b"crea"),
    (b"gmut", b"dest"),
    (b"gmut", b"rset"),
    (b"gmut", b"conn"),
    (b"gmut", b"comp"),
    (b"gmut", b"stat"),
    (b"gmut", b"tabl"),
    (b"gmut", b"advt"),
    (b"gmut", b"with"),
    (b"gmut", b"loca"),
    (b"gmut", b"quer"),
];

/// The game's own lobby port; a connection to it goes to the configured port instead.
const STOCK_LOBBY_PORT: u16 = 11000;
/// How long a connect may take (the game's caller is not suspended meanwhile).
const CONNECT_TIMEOUT: Duration = Duration::from_millis(1500);
/// A lobby message: `type[4] sub[4] size-be[4] body`, the size counting the header.
const MESSAGE_HEADER: usize = 12;
const MESSAGE_MAX: usize = 0x1_0000;
/// The most bytes held for one connection before reading stops (the socket holds the rest).
const HELD_MAX: usize = 0x4_0000;
/// What the IOP side leaves in a connection's input once the connect has completed: one
/// header-only message of type and sub -1. The game answers it by sending its `skey`.
const CONNECTED_MESSAGE: [u8; MESSAGE_HEADER] = [
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0x0c,
];
/// A network configuration entry (`netw`/`list`): its index (from 1), two names and its path.
const CONFIG_ENTRY: usize = 256;
const CONFIG_NAME: usize = 4;
const CONFIG_NAME2: usize = 66;
const CONFIG_PATH: usize = 128;
/// A locally administered address for `netw`/`stat` `macx`.
const MAC: [u8; 6] = [0x02, 0x0c, 0x29, 0x4f, 0x4e, 0x4c];
/// `sockaddr_in` as the IOP writes it: family (big-endian), port, address.
const SOCKADDR: usize = 16;
const AF_INET: u8 = 2;
/// A ping is answered on the second response poll after its request.
const PING_POLLS: u32 = 2;
/// A ping response starts with four words: the answering address, the time, the request's
/// sequence number and a spare. The game subtracts this size from the response's length before
/// it copies the payload, so a response is never shorter than it.
const PING_HEADER: usize = 16;

/// One request's answer: the status word, the bytes for the caller's output buffer, and
/// bytes to put elsewhere in the game's memory (the race link's status areas and records).
#[derive(Debug, Default, PartialEq)]
pub struct Answer {
    pub status: u32,
    pub out: Vec<u8>,
    pub writes: Vec<link::Write>,
}

impl Answer {
    fn status(status: u32) -> Self {
        Self {
            status,
            ..Self::default()
        }
    }

    fn out(out: Vec<u8>) -> Self {
        Self {
            out,
            ..Self::default()
        }
    }
}

#[derive(Default)]
struct Session {
    stream: Option<TcpStream>,
    /// Bytes read from the socket and not yet handed over.
    held: Vec<u8>,
    /// A replay's connection: the port it was made to (0: not connected).
    scripted: u16,
}

struct Ping {
    payload: Vec<u8>,
    polls: u32,
    target: Ipv4Addr,
    sequence: u32,
}

/// The network service.
pub struct Net {
    server: SocketAddrV4,
    trace: bool,
    started: bool,
    next_handle: u32,
    sessions: HashMap<u32, Session>,
    pings: HashMap<u32, Ping>,
    /// A random id for this run, added to the login messages (the lobby keys names on it).
    device: String,
    links: link::Links,
    replay: Option<(replay::Lobby, replay::Race)>,
}

impl Net {
    /// The service for `SSX3_ONLINE=<host>:<port>` (`spec`), or `None` when the host cannot be
    /// resolved to an IPv4 address on this host or a private network (the prototype talks to
    /// a lobby you run yourself, never to one on the internet). `trace` logs every request
    /// that is not a poll.
    pub fn new(spec: &str, trace: bool) -> Option<Net> {
        let server = spec.to_socket_addrs().ok()?.find_map(|a| match a {
            SocketAddr::V4(v4) if v4.ip().is_loopback() || v4.ip().is_private() => Some(v4),
            _ => None,
        })?;
        Some(Net {
            server,
            trace,
            started: false,
            next_handle: 0,
            sessions: HashMap::new(),
            pings: HashMap::new(),
            device: random_hex(),
            links: link::Links::new(*server.ip(), trace),
            replay: None,
        })
    }

    /// The service replaying the session record `text` ([`replay`]): no sockets, no real
    /// time. `Err` says why the record cannot be read.
    pub fn replay(text: &str, trace: bool) -> Result<Net, String> {
        let replay = replay::load(text)?;
        Ok(Net {
            server: SocketAddrV4::new(Ipv4Addr::LOCALHOST, STOCK_LOBBY_PORT),
            trace,
            started: false,
            next_handle: 0,
            sessions: HashMap::new(),
            pings: HashMap::new(),
            device: String::new(),
            links: link::Links::offline(trace),
            replay: Some(replay),
        })
    }

    /// Is this a replay? A replay runs as fast as the host does.
    pub fn replaying(&self) -> bool {
        self.replay.is_some()
    }

    /// A replay that has played its record out.
    pub fn replay_finished(&self) -> bool {
        self.replay
            .as_ref()
            .is_some_and(|(lobby, race)| race.finished(lobby.report.is_some()))
    }

    /// A replay's report (the referee's), as lines of text.
    pub fn replay_report(&self) -> Option<String> {
        let (lobby, race) = self.replay.as_ref()?;
        Some(race.report(lobby.report.as_deref()))
    }

    pub fn server(&self) -> SocketAddrV4 {
        self.server
    }

    /// Has the game started the network interface (`netw/star`)? From then on it runs
    /// against real time (the lobby's and the other player's).
    pub fn started(&self) -> bool {
        self.started
    }

    /// The periodic work (every VBlank): the race links' traffic. Returns the bytes to put
    /// in the game's memory.
    pub fn pump(&mut self) -> Vec<link::Write> {
        // A replay's other player says nothing until the game has its packet link.
        let linked = self.links.linked();
        if let Some((_, race)) = self.replay.as_mut().filter(|_| !linked) {
            race.unlinked();
        }
        if let Some((_, race)) = self.replay.as_mut().filter(|_| linked) {
            // The other player is there until its last recorded packet has been handed over.
            if race.other_present() {
                self.links.keep_alive();
            }
            for packet in race.release() {
                self.links.inject(packet);
            }
        }
        self.links.pump()
    }

    /// The account name of this run: generated from the device id, so two runs differ and
    /// nothing is kept on the memory card. The game's account names hold 16 characters.
    pub fn account_name(&self) -> String {
        if let Some((lobby, _)) = &self.replay {
            return lobby.name().to_string();
        }
        format!("Rider{}", self.device[..6].to_ascii_uppercase())
    }

    /// The function table as the game reads it: 16-byte entries of index, service, function
    /// and the function's id, little-endian.
    pub fn table() -> Vec<u8> {
        let mut t = Vec::with_capacity(FUNCTIONS.len() * 16);
        for (i, (service, function)) in FUNCTIONS.iter().enumerate() {
            for w in [
                i as u32,
                fourcc(service),
                fourcc(function),
                FIRST_FUNCTION + i as u32,
            ] {
                t.extend_from_slice(&w.to_le_bytes());
            }
        }
        t
    }

    /// Answer request `id` (an id from the table) with its two argument words and data; at
    /// most `room` bytes of output.
    pub fn call(&mut self, id: u32, args: [u32; 2], data: &[u8], room: usize) -> Answer {
        if id == FUNCTION_TABLE {
            let table = Self::table();
            if room < table.len() {
                return Answer::default();
            }
            return Answer {
                status: FUNCTIONS.len() as u32,
                out: table,
                ..Answer::default()
            };
        }
        if id == ACCOUNT_NAME || id == ACCOUNT_PASSWORD {
            let mut out = if id == ACCOUNT_NAME {
                self.account_name().into_bytes()
            } else {
                PASSWORD.as_bytes().to_vec()
            };
            out.push(0);
            if room < out.len() {
                return Answer::default();
            }
            return Answer::out(out);
        }
        if (REPLAY_SAMPLE..=REPLAY_RIDER).contains(&id) {
            let Some((_, race)) = &mut self.replay else {
                return Answer::default();
            };
            if id == REPLAY_CHECK {
                race.check(args[0], args[1]);
                return Answer::status(1);
            }
            if id == REPLAY_RIDER {
                race.rider(args[0] as usize, args[1]);
                return Answer::default();
            }
            return match race.sample() {
                Some(sample) if sample.len() <= room => Answer {
                    status: sample.len() as u32,
                    out: sample,
                    ..Answer::default()
                },
                _ => Answer::default(),
            };
        }
        let Some((service, function)) = id
            .checked_sub(FIRST_FUNCTION)
            .and_then(|i| FUNCTIONS.get(i as usize))
        else {
            eprintln!("[net] unknown function id {id:#x}");
            return Answer::default();
        };
        let (answer, poll) = match (*service, *function) {
            (b"netw", f) => (self.network(f, args, data, room), f == b"stat"),
            (b"name", f) => (self.name(f, room), f == b"done"),
            (b"sess", f) => {
                let a = self.session(f, args, data, room);
                let quiet = match f {
                    b"recv" => a.out.is_empty(),
                    b"stat" => true,
                    _ => false,
                };
                (a, quiet)
            }
            (b"ping", f) => {
                let a = self.ping(f, args, data, room);
                let quiet = f == b"resp" && a.out.is_empty();
                (a, quiet)
            }
            (b"gmut", f) => {
                let a = self.connection(f, args);
                (a, f == b"comp")
            }
            (b"gmlk", f) => (self.packet_link(f, args, data, room), f != b"crea"),
            // A handle for each object; nothing behind it.
            (_, b"crea") => (Answer::status(self.handle()), false),
            _ => (Answer::default(), false),
        };
        if self.trace && !poll {
            eprintln!(
                "[net] {}/{} args {:#x} {:#x} data {} -> status {:#x} out {}{}",
                String::from_utf8_lossy(*service),
                String::from_utf8_lossy(*function),
                args[0],
                args[1],
                describe(data),
                answer.status,
                answer.out.len(),
                if answer.out.len() >= MESSAGE_HEADER && *function == b"recv" {
                    format!(" {}", describe(&answer.out))
                } else {
                    String::new()
                }
            );
        }
        answer
    }

    fn handle(&mut self) -> u32 {
        self.next_handle += 1;
        self.next_handle
    }

    /// `netw`: the network interface. Status queries (`args[1]` names one) report an interface
    /// that is up from `star` to `shut`.
    fn network(&mut self, function: &[u8; 4], args: [u32; 2], data: &[u8], room: usize) -> Answer {
        match function {
            b"star" => self.started = true,
            b"shut" => self.started = false,
            b"stat" => {
                let up = self.started as u32;
                return match &args[1].to_be_bytes() {
                    b"host" => Answer::status(2 * up),
                    b"conn" | b"onln" => Answer::status(up),
                    b"addr" => Answer::status(up * u32::from(Ipv4Addr::LOCALHOST)),
                    b"macx" if room >= MAC.len() => Answer::out(MAC.to_vec()),
                    _ => Answer::default(),
                };
            }
            b"list" => {
                // One configuration, on the card in slot 1.
                if cstr(data) != b"mc0:" || room < CONFIG_ENTRY {
                    return Answer::default();
                }
                let mut entry = vec![0u8; CONFIG_ENTRY];
                entry[..4].copy_from_slice(&1u32.to_le_bytes());
                for (at, text) in [
                    (CONFIG_NAME, &b"Broadband"[..]),
                    (CONFIG_NAME2, b"Broadband"),
                    (CONFIG_PATH, b"mc0:Broadband#0"),
                ] {
                    entry[at..at + text.len()].copy_from_slice(text);
                }
                return Answer {
                    status: 1,
                    out: entry,
                    ..Answer::default()
                };
            }
            _ => {}
        }
        Answer::default()
    }

    /// `name`: host name lookups. Whatever the name, the answer is the configured server.
    fn name(&mut self, function: &[u8; 4], room: usize) -> Answer {
        match function {
            b"done" => Answer::status(1),
            b"addr" => {
                let address = u32::from(*self.server.ip());
                Answer {
                    status: address,
                    out: if room >= 4 {
                        address.to_le_bytes().to_vec()
                    } else {
                        Vec::new()
                    },
                    ..Answer::default()
                }
            }
            _ => Answer::default(),
        }
    }

    /// `sess`: lobby and buddy connections (TCP), by handle (`args[0]`).
    fn session(&mut self, function: &[u8; 4], args: [u32; 2], data: &[u8], room: usize) -> Answer {
        let handle = args[0];
        match function {
            b"crea" => {
                let h = self.handle();
                self.sessions.insert(h, Session::default());
                Answer::status(h)
            }
            b"dest" => {
                self.sessions.remove(&handle);
                Answer::default()
            }
            b"disc" => {
                if let Some(s) = self.sessions.get_mut(&handle) {
                    *s = Session::default();
                }
                Answer::default()
            }
            b"conn" => Answer::status(self.connect(handle, data) as u32),
            b"stat" => {
                // The peer's and our own address.
                if room < 2 * SOCKADDR {
                    return Answer::default();
                }
                let mut out = vec![0u8; 2 * SOCKADDR];
                let scripted = self.sessions.get(&handle).map_or(0, |s| s.scripted);
                if scripted != 0 {
                    for (at, port) in [(0, scripted), (SOCKADDR, 0x8000 | handle as u16)] {
                        out[at + 1] = AF_INET;
                        out[at + 2..at + 4].copy_from_slice(&port.to_be_bytes());
                        out[at + 4..at + 8].copy_from_slice(&Ipv4Addr::LOCALHOST.octets());
                    }
                }
                if let Some(stream) = self.sessions.get(&handle).and_then(|s| s.stream.as_ref()) {
                    for (at, address) in [(0, stream.peer_addr()), (SOCKADDR, stream.local_addr())]
                    {
                        if let Ok(SocketAddr::V4(a)) = address {
                            out[at + 1] = AF_INET;
                            out[at + 2..at + 4].copy_from_slice(&a.port().to_be_bytes());
                            out[at + 4..at + 8].copy_from_slice(&a.ip().octets());
                        }
                    }
                }
                Answer::out(out)
            }
            b"send" if self.replay.is_some() => {
                let Some(s) = self.sessions.get_mut(&handle).filter(|s| s.scripted != 0) else {
                    return Answer::default();
                };
                let (lobby, _) = self.replay.as_mut().unwrap();
                for reply in lobby.sent(handle, data) {
                    s.held.extend_from_slice(&reply);
                }
                Answer::status(data.len() as u32)
            }
            b"send" => {
                let wire = with_device(data, &self.device);
                let sent = self
                    .sessions
                    .get_mut(&handle)
                    .and_then(|s| s.stream.as_mut())
                    .is_some_and(|stream| send_all(stream, &wire));
                Answer::status(if sent { data.len() as u32 } else { 0 })
            }
            b"recv" => {
                let message = self
                    .sessions
                    .get_mut(&handle)
                    .and_then(|s| s.receive(room))
                    .unwrap_or_default();
                // A pairing names the relay route of its race link.
                if message.starts_with(b"+ses") {
                    self.links.route = link::Route::of(&message);
                }
                Answer::out(message)
            }
            _ => Answer::default(),
        }
    }

    /// Connect session `handle` to the `sockaddr_in` in `data`. Only the configured server is
    /// ever dialled. Returns true on failure (the status the game expects).
    fn connect(&mut self, handle: u32, data: &[u8]) -> bool {
        if data.len() < 8 {
            return true;
        }
        let asked_port = u16::from_be_bytes([data[2], data[3]]);
        let asked = Ipv4Addr::new(data[4], data[5], data[6], data[7]);
        if let Some((lobby, _)) = &mut self.replay {
            lobby.connected(handle, asked_port);
            self.sessions.insert(
                handle,
                Session {
                    stream: None,
                    held: CONNECTED_MESSAGE.to_vec(),
                    scripted: asked_port.max(1),
                },
            );
            return false;
        }
        if asked != *self.server.ip() {
            eprintln!("[net] connect to {asked}:{asked_port} refused: not the SSX3_ONLINE server");
            return true;
        }
        let port = if asked_port == STOCK_LOBBY_PORT {
            self.server.port()
        } else {
            asked_port
        };
        let to = SocketAddr::V4(SocketAddrV4::new(asked, port));
        let stream = TcpStream::connect_timeout(&to, CONNECT_TIMEOUT).and_then(|s| {
            s.set_nonblocking(true)?;
            s.set_nodelay(true)?;
            Ok(s)
        });
        match stream {
            Ok(stream) => {
                if let Ok(SocketAddr::V4(local)) = stream.local_addr() {
                    self.links.local = *local.ip();
                }
                self.sessions.insert(
                    handle,
                    Session {
                        stream: Some(stream),
                        held: CONNECTED_MESSAGE.to_vec(),
                        scripted: 0,
                    },
                );
                false
            }
            Err(e) => {
                eprintln!("[net] connect to {to} failed: {e}");
                true
            }
        }
    }

    /// `gmut`: the connection to the other player (`args[0]` its handle, `args[1]` the mode
    /// on connect).
    fn connection(&mut self, function: &[u8; 4], args: [u32; 2]) -> Answer {
        match function {
            b"crea" => return Answer::status(self.handle()),
            b"conn" => self.links.connect(args[0], args[1]),
            b"comp" => return Answer::status(self.links.complete(args[0])),
            b"dest" => self.links.destroy(args[0]),
            _ => {}
        }
        Answer::default()
    }

    /// `gmlk`: the packet link (`args[0]` its handle; on create the connection's reference
    /// and `args[1]` the buffer size; on receive `args[1]` the record's address).
    fn packet_link(
        &mut self,
        function: &[u8; 4],
        args: [u32; 2],
        data: &[u8],
        room: usize,
    ) -> Answer {
        match function {
            b"crea" => {
                let h = self.handle();
                if !self.links.create(h, args[0], args[1], data) {
                    eprintln!(
                        "[net] race link: gmlk/crea on {:#x}, not a connection",
                        args[0]
                    );
                }
                Answer::status(h)
            }
            b"stat" if self.links.is_link(args[0]) && room >= 0x150 => {
                Answer::out(self.links.stat(args[0]))
            }
            b"send" => {
                if let Some((_, race)) = &mut self.replay {
                    if self.links.is_link(args[0]) && !data.is_empty() {
                        race.sent(data);
                    }
                }
                let (status, write) = self.links.send(args[0], data);
                Answer {
                    status,
                    writes: write.into_iter().collect(),
                    ..Answer::default()
                }
            }
            b"recv" => Answer {
                writes: self.links.arm(args[0], args[1]).into_iter().collect(),
                ..Answer::default()
            },
            b"dest" => {
                self.links.destroy(args[0]);
                Answer::default()
            }
            _ => Answer::default(),
        }
    }

    /// `ping`: a request's payload comes back as its response a couple of polls later.
    fn ping(&mut self, function: &[u8; 4], args: [u32; 2], data: &[u8], room: usize) -> Answer {
        let handle = args[0];
        match function {
            b"crea" => return Answer::status(self.handle()),
            b"dest" => {
                self.pings.remove(&handle);
            }
            b"requ" => {
                // The request's sequence number is its answer; the game matches the response
                // against it.
                let sequence = self.handle();
                self.pings.insert(
                    handle,
                    Ping {
                        payload: data.to_vec(),
                        polls: 0,
                        target: Ipv4Addr::from(args[1]),
                        sequence,
                    },
                );
                return Answer::status(sequence);
            }
            b"resp" => {
                // Only the lobby is ever pinged for real: the game asks whether its own line
                // is up when the other player goes quiet. The lobby answers while a
                // connection to it is open; any other address never answers.
                let reachable = self
                    .sessions
                    .values()
                    .any(|s| s.stream.is_some() || s.scripted != 0);
                if let Some(p) = self.pings.get_mut(&handle) {
                    p.polls += 1;
                    let answers = p.target == *self.server.ip() && reachable;
                    if p.polls >= PING_POLLS && room >= PING_HEADER {
                        let p = self.pings.remove(&handle).unwrap();
                        if answers {
                            let mut out = Vec::with_capacity(PING_HEADER + p.payload.len());
                            out.extend_from_slice(&u32::from(p.target).to_le_bytes());
                            out.extend_from_slice(&1u32.to_le_bytes());
                            out.extend_from_slice(&p.sequence.to_le_bytes());
                            out.extend_from_slice(&0u32.to_le_bytes());
                            out.extend_from_slice(&p.payload);
                            out.truncate(room);
                            return Answer::out(out);
                        }
                    }
                }
            }
            _ => {}
        }
        Answer::default()
    }
}

impl Session {
    /// The next whole message, if one has arrived and fits in `room`. A size that cannot be a
    /// message closes the connection.
    fn receive(&mut self, room: usize) -> Option<Vec<u8>> {
        if let Some(stream) = self.stream.as_mut() {
            let mut buf = [0u8; 0x4000];
            while self.held.len() < HELD_MAX {
                match stream.read(&mut buf) {
                    Ok(0) => {
                        self.stream = None;
                        break;
                    }
                    Ok(n) => self.held.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => {
                        self.stream = None;
                        break;
                    }
                }
            }
        }
        if self.held.len() < MESSAGE_HEADER {
            return None;
        }
        let size = u32::from_be_bytes(self.held[8..12].try_into().unwrap()) as usize;
        if !(MESSAGE_HEADER..=MESSAGE_MAX).contains(&size) {
            eprintln!("[net] bad message size {size}: connection closed");
            *self = Session::default();
            return None;
        }
        if self.held.len() < size || size > room {
            return None;
        }
        Some(self.held.drain(..size).collect())
    }
}

/// Write all of `bytes` to a non-blocking stream (lobby messages are small; a full socket
/// buffer is waited out briefly).
fn send_all(stream: &mut TcpStream, bytes: &[u8]) -> bool {
    let mut sent = 0;
    let mut waits = 0;
    while sent < bytes.len() {
        match stream.write(&bytes[sent..]) {
            Ok(0) => return false,
            Ok(n) => sent += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if e.kind() == ErrorKind::WouldBlock && waits < 100 => {
                waits += 1;
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(_) => return false,
        }
    }
    true
}

/// A login message (`auth` to the lobby, `AUTH` to the buddy server) with this run's device id
/// added as a `DID` line; anything else unchanged.
fn with_device(message: &[u8], device: &str) -> Vec<u8> {
    let login = message.len() > MESSAGE_HEADER
        && message.last() == Some(&0)
        && (message.starts_with(b"auth") || message.starts_with(b"AUTH"));
    if !login {
        return message.to_vec();
    }
    let mut wire = message[..message.len() - 1].to_vec();
    wire.extend_from_slice(format!("DID={device}\n\0").as_bytes());
    let size = wire.len() as u32;
    wire[8..12].copy_from_slice(&size.to_be_bytes());
    wire
}

/// The bytes up to the first NUL.
fn cstr(data: &[u8]) -> &[u8] {
    data.split(|&b| b == 0).next().unwrap_or(&[])
}

/// A request's data for the trace: a lobby message's type, a short string, or its length.
fn describe(data: &[u8]) -> String {
    let text = cstr(data);
    if data.len() >= MESSAGE_HEADER && data[..4].iter().all(|b| b.is_ascii_graphic()) {
        let body: String = data[MESSAGE_HEADER..]
            .iter()
            .take(160)
            .map(|&b| match b {
                b'\n' => ' ',
                0x20..=0x7e => b as char,
                _ => '.',
            })
            .collect();
        format!(
            "{}[{}] {body}",
            String::from_utf8_lossy(&data[..4]),
            data.len()
        )
    } else if !text.is_empty() && text.len() < 64 && text.iter().all(|b| (0x20..0x7f).contains(b)) {
        format!("{:?}", String::from_utf8_lossy(text))
    } else {
        format!("{} bytes", data.len())
    }
}

/// 32 random hex digits (the standard library's per-process hash keys and the clock).
fn random_hex() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut s = String::new();
    for salt in 0..2u64 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(salt);
        if let Ok(t) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            h.write_u128(t.as_nanos());
        }
        s.push_str(&format!("{:016x}", h.finish()));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn id(service: &[u8; 4], function: &[u8; 4]) -> u32 {
        let i = FUNCTIONS
            .iter()
            .position(|f| f.0 == service && f.1 == function)
            .unwrap();
        FIRST_FUNCTION + i as u32
    }

    fn sockaddr(a: SocketAddrV4) -> Vec<u8> {
        let mut s = vec![0u8; SOCKADDR];
        s[0] = AF_INET;
        s[2..4].copy_from_slice(&a.port().to_be_bytes());
        s[4..8].copy_from_slice(&a.ip().octets());
        s
    }

    #[test]
    fn only_local_or_private_servers() {
        assert!(Net::new("127.0.0.1:11000", false).is_some());
        assert!(Net::new("192.168.1.20:11000", false).is_some());
        assert!(Net::new("10.0.0.5:11000", false).is_some());
        assert!(Net::new("8.8.8.8:11000", false).is_none());
        assert!(Net::new("100.64.0.1:11000", false).is_none());
    }

    #[test]
    fn table_entries_name_their_ids() {
        let t = Net::table();
        assert_eq!(t.len(), FUNCTIONS.len() * 16);
        let word = |i: usize| u32::from_le_bytes(t[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!(word(1), fourcc(b"netw"));
        assert_eq!(word(2), fourcc(b"crea"));
        assert_eq!(word(3), FIRST_FUNCTION);
        let last = (FUNCTIONS.len() - 1) * 4;
        assert_eq!(word(last), FUNCTIONS.len() as u32 - 1);
        assert_eq!(word(last + 3), FIRST_FUNCTION + FUNCTIONS.len() as u32 - 1);
    }

    #[test]
    fn network_is_up_between_start_and_shutdown() {
        let mut n = Net::new("127.0.0.1:1", false).unwrap();
        let stat =
            |n: &mut Net, q: &[u8; 4]| n.call(id(b"netw", b"stat"), [0, fourcc(q)], &[], 0).status;
        assert_eq!(stat(&mut n, b"conn"), 0);
        n.call(id(b"netw", b"star"), [0, 0], b"mc0:Broadband#0\0", 0);
        assert_eq!(stat(&mut n, b"conn"), 1);
        assert_eq!(stat(&mut n, b"host"), 2);
        assert_eq!(stat(&mut n, b"addr"), 0x7f00_0001);
        n.call(id(b"netw", b"shut"), [0, 0], &[], 0);
        assert_eq!(stat(&mut n, b"onln"), 0);
        let list = n.call(id(b"netw", b"list"), [0, 0], b"mc0:\0", 4 * CONFIG_ENTRY);
        assert_eq!(list.status, 1);
        assert_eq!(&list.out[CONFIG_PATH..CONFIG_PATH + 15], b"mc0:Broadband#0");
        assert_eq!(
            n.call(id(b"netw", b"list"), [0, 0], b"mc1:\0", 4 * CONFIG_ENTRY)
                .status,
            0
        );
    }

    #[test]
    fn session_hands_over_one_message_at_a_time_and_only_dials_the_server() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let SocketAddr::V4(server) = listener.local_addr().unwrap() else {
            unreachable!()
        };
        let mut n = Net::new(&server.to_string(), false).unwrap();
        let h = n.call(id(b"sess", b"crea"), [0, 0], &[], 0).status;
        // Another host is refused; the stock lobby port goes to the configured one.
        let elsewhere = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 1), server.port());
        assert_eq!(
            n.call(id(b"sess", b"conn"), [h, 0], &sockaddr(elsewhere), 0)
                .status,
            1
        );
        let stock = SocketAddrV4::new(*server.ip(), STOCK_LOBBY_PORT);
        assert_eq!(
            n.call(id(b"sess", b"conn"), [h, 0], &sockaddr(stock), 0)
                .status,
            0
        );
        let (mut peer, _) = listener.accept().unwrap();
        let recv = |n: &mut Net| n.call(id(b"sess", b"recv"), [h, 0], &[], 0x1000).out;
        assert_eq!(recv(&mut n), CONNECTED_MESSAGE);
        assert!(recv(&mut n).is_empty());
        // Two messages in one write, the second one split.
        let one = b"addr\0\0\0\0\0\0\0\x10A=1\0";
        let two = b"skey\0\0\0\0\0\0\0\x0fB=\0";
        peer.write_all(one).unwrap();
        peer.write_all(&two[..5]).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(recv(&mut n), one);
        assert!(recv(&mut n).is_empty());
        peer.write_all(&two[5..]).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(recv(&mut n), two);
        // A send goes out as given; a login gets the device line.
        assert_eq!(
            n.call(id(b"sess", b"send"), [h, 0], one, 0).status,
            one.len() as u32
        );
        let mut got = [0u8; 16];
        peer.read_exact(&mut got).unwrap();
        assert_eq!(&got, one);
        let stat = n.call(id(b"sess", b"stat"), [h, 0], &[], 32).out;
        assert_eq!(&stat[2..4], &server.port().to_be_bytes());
    }

    #[test]
    fn account_is_generated_per_run_and_fits_the_game() {
        let mut n = Net::new("127.0.0.1:1", false).unwrap();
        let name = n.call(ACCOUNT_NAME, [0, 0], &[], 17).out;
        assert_eq!(name.last(), Some(&0));
        assert!(name.len() <= 17 && name.starts_with(b"Rider"));
        assert!(name[..name.len() - 1].iter().all(u8::is_ascii_alphanumeric));
        assert_eq!(
            n.call(ACCOUNT_PASSWORD, [0, 0], &[], 17).out,
            b"anonymous\0"
        );
        // No room, no string.
        assert!(n.call(ACCOUNT_NAME, [0, 0], &[], 4).out.is_empty());
    }

    #[test]
    fn login_messages_carry_the_device_id() {
        let auth = b"auth\0\0\0\0\0\0\0\x14NAME=x\n\0";
        let wire = with_device(auth, "00ff");
        assert_eq!(&wire[12..], b"NAME=x\nDID=00ff\n\0");
        assert_eq!(
            u32::from_be_bytes(wire[8..12].try_into().unwrap()) as usize,
            wire.len()
        );
        let other = b"pers\0\0\0\0\0\0\0\x14NAME=x\n\0";
        assert_eq!(with_device(other, "00ff"), other);
    }

    #[test]
    fn ping_answers_for_the_lobby_while_connected() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let SocketAddr::V4(server) = listener.local_addr().unwrap() else {
            unreachable!()
        };
        let mut n = Net::new(&server.to_string(), false).unwrap();
        let lobby = u32::from(*server.ip());
        let h = n.call(id(b"ping", b"crea"), [0, 0], &[], 0).status;
        // Not connected to the lobby: no answer, and the request is dropped.
        n.call(id(b"ping", b"requ"), [h, lobby], b"abcd", 0);
        assert!(n.call(id(b"ping", b"resp"), [h, 0], &[], 64).out.is_empty());
        assert!(n.call(id(b"ping", b"resp"), [h, 0], &[], 64).out.is_empty());
        // Connected: the header (address, time, the request's sequence number, spare), then
        // the payload, on the second poll.
        let s = n.call(id(b"sess", b"crea"), [0, 0], &[], 0).status;
        let mut to = [0u8; 16];
        to[1] = AF_INET;
        to[2..4].copy_from_slice(&server.port().to_be_bytes());
        to[4..8].copy_from_slice(&server.ip().octets());
        assert_eq!(n.call(id(b"sess", b"conn"), [s, 0], &to, 0).status, 0);
        let sequence = n.call(id(b"ping", b"requ"), [h, lobby], b"abcd", 0).status;
        assert_ne!(sequence, 0);
        assert!(n.call(id(b"ping", b"resp"), [h, 0], &[], 64).out.is_empty());
        let out = n.call(id(b"ping", b"resp"), [h, 0], &[], 64).out;
        assert_eq!(out.len(), PING_HEADER + 4);
        assert_eq!(out[0..4], lobby.to_le_bytes());
        assert_eq!(out[8..12], sequence.to_le_bytes());
        assert_eq!(&out[16..], b"abcd");
        assert!(n.call(id(b"ping", b"resp"), [h, 0], &[], 64).out.is_empty());
        // Another address never answers.
        n.call(id(b"ping", b"requ"), [h, 0x0a00_0001], b"abcd", 0);
        assert!(n.call(id(b"ping", b"resp"), [h, 0], &[], 64).out.is_empty());
        assert!(n.call(id(b"ping", b"resp"), [h, 0], &[], 64).out.is_empty());
    }
}
