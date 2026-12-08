# RLBotServer + RocketSim

- Lets RLBotServer use [RocketSim v3](https://github.com/ZealanL/RocketSim/tree/v3-rust) instead of Rocket League!
  - RocketSim v3 is a native Rust implementation of RocketSim that's 10x faster
- Uses [rlbot_flat](https://github.com/RLBot/rust-interface/tree/master/rlbot_flat) to communicate over TCP with RLBotServer
- Uses a single-threaded tokio runtime with [tokio-hrtime](https://crates.io/crates/tokio-hrtime) for high-resolution timers on Linux, macOS, and Windows
- Lockstep allows running games as fast as the bots in a match will allow
- Sends frames to the separate [rocketsim-viewer](https://crates.io/crates/rocketsim_viewer) application in rendered mode
- Headless games to run matches without rendering them

## Usage

See command line options with `cargo r -r -- --help`:

```
Usage: rlbot_sim [OPTIONS]

Options:
      --headless                 Run without rendering the game
      --lockstep                 Run as fast as inputs arrive
      --rlbot-port <RLBOT_PORT>  The port to connect to RLBot on [default: 23233]
  -m, --meshes <MESHES>          Path to the collision meshes [default: ./collision_meshes]
      --debug-mesh-init          Enable debug info when loading collision meshes
  -h, --help                     Print help
  -V, --version                  Print version
```

`--rlbot-port` is the RLBotServer Core sim/game port. The backend connects to
this port. Start Core on the same port before you start the backend.

The backend supports Soccar, Snowday, Hoops, and Dropshot with custom bots.
It uses Octane when a bot does not specify a car. If a bot specifies an
unknown car product ID, the backend logs the player ID and does not start
that match.

Use `--meshes` to select the RocketSim collision mesh directory. Soccar
and Snowday use its `soccar/` folder. Hoops needs `hoops/`. Dropshot needs
`dropshot/`. A match cannot start without the matching files.

### Match rules and mutators

Kickoff ends on the first ball touch or after two simulated seconds. The
match clock starts once play is active. A team wins immediately when it
reaches `max_score`. An unlimited score leaves the match clock in control.

Snowday uses a puck. Hoops and Dropshot launch the ball after the kickoff
countdown. Dropshot sends tile damage and ball charge in every game packet.
After a goal, only the floor of the scored-on team resets. When a tied match
enters overtime, tile damage remains on both sides.

`MatchConfiguration` supports world gravity, ball size and maximum speed,
boost amount and strength, standard demolition modes, demo respawn time, and
`SloMo` (`0.65x`). `NoBoost` disables boost pads and sets the tank to zero.
`Reverse` gravity inverts standard gravity.

The simulator does not apply `TimeWarp`, ball type, ball weight, ball
bounciness, ball-only gravity, ball-contact demolitions, or goal-reset
mutators. Multi-ball and series settings are not supported. Core still
generates ball predictions. They do not model the Snowday puck or live
Dropshot tile damage.

### Bot commands

`DesiredGameState` can change ball and car position, rotation, linear and
angular velocity, car boost, gravity, and game speed. Unset components keep
their values. A gravity value of `0` restores the match's configured gravity.
Game speed
accepts finite positive values and uses a range of `0.05x` to `4x`. Lockstep
still waits for bot input. Rocket League console commands are not supported.

`SetLoadout` accepts a car product ID and changes the car's RocketSim hitbox
family. It does not apply paint or other cosmetics. The car keeps its slot,
pose, and controls. A change can reset transient contacts for rebuilt bodies.

### Viewer

Rendered mode is the default. The backend uses `rocketsim_vis` 0.4.1 to attach
to `rocketsim-viewer` at `127.0.0.1:39201`. If the viewer is missing or does
not start, the backend continues without rendering. The match does not stop.
`--headless` skips the viewer attach.

Bot render groups support lines, polylines, screen text, world text, and
screen rectangles. Lines can follow a car or the ball. The viewer does not
support `Rect3D`, text attached to a car or ball, or world offsets on relative
anchors. Replacing or removing a render group affects only its sender's group.

The viewer shows each bot's name above its car. Use **Car name tags** in the
viewer settings to turn the tags on or off.

The viewer shows both team scores, the match clock, and the kickoff countdown.
If the debug overlay is hidden, press `F3` to show it.
The match clock counts up in overtime and in matches with unlimited time.

Use **Slower** and **Faster** to step through `0.25x`, `0.5x`, `1x`, `2x`,
`4x`, and uncapped speed. Use **Real-time (1x)** or **Max (uncapped)** to go
directly to either speed. At uncapped speed, the simulator waits for input
from all bots before each tick. `--lockstep` also waits for input from all
bots at capped speeds. A `SloMo` match starts capped at its configured speed.
Use **Pause / Resume** to stop or resume the simulation. The match clock and
kickoff countdown stop while the match is paused.
If the buttons are hidden, enable **Action buttons** in the viewer settings.

The viewer needs a desktop display and OpenGL 3.3 support. The launcher uses
the path in `ROCKETSIM_VIEWER` when the variable is set. Otherwise it looks
for `rocketsim-viewer` beside the backend executable and then on `PATH`.

Install the viewer before a rendered run. The crate is `rocketsim_viewer`.
The installed binary is `rocketsim-viewer`.

```sh
cargo install --locked rocketsim_viewer --version 0.4.1
```

A source build needs your platform's graphics libraries. On Linux, install
`pkg-config` and the `libudev` development package. On Debian or Ubuntu, the
packages are `pkg-config` and `libudev-dev`.

If you have [cargo-binstall](https://github.com/cargo-bins/cargo-binstall),
install a prebuilt binary:

```sh
cargo binstall rocketsim_viewer@0.4.1
```

A prebuilt binary is available for `x86_64-unknown-linux-gnu`. If no prebuilt
binary matches your platform, `cargo binstall` builds from source. That build
has the same requirements as `cargo install`.

The backend starts the viewer if needed. To start it yourself on the default
port, run:

```sh
rocketsim-viewer
```

### Running through cargo

- Run a real-time match with the viewer: `cargo r -r`
- Run without the viewer: `cargo r -r -- --headless`
- Run without the viewer + faster than real-time: `cargo r -r -- --headless --lockstep`
  - Lockstep waits for input from all bots before it sends the next `GamePacket`.

## Tests

Run `cargo test --locked` for the tests that do not need collision meshes.
To run the full suite, supply the `soccar/`, `hoops/`, and `dropshot/` meshes
in `collision_meshes/`:

```sh
cargo test --locked -- --include-ignored --nocapture
```

The TCP tests start the backend and send packets from a test server. They do
not need Core or the viewer. Tests for Snowday, Hoops, and Dropshot print a
skip message if their mesh folder is missing.
