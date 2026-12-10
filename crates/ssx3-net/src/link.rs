//! The race link: the game's `gmut` (set up a connection to the other player) and `gmlk` (the
//! packet link over it) requests, carried over UDP through the lobby's relay.
//!
//! The lobby pairs two players with a `+ses` message that names a relay port on the lobby
//! host, a role (`0` or `1`) and a token ([`Route`]). Each side enrols its socket with the
//! relay (`SSX3RLY2` + role + token, answered by a challenge `SSX3CHL1` + role + 8 bytes, which
//! is proven with `SSX3PRF1` + role + the 8 bytes + token); from then on the relay forwards
//! the four datagram kinds between the two sockets: `O5HI` (hello, from the connecting side
//! until answered), `O5OK` (its answer), `O5KA` (keep-alive, once a second) and `O5PK` + one of
//! the game's packets.
//!
//! What the game sees is what `DRTYSCKF.IRX` gave it: `gmut/comp` turns non-zero once the
//! other side has answered; `gmlk/send` takes one packet and reports the bytes accepted so
//! far in the link's status area; `gmlk/recv` arms one record in the game's memory, which is
//! filled with whole packets when some have arrived ([`Links::pump`], every VBlank); and
//! `gmlk/stat` gives the link's clock, last-receive time and state. The memory writes are
//! returned as [`Write`]s for the caller to apply.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

/// Bytes to put in the game's memory at an address.
pub type Write = (u32, Vec<u8>);

const REGISTER: &[u8; 8] = b"SSX3RLY2";
const CHALLENGE: &[u8; 8] = b"SSX3CHL1";
const PROOF: &[u8; 8] = b"SSX3PRF1";
const CHALLENGE_BYTES: usize = 8;
const TOKEN_BYTES: usize = 32;

const HELLO: &[u8; 4] = b"O5HI";
const HELLO_ANSWER: &[u8; 4] = b"O5OK";
const KEEP_ALIVE: &[u8; 4] = b"O5KA";
const PACKET: &[u8; 4] = b"O5PK";

/// Enrolment and hello are repeated this often until answered; enrolment is given up after
/// `REGISTER_FOR` (the relay's own bound).
const RETRY: Duration = Duration::from_millis(250);
const REGISTER_FOR: Duration = Duration::from_secs(30);
const KEEP_ALIVE_EVERY: Duration = Duration::from_secs(1);
/// At most this many datagrams are read per socket per pump, and this many packets wait for
/// the game (the oldest go first).
const READS_PER_PUMP: usize = 64;
const QUEUE_MAX: usize = 512;

/// `gmut/conn` modes: bit 0 listens, bit 1 connects (and sends the hellos).
const MODE_CONNECT: u32 = 2;
/// What `gmut/comp` answers once connected: this with the `gmut` handle in the low bits.
/// `gmlk/crea` is given it back.
const COMM_REF: u32 = 0x00c0_0000;

/// `gmlk/stat`: the link's status block.
const STAT_BYTES: usize = 0x150;
const STAT_NOW: usize = 0;
const STAT_LAST_RECEIVE: usize = 0x20;
const STAT_CONNECTED: usize = 0x44;
const STAT_OPEN: usize = 0x45;

/// A receive record in the game's memory: a 16-byte header {address of the trailer, 0,
/// sequence, bytes}, the packets, padding to 16 bytes and a trailer {address of the record,
/// 0, sequence, bytes}.
const RECORD_HEADER: usize = 16;

/// The relay route of the current pairing, from the lobby's `+ses` message.
#[derive(Debug, PartialEq)]
pub struct Route {
    port: u16,
    role: u8,
    token: String,
}

