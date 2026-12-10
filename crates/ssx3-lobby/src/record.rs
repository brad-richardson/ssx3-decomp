// SPDX-License-Identifier: GPL-3.0-or-later OR MIT
//! Writes one pair's session record (`ssx3_lobby_proto::record`) for a referee:
//! the `+ses` fields, each game packet the relay forwards, the post-race
//! reports. Appends are buffered; the file is flushed when the relay closes
//! and after each report.

use ssx3_lobby_proto::record as fmt;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

pub struct Recorder {
    file: Mutex<BufWriter<File>>,
}

impl Recorder {
    /// A new record `<dir>/<name>.rec` (the directory is made if missing).
    pub fn create(dir: &str, name: &str) -> std::io::Result<Arc<Recorder>> {
        std::fs::create_dir_all(dir)?;
        let mut file = BufWriter::new(File::create(Path::new(dir).join(format!("{name}.rec")))?);
        writeln!(file, "{}", fmt::MAGIC)?;
        Ok(Arc::new(Recorder {
            file: Mutex::new(file),
        }))
    }

    fn append(&self, line: &str, flush: bool) {
        let mut file = self.file.lock().unwrap();
        let _ = file.write_all(line.as_bytes());
        if flush {
            let _ = file.flush();
        }
    }

    pub fn ses(&self, role: u8, pairs: &[(&str, &str)]) {
        self.append(&fmt::ses_line(role, pairs), true);
    }

    pub fn packet(&self, role: u8, micros: u64, bytes: &[u8]) {
        self.append(&fmt::packet_line(role, micros, bytes), false);
    }

    pub fn rank(&self, persona: &str, pairs: &[(&str, &str)]) {
        self.append(&fmt::rank_line(persona, pairs), true);
    }

    pub fn end(&self, pairs: &[(&str, &str)]) {
        self.append(&fmt::end_line(pairs), true);
    }
}
