//! Which of the game's settings (`docs/options.md`) can make two games play
//! the same race differently, and the hash of those.
//!
//! A test holds the lists here, and one of the settings that change nothing in
//! a race, against `docs/options.md`: a new setting has to be put in one.

use crate::wire::Fnv;

/// A setting's value in force, from what is stored for it (`None`: unset).
type InForce = fn(Option<&str>) -> String;

/// The settings that must be equal, with the value each one's text stands
/// for: `SSX3_TICK_HZ=60` and no `SSX3_TICK_HZ` are the same game.
///
/// `SSX3_HOST_CLOCK` and `SSX3_REAL_CLOCK` read this machine's time, so two
/// games that both have them on still differ: a client leaves them off online.
pub const GUEST_AFFECTING: &[(&str, InForce)] = &[
    // Every time step, and the number of updates a second.
    ("SSX3_TICK_HZ", |v| {
        let hz: u32 = v.and_then(|v| v.parse().ok()).unwrap_or(60);
        hz.clamp(30, 480).to_string()
    }),
    // Skips the game's clock forward when this machine is slow.
    ("SSX3_HOST_CLOCK", |v| on(v.is_some_and(|v| v != "0"))),
    // The PS2 clock, which seeds the random numbers and the start line-up.
    ("SSX3_REAL_CLOCK", |v| on(v.is_some_and(|v| v != "0"))),
    ("SSX3_RTC", |v| {
        let seconds: Option<u64> = v.and_then(|v| v.parse().ok());
        seconds.map_or(String::new(), |s| s.to_string())
    }),
    // The event and its riders, set up without the lobby.
    ("SSX3_EVENT", |v| v.unwrap_or_default().to_string()),
    ("SSX3_RIDER", |v| v.unwrap_or_default().to_ascii_lowercase()),
    // Emulated PS2 parts instead of the native ones.
    ("SSX3_RENDER", |v| match v {
        Some(v @ ("emu" | "shadow")) => v.to_string(),
        _ => "native".to_string(),
    }),
    ("SSX3_SND", |v| on(v != Some("iop"))),
    ("SSX3_IOP_SIO2", |v| on(v.is_some_and(|v| v != "0"))),
    ("SSX3_NATIVE_FILES", |v| on(v != Some("0"))),
    // Other code for the functions in these ranges.
    ("SSX3_SKIP_TYPED", |v| v.unwrap_or_default().to_string()),
];

fn on(on: bool) -> String {
    if on { "1" } else { "0" }.to_string()
}

/// Settings that choose the game's data or add code to it. Where a file is
/// found differs between any two machines, so its path is not compared: what
/// was loaded is, in [`Hello::data`](crate::Hello::data).
pub const GAME_DATA: &[&str] = &[
    "SSX3_ISO",
    "SSX3_PACK",
    "SSX3_DATA_DIR",
    "SSX3_DATA_OVERLAY_DIR",
    "SSX3_PLUGINS",
    "SSX3_PLUGIN_DIR",
    "SSX3_DISC_DIR",
];

