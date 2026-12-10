// SPDX-License-Identifier: GPL-3.0-or-later OR MIT
//! The session record: what the lobby saw of one paired race, for a referee
//! to replay. Written by the lobby's relay tap, read by the referee.
//!
//! A text file, one line per item, fields separated by tabs:
//!
//! ```text
//! SSX3REC 1
//! ses   <role> KEY=value ...          the +ses fields sent to that role (no tokens)
//! pkt   <role> <micros> <hex>         one game packet the relay forwarded from that role
//! rank  <persona> KEY=value ...       a post-race report from that persona
//! end   KEY=value ...                 the relay's counters when it closed
//! ```
//!
//! `role` is `0` (the host, `+ses` RLYROLE=0) or `1`. `micros` is the time
//! since the relay opened. Packets are in the order the relay forwarded them.
//! A backslash, tab or newline inside a value is written `\\`, `\t`, `\n`.

/// First line of every record.
pub const MAGIC: &str = "SSX3REC\t1";

/// `+ses` keys that are credentials of the live session; never recorded.
pub const SECRET_KEYS: [&str; 2] = ["RLYTOK", "SESSTOK"];

/// One forwarded game packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub role: u8,
    pub micros: u64,
    pub bytes: Vec<u8>,
}

/// One post-race report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rank {
    pub persona: String,
    pub fields: Vec<(String, String)>,
}

/// A parsed record.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Record {
    /// The `+ses` fields per role.
    pub ses: [Vec<(String, String)>; 2],
    pub packets: Vec<Packet>,
    pub ranks: Vec<Rank>,
    pub end: Vec<(String, String)>,
}

/// Why a record does not parse: the 1-based line and what is wrong with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordError {
    pub line: usize,
    pub what: &'static str,
}

impl std::fmt::Display for RecordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "record line {}: {}", self.line, self.what)
    }
}

fn escape(v: &str, out: &mut String) {
    for c in v.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
}

fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some(c) => out.push(c),
            None => out.push('\\'),
        }
    }
    out
}

fn fields_line(head: &str, first: &str, pairs: &[(&str, &str)]) -> String {
    let mut line = String::from(head);
    if !first.is_empty() {
        line.push('\t');
        escape(first, &mut line);
    }
    for (k, v) in pairs {
        line.push('\t');
        escape(k, &mut line);
        line.push('=');
        escape(v, &mut line);
    }
    line.push('\n');
    line
}

/// The `ses` line for `role`: its `+ses` fields without the session's tokens.
pub fn ses_line(role: u8, pairs: &[(&str, &str)]) -> String {
    let kept: Vec<(&str, &str)> = pairs
        .iter()
        .copied()
        .filter(|(k, _)| !SECRET_KEYS.contains(k))
        .collect();
    fields_line("ses", if role == 0 { "0" } else { "1" }, &kept)
}

/// The `pkt` line for one forwarded game packet.
pub fn packet_line(role: u8, micros: u64, bytes: &[u8]) -> String {
    let mut line = format!("pkt\t{}\t{micros}\t", if role == 0 { 0 } else { 1 });
    for b in bytes {
        line.push_str(&format!("{b:02x}"));
    }
    line.push('\n');
    line
}

/// The `rank` line for a report from `persona`.
pub fn rank_line(persona: &str, pairs: &[(&str, &str)]) -> String {
    fields_line("rank", persona, pairs)
}

/// The `end` line.
pub fn end_line(pairs: &[(&str, &str)]) -> String {
    fields_line("end", "", pairs)
}

fn role_of(field: Option<&str>, line: usize) -> Result<u8, RecordError> {
    match field {
        Some("0") => Ok(0),
        Some("1") => Ok(1),
        _ => Err(RecordError {
            line,
            what: "role is not 0 or 1",
        }),
    }
}

fn pairs_of<'a>(
    fields: impl Iterator<Item = &'a str>,
    line: usize,
) -> Result<Vec<(String, String)>, RecordError> {
    fields
        .map(|f| {
            let (k, v) = f.split_once('=').ok_or(RecordError {
                line,
                what: "field without '='",
            })?;
            Ok((unescape(k), unescape(v)))
        })
        .collect()
}

fn hex_of(text: &str, line: usize) -> Result<Vec<u8>, RecordError> {
    let bad = RecordError {
        line,
        what: "packet bytes are not hex",
    };
    if text.len() % 2 != 0 || !text.is_ascii() {
        return Err(bad);
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).map_err(|_| bad.clone()))
        .collect()
}