impl Route {
    /// The route a `+ses` message names (`RLYPORT`, `RLYROLE`, `RLYTOK`), if it names one.
    pub fn of(message: &[u8]) -> Option<Route> {
        let body = String::from_utf8_lossy(message.get(12..)?).into_owned();
        let field = |key: &str| {
            body.split(['\n', '\0'])
                .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
        };
        let port: u16 = field("RLYPORT")?.parse().ok().filter(|p| *p != 0)?;
        let role = match field("RLYROLE")? {
            "0" => b'0',
            "1" => b'1',
            _ => return None,
        };
        let token = field("RLYTOK")?;
        let hex = token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        (token.len() == TOKEN_BYTES && hex).then(|| Route {
            port,
            role,
            token: token.to_string(),
        })
    }

    fn register(&self) -> Vec<u8> {
        let mut d = REGISTER.to_vec();
        d.push(self.role);
        d.extend_from_slice(self.token.as_bytes());
        d
    }

    /// The proof for a challenge datagram of this role; `None` for anything else.
    fn proof(&self, datagram: &[u8]) -> Option<Vec<u8>> {
        let nonce = datagram
            .strip_prefix(CHALLENGE)?
            .strip_prefix(&[self.role])?;
        if nonce.len() != CHALLENGE_BYTES {
            return None;
        }
        let mut d = PROOF.to_vec();
        d.push(self.role);
        d.extend_from_slice(nonce);
        d.extend_from_slice(self.token.as_bytes());
        Some(d)
    }
}

/// One `gmut` connection: a UDP socket to the relay (none in a replay).
struct Util {
    socket: Option<UdpSocket>,
    relay: SocketAddr,
    mode: u32,
    connected: bool,
    since: Instant,
    registered: Option<Instant>,
    said: Option<Instant>,
    last_receive: u32,
    /// Packets that arrived before the game made its link.
    early: Vec<Vec<u8>>,
}

/// One `gmlk` link over a `gmut` connection.
struct Link {
    util: u32,
    status: u32,
    room: usize,
    sent: u32,
    armed: Option<u32>,
    sequence: u32,
    waiting: Vec<Vec<u8>>,
}

/// All race links of the service.
pub struct Links {
    server: Ipv4Addr,
    /// This host's address on the interface that reaches the lobby (taken from the lobby
    /// connection). The race link's socket is bound to it and to nothing wider.
    pub local: Ipv4Addr,
    trace: bool,
    epoch: Instant,
    pub route: Option<Route>,
    /// A replay: no sockets; the other side's packets come from [`Links::inject`] and the
    /// link clock counts VBlanks ([`Links::pump`] calls), so a replay does not depend on how
    /// fast the host runs it.
    offline: bool,
    pumps: u64,
    utils: HashMap<u32, Util>,
    links: HashMap<u32, Link>,
}

/// A VBlank on the link clock of a replay, in milliseconds.
const VBLANK_MS: f64 = 16.68335;

impl Links {
    pub fn new(server: Ipv4Addr, trace: bool) -> Links {
        Links {
            server,
            local: Ipv4Addr::LOCALHOST,
            trace,
            epoch: Instant::now(),
            route: None,
            offline: false,
            pumps: 0,
            utils: HashMap::new(),
            links: HashMap::new(),
        }
    }

    /// The links of a replay: connected at once, to nothing.
    pub fn offline(trace: bool) -> Links {
        Links {
            offline: true,
            ..Links::new(Ipv4Addr::LOCALHOST, trace)
        }
    }

    /// The link clock: milliseconds since the service started (never 0).
    fn now(&self) -> u32 {
        if self.offline {
            return (self.pumps as f64 * VBLANK_MS) as u32 + 1;
        }
        self.epoch.elapsed().as_millis() as u32 + 1
    }

    /// A replay: the other side is still there (the relay forwards its keep-alives once a
    /// second; here every VBlank counts as one).
    pub fn keep_alive(&mut self) {
        let now_ms = self.now();
        for u in self.utils.values_mut() {
            u.last_receive = now_ms;
        }
    }

