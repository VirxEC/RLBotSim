# AGENTS.md

## Commands

- Format with `cargo +nightly fmt`. Do not use `cargo fmt`.
- Check all targets with `cargo check --all-targets`.
- Lint with `cargo clippy --all-targets`. The workspace warns on all Clippy lints.
- Test with `cargo test --locked`.
- Run the ignored TCP test only when `collision_meshes/` exists:
  `cargo test --locked -- --include-ignored`
- Run a real match with `cargo r -r`. Add `--headless` to disable the viewer and
  `--lockstep` to run as fast as the bots allow.

Use release builds for timing-sensitive runs. The dev profile uses `opt-level = 1`.

The backend and the ignored integration test need `collision_meshes/`. This
directory is ignored by Git. The ignored TCP test starts the backend itself. It
does not need Core or the viewer.

## Layout

The workspace has one crate, `exe` (`rlbot_sim`). It uses Rust 2024.

- `main.rs` - CLI and the current-thread tokio runtime.
- `game.rs` - match state, simulation step, realtime and lockstep loops.
- `connection.rs` - RLBot TCP connection, packet framing, reconnect.
- `conversion.rs` - RocketSim to and from `rlbot_flat` conversions.
- `playback.rs` - viewer speed and pause state.
- `hud.rs` - viewer HUD rendering.
- `match_clock.rs` - regulation clock, overtime, and unlimited matches.
- `lockstep_speed.rs` - lockstep speed reports.

## Simulation rules

- The sim runs at 120 ticks per second. `TICKS_PER_SECOND` comes from
  `rocketsim::consts::TICK_RATE`. `DT` is `1 / 120`.
- In realtime mode, step on the high-resolution timer.
- In lockstep mode, step only after every player sends input.
- In uncapped realtime mode, step as fast as possible. Do not add a sleep.
- Playback speed sets the tick period. `Playback::speed()` returns `None` for
  uncapped mode.
- The match clock advances only in `MatchPhase::Active`. It counts down in
  regulation and counts up in overtime and unlimited matches.
- The viewer is optional. A viewer failure must not stop the match. Do not block
  the simulation on viewer I/O.

## Timers

Use `tokio_hrtime`, not `tokio::time`. The tokio `time` feature is not enabled.

Do not reuse a completed `tokio_hrtime::Sleep` with `Sleep::reset`. In 0.1.9,
`reset` does not clear the `elapsed` flag, so the next poll returns `Ready`
immediately. Create a new `sleep` for each deadline. Keep this pattern until
https://github.com/ruihe774/tokio-hrtime/issues/3 is fixed.

The runtime is `#[tokio::main(flavor = "current_thread")]`. Do not switch to a
runtime without the I/O driver. `tokio-hrtime` needs it on Unix.

## Protocol and state

- Packets use a 2-byte big-endian length prefix and a Planus FlatBuffer body.
- The connection uses IPv6 localhost and `TCP_NODELAY`.
- `recv_packet` can be interrupted by a simulation tick. It keeps partial
  packets in `recv_pos`. Do not discard that state.
- `MatchConfiguration` creates the arena and sends `FieldInfo`.
- `StartCommand` starts the countdown or kickoff.
- `StopCommand` with `shutdown_server` exits the process.
- Player input indexes must be bounds-checked against `arena.num_cars()`.

## Code rules

- Do not add `unsafe` code. The crate forbids it.
- Keep `cargo +nightly fmt` output. `rustfmt.toml` groups imports as standard,
  external, then crate.
- Keep Clippy clean with `cargo clippy --all-targets`.
- Put simulation-to-protocol conversions in `conversion.rs`. Do not duplicate
  quaternion or rotator conversions.
- Keep playback state in `playback.rs` and HUD state in `hud.rs`. `game.rs`
  coordinates viewer attach and actions.
- Use `--locked` for tests. Update `Cargo.lock` when dependencies change.

## Dependencies

- `rlbot_flat 0.7.1` - RLBot protocol types.
- `rocketsim 0.4.1` - physics.
- `rlbot-rocketsim 0.4.1` - RLBot conversion helpers.
- `rocketsim_vis 0.4.1` - viewer client.
- `tokio 1.x` with `io-util`, `macros`, `net`, and `rt`.
- `tokio-hrtime 0.1.9` - high-resolution timers.

Prefer the standard library and the existing crates. Add a dependency only when
the task needs it.
