# ssx3-lobby

A lobby server for SSX 3's online mode, to run yourself: login, the buddy
subset the game needs, quick-match pairing, and a UDP relay that carries
the race link between the two paired players. `ssx3-lobby-proto` is its
wire format. The game reaches it through `SSX3_ONLINE=<host>:<port>`
(`docs/options.md`).

It is a clean-room implementation: written from the authors' own wire
captures of the game (the fixtures in `tests/data`: addresses remapped to
192.0.2.0/24, passwords scrubbed), not from any other server's source.
Names are throwaway; the stock password field is accepted and ignored.
Everything is in memory.

```sh
cp crates/ssx3-lobby/lobby.example.toml lobby.toml
cargo run --release -p ssx3-lobby -- lobby.toml
SSX3_ONLINE=127.0.0.1:11000 cargo run --profile game -p ssx3 --bin ssx3
```

TCP ports 11000 (directory), 10901 (game) and 13505 (buddy); the relay
takes one UDP port per racing pair from 3658 up. The example config,
and a config that names no `bind`, serve this machine only. `[state_sync]` (off in the example) is a
separate UDP service for a state-relay netplay client that is not part of
this repository.

With `[referee] spool_dir` set, the relay also writes a session record
of every relayed race (the pairing, each forwarded game packet, the
post-race reports). `SSX3_REFEREE=<file>` has the game replay one
headless and compare its own simulation with what both players reported
(`docs/options.md`). A prototype: the records hold player names and
inputs, and nothing prunes the directory.

Never point the game or this server at EA's or anyone else's servers.

Licence: imported from Brad Richardson's `ssx3-120` repository
(`infra/lobby-rust`), where it is dual-licensed `GPL-3.0-or-later OR MIT`
(the SPDX line at the top of each source file). It is used here under the
MIT option, like the rest of this repository.