    /// A replay: `packet` has arrived from the other side.
    pub fn inject(&mut self, packet: Vec<u8>) {
        let now_ms = self.now();
        for (handle, u) in &mut self.utils {
            u.last_receive = now_ms;
            let mut taken = false;
            for l in self.links.values_mut().filter(|l| l.util == *handle) {
                queue(&mut l.waiting, packet.clone());
                taken = true;
            }
            if !taken {
                queue(&mut u.early, packet.clone());
            }
        }
    }

    /// `gmut/conn`: open the socket of `util` towards the pairing's relay. The address the
    /// game names is not used: the relay on the lobby host is the only peer.
    pub fn connect(&mut self, util: u32, mode: u32) {
        self.utils.remove(&util);
        if self.offline {
            self.utils.insert(
                util,
                Util {
                    socket: None,
                    relay: SocketAddr::V4(SocketAddrV4::new(self.server, 0)),
                    mode,
                    connected: true,
                    since: Instant::now(),
                    registered: None,
                    said: None,
                    last_receive: self.now(),
                    early: Vec::new(),
                },
            );
            return;
        }
        let Some(route) = &self.route else {
            eprintln!("[net] race link: the lobby named no relay; not connecting");
            return;
        };
        // Bound to the one interface the lobby connection uses (the loopback one for a lobby
        // on this host), never to every interface.
        let relay = SocketAddr::V4(SocketAddrV4::new(self.server, route.port));
        let socket = UdpSocket::bind((self.local, 0)).and_then(|s| {
            s.set_nonblocking(true)?;
            Ok(s)
        });
        match socket {
            Ok(socket) => {
                if self.trace {
                    eprintln!(
                        "[net] race link {util}: mode {mode:#x}, relay {relay}, role {}",
                        route.role as char
                    );
                }
                self.utils.insert(
                    util,
                    Util {
                        socket: Some(socket),
                        relay,
                        mode,
                        connected: false,
                        since: Instant::now(),
                        registered: None,
                        said: None,
                        last_receive: 0,
                        early: Vec::new(),
                    },
                );
            }
            Err(e) => eprintln!("[net] race link: no socket: {e}"),
        }
    }

    /// `gmut/comp`: the connection's reference once the other side has answered, else 0.
    pub fn complete(&self, util: u32) -> u32 {
        match self.utils.get(&util) {
            Some(u) if u.connected => COMM_REF | util,
            _ => 0,
        }
    }