/// The hash of every [`GUEST_AFFECTING`] setting's value in force, for
/// [`Hello::settings`](crate::Hello::settings). `stored` gives a setting's
/// text, as the game would read it.
pub fn settings_hash(stored: impl Fn(&str) -> Option<String>) -> u64 {
    let mut h = Fnv::new();
    for (key, in_force) in GUEST_AFFECTING {
        for text in [*key, &in_force(stored(key).as_deref())] {
            h.bytes(text.as_bytes());
            h.bytes(&[0]);
        }
    }
    h.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Hello, Mismatch};
    use std::collections::BTreeSet;

    /// Settings two players may have different.
    const NOT_GUEST_AFFECTING: &[&str] = &[
        // Drawn by the renderer, which gives the game nothing back that the
        // race reads.
        "SSX3_AA",
        "SSX3_ANISO",
        "SSX3_AO",
        "SSX3_BAKED",
        "SSX3_BLOOM",
        "SSX3_CASTERS",
        "SSX3_CASTERS_BOXES",
        "SSX3_CASTERS_DEBUG",
        "SSX3_CASTERS_ONLY",
        "SSX3_CASTERS_SHOWN",
        "SSX3_GFX_SHOW",
        "SSX3_LIGHT",
        "SSX3_LOD_BIAS",
        "SSX3_SHADOWS",
        "SSX3_SHADOW_CASCADE",
        "SSX3_SHADOW_DEBUG",
        "SSX3_SHADOW_RANGE",
        "SSX3_SHADOW_SHOW",
        "SSX3_SHADOW_SIZE",
        "SSX3_SHADOW_STRENGTH",
        "SSX3_SHADOW_TINT",
        "SSX3_SNOW",
        "SSX3_SUN",
        "SSX3_TEX_DUMP",
        "SSX3_TEX_REPLACE",
        // How the emulated GS draws; the choice of it is `SSX3_RENDER`.
        "SSX3_GS",
        "SSX3_RENDER_NATIVE",
        "SSX3_RENDER_SCALE",
        "SSX3_VU1",
        // The view and the layout of the HUD and the menus.
        "SSX3_ASPECT",
        "SSX3_FOV",
        "SSX3_HUD_EDGE",
        "SSX3_MENU_ASPECT",
        "SSX3_MENU_FILL_HEIGHT",
        "SSX3_RENDER_SIZE",
        // The renderer's and the speech decoder's arithmetic: in the
        // handshake by itself.
        "SSX3_FAST_MATH",
        // How many updates run per image, not what an update does.
        "SSX3_CATCHUP",
        "SSX3_AUDIO",
        // Before the race, whose players are exchanged.
        "SSX3_MEMCARD",
        "SSX3_SHORT_MEMCARD_SCREENS",
        "SSX3_SKIP_MOVIES",
        // The second pad of this machine, which an online race does not read.
        "SSX3_PAD2",
    ];

    fn hello(settings: u64) -> Hello {
        Hello {
            build: [0; 32],
            data: [0; 32],
            tick_rate: 60,
            ticks_per_sample: 1,
            players: 2,
            course: 0,
            mode: 0,
            seed: 0,
            settings,
            fast_math: false,
        }
    }

    /// The handshake between a game with default settings and one with only
    /// `key` set.
    fn with_one_set(key: &str, value: &str) -> Result<(), Mismatch> {
        let changed = settings_hash(|k| (k == key).then(|| value.to_string()));
        hello(settings_hash(|_| None)).check(&hello(changed))
    }

    #[test]
    fn every_documented_setting_is_in_one_list() {
        let documented: BTreeSet<&str> = include_str!("../../../docs/options.md")
            .split(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
            .filter(|w| w.starts_with("SSX3_") && !w.ends_with('_'))
            .collect();
        let listed: Vec<&str> = (GUEST_AFFECTING.iter().map(|(key, _)| *key))
            .chain(GAME_DATA.iter().copied())
            .chain(NOT_GUEST_AFFECTING.iter().copied())
            .collect();
        let once: BTreeSet<&str> = listed.iter().copied().collect();
        assert_eq!(once.len(), listed.len(), "a setting is listed twice");
        assert_eq!(documented, once);
    }

    #[test]
    fn each_guest_affecting_setting_alone_is_refused() {
        let values = [
            ("SSX3_TICK_HZ", "120"),
            ("SSX3_HOST_CLOCK", "1"),
            ("SSX3_REAL_CLOCK", "1"),
            ("SSX3_RTC", "0"),
            ("SSX3_EVENT", "BRA2"),
            ("SSX3_RIDER", "zoe"),
            ("SSX3_RENDER", "emu"),
            ("SSX3_SND", "iop"),
            ("SSX3_IOP_SIO2", "1"),
            ("SSX3_NATIVE_FILES", "0"),
            ("SSX3_SKIP_TYPED", "100000-200000"),
        ];
        assert_eq!(values.len(), GUEST_AFFECTING.len());
        let mut hashes = BTreeSet::from([settings_hash(|_| None)]);
        for ((key, value), (listed, _)) in values.iter().zip(GUEST_AFFECTING) {
            assert_eq!(key, listed);
            assert_eq!(with_one_set(key, value), Err(Mismatch::Settings), "{key}");
            assert!(hashes.insert(settings_hash(|k| (k == *key).then(|| value.to_string()))));
        }
    }

    #[test]
    fn the_other_settings_are_not_compared() {
        for key in NOT_GUEST_AFFECTING.iter().chain(GAME_DATA) {
            assert_eq!(with_one_set(key, "1"), Ok(()), "{key}");
        }
    }

    /// The rates the game does not run at are the nearest it does.
    #[test]
    fn the_tick_rate_is_the_one_the_game_runs_at() {
        let hz = |v: &str| settings_hash(|k| (k == "SSX3_TICK_HZ").then(|| v.to_string()));
        assert_eq!(hz("29"), hz("30"));
        assert_ne!(hz("30"), hz("31"));
        assert_ne!(hz("479"), hz("480"));
        assert_eq!(hz("480"), hz("481"));
    }

    /// The default settings' hash, from a separate program (Python), so
    /// the order and the spelling can't change unseen.
    #[test]
    fn the_default_settings_have_their_known_hash() {
        assert_eq!(settings_hash(|_| None), 0x9011_7d8c_ae36_b107);
    }

    #[test]
    fn another_way_to_write_the_default_is_the_default() {
        for (key, value) in [
            ("SSX3_TICK_HZ", "60"),
            ("SSX3_TICK_HZ", "fast"),
            ("SSX3_HOST_CLOCK", "0"),
            ("SSX3_REAL_CLOCK", "0"),
            ("SSX3_RTC", "noon"),
            ("SSX3_RENDER", "native"),
            ("SSX3_RENDER", "gl"),
            ("SSX3_SND", "native"),
            ("SSX3_IOP_SIO2", "0"),
            ("SSX3_NATIVE_FILES", "1"),
        ] {
            assert_eq!(with_one_set(key, value), Ok(()), "{key}={value}");
        }
    }
}
