//! The online library's IOP side, natively: DirtySock requests (`SifRpc::DirtySock`) answered
//! by `ssx3_net::Net` with host sockets, instead of `DRTYSCKF.IRX` on the IOP.
//!
//! On with `SSX3_ONLINE=<host>:<port>` (the lobby to use); without it there is no service and
//! the game's transport stays as it was. `SSX3_TRACE_SIF` logs the requests.
//!
//! `SSX3_REFEREE=<file>` is the same service replaying a recorded session instead
//! (`ssx3_net::replay`): no sockets, no real time, and a report at the end
//! ([`replay_report`]).

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use ssx3_net::Net;

use crate::cpu::Cpu;

/// The race link names its buffers by their uncached addresses.
const PHYSICAL: u32 = 0x1fff_ffff;

fn service() -> &'static Mutex<Option<Net>> {
    static S: OnceLock<Mutex<Option<Net>>> = OnceLock::new();
    S.get_or_init(|| {
        let trace = ssx3_core::config::var("SSX3_TRACE_SIF").is_some();
        if let Some(path) = ssx3_core::config::var("SSX3_REFEREE").filter(|s| !s.is_empty()) {
            let net = std::fs::read_to_string(&path)
                .map_err(|e| e.to_string())
                .and_then(|text| Net::replay(&text, trace));
            return Mutex::new(match net {
                Ok(net) => {
                    eprintln!("[net] replaying the session record {path}");
                    Some(net)
                }
                Err(e) => {
                    eprintln!("[referee] record: {path}: {e}");
                    eprintln!("[referee] verdict: UNREADABLE RECORD");
                    None
                }
            });
        }
        let spec = ssx3_core::config::var("SSX3_ONLINE").filter(|s| !s.is_empty());
        let net = spec.as_deref().and_then(|spec| {
            let net = Net::new(spec, trace);
            match &net {
                Some(n) => eprintln!("[net] online service (native) for {}", n.server()),
                None => eprintln!(
                    "[net] SSX3_ONLINE={spec}: not an IPv4 host:port on this host or a private network; online is off"
                ),
            }
            net
        });
        Mutex::new(net)
    })
}

/// One DirtySock request (see `SifRpc::DirtySock`): `[status, bytes written to out, 0]`, or
/// `None` when the service is off.
pub fn rpc(
    c: &mut Cpu,
    id: u32,
    args: [u32; 2],
    (data, size): (u32, u32),
    (out, out_size): (u32, u32),
) -> Option<[u32; 3]> {
    let mut guard = service().lock().unwrap();
    let net = guard.as_mut()?;
    if id == 0 {
        return Some([0; 3]);
    }
    if id == ssx3_net::PUMP {
        for (at, bytes) in net.pump() {
            c.bus.write_bytes(at & PHYSICAL, &bytes);
        }
        if net.replaying() {
            if net.replay_finished() && !REPORTED.swap(true, Ordering::Relaxed) {
                eprint!("{}", net.replay_report().unwrap_or_default());
            }
        } else if net.started() {
            keep_real_time();
        }
        return Some([0; 3]);
    }
    let bytes = c.bus.read_bytes(data, size as usize);
    let answer = net.call(id, args, &bytes, out_size as usize);
    let n = answer.out.len().min(out_size as usize);
    c.bus.write_bytes(out, &answer.out[..n]);
    for (at, bytes) in &answer.writes {
        c.bus.write_bytes(at & PHYSICAL, bytes);
    }
    Some([answer.status, n as u32, 0])
}

/// A replay's report has been printed (it is printed once).
static REPORTED: AtomicBool = AtomicBool::new(false);

/// Has a replay (`SSX3_REFEREE`) played its record out and reported? A runner stops then.
pub fn replay_done() -> bool {
    REPORTED.load(Ordering::Relaxed)
}

/// A replay's report, if this is one and it has not been printed yet: for a runner that ends
/// before the record does.
pub fn replay_report() -> Option<String> {
    let guard = service().lock().unwrap();
    let report = guard.as_ref()?.replay_report()?;
    (!REPORTED.swap(true, Ordering::Relaxed)).then_some(report)
}

/// VBlanks the front end has timed itself and that are still to come ([`runner_times`]).
static TIMED: AtomicU32 = AtomicU32::new(0);

/// A front end that paces the game (`Engine::pace`) has just timed the next `vblanks` VBlanks
/// itself: those are not held here. Every other VBlank is: all of them under a runner that
/// only steps (headless), and under a pacing front end the ones a step spans beyond its
/// first (the game's waits). So each VBlank has one owner of its timing.
pub fn runner_times(vblanks: u32) {
    TIMED.store(vblanks, Ordering::Relaxed);
}

/// Once the game has started the network interface, its VBlanks (this is called at each) come
/// no faster than the console's: the lobby and the other player run in real time, and the
/// game's waits (loading, waiting for the other player) otherwise pass at host speed, with
/// the VBlanks they span, and time out on them. A late VBlank is not caught up.
fn keep_real_time() {
    const VBLANK: Duration = Duration::from_nanos(16_683_350);
    static DUE: Mutex<Option<Instant>> = Mutex::new(None);
    let mut due = DUE.lock().unwrap();
    let now = Instant::now();
    let timed = TIMED.load(Ordering::Relaxed);
    if timed > 0 {
        TIMED.store(timed - 1, Ordering::Relaxed);
        *due = Some(now + VBLANK);
        return;
    }
    let at = match *due {
        Some(at) if at > now => {
            std::thread::sleep(at - now);
            at
        }
        _ => now,
    };
    *due = Some(at + VBLANK);
}