impl Record {
    /// Parse a record's text. Unknown line kinds are an error: a record is
    /// evidence, so nothing in it is skipped silently.
    pub fn parse(text: &str) -> Result<Record, RecordError> {
        let mut lines = text.lines().enumerate().map(|(i, l)| (i + 1, l));
        match lines.next() {
            Some((_, l)) if l == MAGIC => {}
            _ => {
                return Err(RecordError {
                    line: 1,
                    what: "not a session record (first line)",
                })
            }
        }
        let mut record = Record::default();
        for (n, l) in lines {
            if l.is_empty() {
                continue;
            }
            let mut f = l.split('\t');
            match f.next() {
                Some("ses") => {
                    let role = role_of(f.next(), n)?;
                    record.ses[role as usize] = pairs_of(f, n)?;
                }
                Some("pkt") => {
                    let role = role_of(f.next(), n)?;
                    let micros = f.next().and_then(|m| m.parse().ok()).ok_or(RecordError {
                        line: n,
                        what: "packet time is not a number",
                    })?;
                    let bytes = hex_of(f.next().unwrap_or(""), n)?;
                    if f.next().is_some() {
                        return Err(RecordError {
                            line: n,
                            what: "packet line has extra fields",
                        });
                    }
                    record.packets.push(Packet {
                        role,
                        micros,
                        bytes,
                    });
                }
                Some("rank") => {
                    let persona = unescape(f.next().ok_or(RecordError {
                        line: n,
                        what: "report without a persona",
                    })?);
                    record.ranks.push(Rank {
                        persona,
                        fields: pairs_of(f, n)?,
                    });
                }
                Some("end") => record.end = pairs_of(f, n)?,
                _ => {
                    return Err(RecordError {
                        line: n,
                        what: "unknown line kind",
                    })
                }
            }
        }
        Ok(record)
    }

    /// A `+ses` field as sent to `role`.
    pub fn ses_field(&self, role: u8, key: &str) -> Option<&str> {
        self.ses[(role & 1) as usize]
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// The packets one role sent, in order.
    pub fn from_role(&self, role: u8) -> impl Iterator<Item = &Packet> {
        self.packets.iter().filter(move |p| p.role == role)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_round_trip_and_tokens_are_left_out() {
        let mut text = format!("{MAGIC}\n");
        text.push_str(&ses_line(
            0,
            &[
                ("NAME", "g-1"),
                ("WHEN", "2026.12.10 15:00:00"),
                ("RLYTOK", "00112233445566778899aabbccddeeff"),
                ("SESSTOK", "ffee"),
                ("P1", "2"),
            ],
        ));
        text.push_str(&ses_line(1, &[("SELF", "b\tc\\d")]));
        text.push_str(&packet_line(1, 1500, &[0x08, 0x00, 0x05, 0xff]));
        text.push_str(&packet_line(0, 1700, &[]));
        text.push_str(&rank_line("RiderA", &[("FINISH0", "1"), ("NOTE", "a\nb")]));
        text.push_str(&end_line(&[("forwarded", "2")]));
        assert!(!text.contains("00112233") && !text.contains("ffee"));
        let r = Record::parse(&text).unwrap();
        assert_eq!(r.ses_field(0, "P1"), Some("2"));
        assert_eq!(r.ses_field(0, "WHEN"), Some("2026.12.10 15:00:00"));
        assert_eq!(r.ses_field(0, "RLYTOK"), None);
        assert_eq!(r.ses_field(1, "SELF"), Some("b\tc\\d"));
        assert_eq!(
            r.packets,
            vec![
                Packet {
                    role: 1,
                    micros: 1500,
                    bytes: vec![8, 0, 5, 0xff]
                },
                Packet {
                    role: 0,
                    micros: 1700,
                    bytes: vec![]
                },
            ]
        );
        assert_eq!(r.from_role(1).count(), 1);
        assert_eq!(r.ranks[0].persona, "RiderA");
        assert_eq!(r.ranks[0].fields[1], ("NOTE".into(), "a\nb".into()));
        assert_eq!(r.end, vec![("forwarded".to_string(), "2".to_string())]);
    }

    #[test]
    fn a_bad_line_is_named() {
        let err = |body: &str| Record::parse(&format!("{MAGIC}\n{body}")).unwrap_err();
        assert_eq!(Record::parse("pkt\t0\t1\t00\n").unwrap_err().line, 1);
        assert_eq!(err("pkt\t2\t1\t00\n").what, "role is not 0 or 1");
        assert_eq!(err("pkt\t0\tx\t00\n").what, "packet time is not a number");
        assert_eq!(err("pkt\t0\t1\t0g\n").what, "packet bytes are not hex");
        assert_eq!(err("pkt\t0\t1\t000\n").what, "packet bytes are not hex");
        let e = err("ses\t0\tA=1\nwhat\t1\n");
        assert_eq!((e.line, e.what), (3, "unknown line kind"));
        assert_eq!(err("ses\t0\tnovalue\n").what, "field without '='");
    }
}