    /// `gmlk/crea`: link `handle` over the connection `comm` refers to, with a buffer of
    /// `size` bytes and its status area at the address in `data`. False when `comm` is not a
    /// connection's reference.
    pub fn create(&mut self, handle: u32, comm: u32, size: u32, data: &[u8]) -> bool {
        let util = comm & 0xffff;
        if comm & !0xffff != COMM_REF || !self.utils.contains_key(&util) {
            return false;
        }
        let status = data
            .get(..4)
            .map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()));
        let room = ((size + 15) & 0x7ff0) as usize;
        let waiting = std::mem::take(&mut self.utils.get_mut(&util).unwrap().early);
        if self.trace {
            eprintln!(
                "[net] race link {util}: packet link {handle}, buffer {room:#x}, {} early packets",
                waiting.len()
            );
        }
        self.links.insert(
            handle,
            Link {
                util,
                status,
                room,
                sent: 0,
                armed: None,
                sequence: 0,
                waiting,
            },
        );
        true
    }

    pub fn is_link(&self, link: u32) -> bool {
        self.links.contains_key(&link)
    }

    /// Has the game made a packet link?
    pub fn linked(&self) -> bool {
        !self.links.is_empty()
    }

    /// `gmlk/stat`: the status block of `link`.
    pub fn stat(&self, link: u32) -> Vec<u8> {
        let mut out = vec![0u8; STAT_BYTES];
        out[STAT_NOW..STAT_NOW + 4].copy_from_slice(&self.now().to_le_bytes());
        let util = self.links.get(&link).and_then(|l| self.utils.get(&l.util));
        if let Some(u) = util.filter(|u| u.connected) {
            out[STAT_LAST_RECEIVE..STAT_LAST_RECEIVE + 4]
                .copy_from_slice(&u.last_receive.to_le_bytes());
            out[STAT_CONNECTED] = 1;
            out[STAT_OPEN] = 1;
        }
        out
    }

    /// `gmlk/send`: one packet to the other side. The bytes accepted, and the write that
    /// reports the running total in the link's status area.
    pub fn send(&mut self, link: u32, packet: &[u8]) -> (u32, Option<Write>) {
        let Some(l) = self.links.get_mut(&link) else {
            return (0, None);
        };
        if let Some(u) = self.utils.get(&l.util).filter(|_| !packet.is_empty()) {
            let mut d = PACKET.to_vec();
            d.extend_from_slice(packet);
            if let Some(socket) = &u.socket {
                let _ = socket.send_to(&d, u.relay);
            }
        }
        l.sent = l.sent.wrapping_add(packet.len() as u32);
        let mut header = l.sent.to_le_bytes().to_vec();
        header.resize(16, 0);
        let write = (l.status != 0).then_some((l.status, header));
        (packet.len() as u32, write)
    }

    /// `gmlk/recv`: arm one record at `at` for `link`; filled at once when packets wait.
    pub fn arm(&mut self, link: u32, at: u32) -> Option<Write> {
        let l = self.links.get_mut(&link)?;
        l.sequence = l.sequence.wrapping_add(1);
        l.armed = Some(at);
        l.deliver()
    }

    /// `gmlk/dest` and `gmut/dest`.
    pub fn destroy(&mut self, handle: u32) {
        self.links.remove(&handle);
        if self.utils.remove(&handle).is_some() {
            self.links.retain(|_, l| l.util != handle);
        }
    }

    /// The periodic work: enrol, say hello, keep alive, take what has arrived and fill the
    /// armed records. Returns the memory writes.
    pub fn pump(&mut self) -> Vec<Write> {
        self.pumps += 1;
        let now_ms = self.now();
        let now = Instant::now();
        let due = |last: Option<Instant>, every: Duration| {
            last.is_none_or(|t| now.duration_since(t) >= every)
        };
        for (handle, u) in &mut self.utils {
            let Some(route) = &self.route else { continue };
            let Some(socket) = &u.socket else { continue };
            if !u.connected {
                if now.duration_since(u.since) < REGISTER_FOR && due(u.registered, RETRY) {
                    u.registered = Some(now);
                    let _ = socket.send_to(&route.register(), u.relay);
                }
                if u.mode & MODE_CONNECT != 0 && due(u.said, RETRY) {
                    u.said = Some(now);
                    let _ = socket.send_to(HELLO, u.relay);
                }
            } else if due(u.said, KEEP_ALIVE_EVERY) {
                u.said = Some(now);
                let _ = socket.send_to(KEEP_ALIVE, u.relay);
            }
            let mut buf = [0u8; 2048];
            for _ in 0..READS_PER_PUMP {
                let Ok((n, from)) = socket.recv_from(&mut buf) else {
                    break;
                };
                let d = &buf[..n];
                // Only the relay is listened to.
                if from != u.relay || n < 4 {
                    continue;
                }
                if let Some(proof) = route.proof(d) {
                    let _ = socket.send_to(&proof, u.relay);
                    continue;
                }
                let was = u.connected;
                match &d[..4] {
                    b"O5HI" => {
                        let _ = socket.send_to(HELLO_ANSWER, u.relay);
                        u.connected = true;
                    }
                    b"O5OK" => u.connected = true,
                    b"O5KA" => {}
                    b"O5PK" if whole_packet(&d[4..]) => {
                        u.connected = true;
                        let packet = d[4..].to_vec();
                        let mut taken = false;
                        for l in self.links.values_mut().filter(|l| l.util == *handle) {
                            queue(&mut l.waiting, packet.clone());
                            taken = true;
                        }
                        if !taken {
                            queue(&mut u.early, packet);
                        }
                    }
                    _ => continue,
                }
                u.last_receive = now_ms;
                if self.trace && !was && u.connected {
                    eprintln!("[net] race link {handle}: connected");
                }
            }
        }
        self.links.values_mut().filter_map(Link::deliver).collect()
    }
}

impl Link {
    /// Fill the armed record with as many waiting packets as fit.
    fn deliver(&mut self) -> Option<Write> {
        let at = self.armed?;
        let room = if self.room > 0x40 {
            self.room - 0x20
        } else {
            0x100
        };
        let mut body = Vec::new();
        let mut taken = 0;
        while taken < self.waiting.len() && body.len() + self.waiting[taken].len() <= room {
            body.extend_from_slice(&self.waiting[taken]);
            taken += 1;
        }
        if taken == 0 {
            return None;
        }
        self.waiting.drain(..taken);
        self.armed = None;
        let len = body.len() as u32;
        let padded = (body.len() + 15) & !15;
        let words = |first: u32| {
            [first, 0, self.sequence, len]
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect::<Vec<u8>>()
        };
        let mut record = words(at.wrapping_add((padded + RECORD_HEADER) as u32));
        record.extend_from_slice(&body);
        record.resize(RECORD_HEADER + padded, 0);
        record.extend_from_slice(&words(at));
        Some((at, record))
    }
}

/// A packet's first two bytes are its own length.
fn whole_packet(body: &[u8]) -> bool {
    body.len() >= 2 && u16::from_le_bytes([body[0], body[1]]) as usize == body.len()
}

fn queue(q: &mut Vec<Vec<u8>>, packet: Vec<u8>) {
    if q.len() >= QUEUE_MAX {
        q.remove(0);
    }
    q.push(packet);
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKENS: [&str; 2] = [
        "00112233445566778899aabbccddeeff",
        "ffeeddccbbaa99887766554433221100",
    ];

    fn ses(port: u16, role: usize) -> Vec<u8> {
        let body = format!(
            "NAME=x\nSEED=1\nRLYPORT={port}\nRLYROLE={role}\nRLYTOK={}\n\0",
            TOKENS[role]
        );
        let mut m = b"+ses\0\0\0\0".to_vec();
        m.extend_from_slice(&(12 + body.len() as u32).to_be_bytes());
        m.extend_from_slice(body.as_bytes());
        m
    }

    /// A relay as the lobby's: enrol by register, challenge and proof, then forward the four
    /// datagram kinds between the two enrolled sockets. Runs until `rounds` datagrams.
    fn relay(socket: UdpSocket, rounds: usize) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut enrolled: [Option<SocketAddr>; 2] = [None, None];
            let mut buf = [0u8; 2048];
            for _ in 0..rounds {
                let Ok((n, from)) = socket.recv_from(&mut buf) else {
                    return;
                };
                let d = &buf[..n];
                if let Some(rest) = d.strip_prefix(REGISTER) {
                    let role = (rest[0] - b'0') as usize;
                    assert_eq!(&rest[1..], TOKENS[role].as_bytes());
                    if enrolled[role].is_none() {
                        let mut c = CHALLENGE.to_vec();
                        c.push(rest[0]);
                        c.extend_from_slice(b"12345678");
                        socket.send_to(&c, from).unwrap();
                    }
                } else if let Some(rest) = d.strip_prefix(PROOF) {
                    let role = (rest[0] - b'0') as usize;
                    assert_eq!(&rest[1..9], b"12345678");
                    assert_eq!(&rest[9..], TOKENS[role].as_bytes());
                    enrolled[role] = Some(from);
                } else if let Some(role) = enrolled.iter().position(|e| *e == Some(from)) {
                    if let Some(to) = enrolled[1 - role] {
                        socket.send_to(d, to).unwrap();
                    }
                }
            }
        })
    }

    #[test]
    fn route_comes_from_the_pairing_message() {
        let r = Route::of(&ses(3658, 1)).unwrap();
        assert_eq!((r.port, r.role, r.token.as_str()), (3658, b'1', TOKENS[1]));
        assert_eq!(Route::of(b"+ses\0\0\0\0\0\0\0\x13NAME=x\n\0"), None);
        // The proof answers only this role's challenge.
        let mut challenge = CHALLENGE.to_vec();
        challenge.extend_from_slice(b"1abcdefgh");
        let proof = r.proof(&challenge).unwrap();
        assert_eq!(&proof[..8], PROOF);
        assert_eq!(&proof[8..17], b"1abcdefgh");
        challenge[8] = b'0';
        assert_eq!(r.proof(&challenge), None);
    }

    #[test]
    fn two_sides_enrol_connect_and_exchange_packets() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = socket.local_addr().unwrap().port();
        let relay = relay(socket, 400);
        let mut sides: Vec<Links> = (0..2)
            .map(|role| {
                let mut l = Links::new(Ipv4Addr::LOCALHOST, false);
                l.route = Route::of(&ses(port, role));
                l
            })
            .collect();
        // Side 0 listens, side 1 connects; no connection reference before the hello.
        sides[0].connect(7, 0x101);
        sides[1].connect(9, 0x102);
        assert_eq!(sides[0].complete(7), 0);
        let pump_until = |sides: &mut Vec<Links>, done: &dyn Fn(&Vec<Links>) -> bool| {
            let mut writes = Vec::new();
            for _ in 0..400 {
                for s in sides.iter_mut() {
                    writes.extend(s.pump());
                }
                if done(sides) {
                    return writes;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("not reached");
        };
        pump_until(&mut sides, &|s| {
            s[0].complete(7) != 0 && s[1].complete(9) != 0
        });
        assert_eq!(sides[0].complete(7), COMM_REF | 7);

        // A link on each side; a packet from 1 arrives in the record 0 armed.
        assert!(!sides[0].create(20, 7, 0x800, &0x0010_0000u32.to_le_bytes()));
        assert!(sides[0].create(20, COMM_REF | 7, 0x800, &0x0010_0000u32.to_le_bytes()));
        assert!(sides[1].create(30, COMM_REF | 9, 0x800, &0x0020_0000u32.to_le_bytes()));
        assert_eq!(sides[0].arm(20, 0x0030_0000), None);
        let packet = [5u8, 0, 0xaa, 0xbb, 0xcc];
        let (accepted, status) = sides[1].send(30, &packet);
        assert_eq!(accepted, 5);
        let mut total = 5u32.to_le_bytes().to_vec();
        total.resize(16, 0);
        assert_eq!(status, Some((0x0020_0000, total)));
        let writes = pump_until(&mut sides, &|s| s[0].links[&20].armed.is_none());
        let (at, record) = writes.last().unwrap();
        assert_eq!(*at, 0x0030_0000);
        let word = |i: usize| u32::from_le_bytes(record[i * 4..i * 4 + 4].try_into().unwrap());
        // Header {trailer address, 0, sequence 1, 5 bytes}, the packet, the trailer.
        assert_eq!([word(0), word(1), word(2), word(3)], [0x0030_0020, 0, 1, 5]);
        assert_eq!(&record[16..21], &packet);
        assert_eq!(record.len(), 48);
        assert_eq!(
            [word(8), word(9), word(10), word(11)],
            [0x0030_0000, 0, 1, 5]
        );

        // The status block shows a connected, open link with a receive time.
        let stat = sides[0].stat(20);
        assert_eq!(
            (stat.len(), stat[STAT_CONNECTED], stat[STAT_OPEN]),
            (STAT_BYTES, 1, 1)
        );
        assert_ne!(&stat[STAT_LAST_RECEIVE..STAT_LAST_RECEIVE + 4], &[0; 4]);

        // A packet whose length word is wrong is dropped.
        assert!(!whole_packet(&[9, 0, 1]));
        sides[0].destroy(7);
        assert!(!sides[0].is_link(20));
        drop(sides);
        drop(relay);
    }
}
