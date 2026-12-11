# RLBotServer + RocketSim

- Lets RLBotServer use [RocketSim v3](https://github.com/ZealanL/RocketSim/tree/v3-rust) instead of Rocket League!
  - RocketSim v3 is a native Rust implementation of RocketSim that's 10x faster
- Uses [rlbot_flat](https://github.com/RLBot/rust-interface/tree/master/rlbot_flat) to communicate over TCP with RLBotServer
- Uses a single-threaded tokio runtime with [tokio-hrtime](https://crates.io/crates/tokio-hrtime) for high-resolution timers on Linux, macOS, and Windows
- Lockstep can run a bot-only match as fast as the bots allow
- Sends frames to the separate [rocketsim-viewer](https://crates.io/crates/rocketsim_viewer) application in rendered mode
- Embeds the Soccar, Hoops, and Dropshot collision meshes, so a default run needs no mesh files
- Headless games to run matches without rendering them

## Usage

See command line options with `cargo r -r -- --help`:

```
Usage: rlbot_sim [OPTIONS]

Options:
      --headless                 Run without rendering the game
      --viewer-addr <ADDR>       Connect to a viewer without starting it
      --lockstep                 Wait for bot inputs before each tick
      --seed <SEED>              Use this RNG seed for each match
      --rlbot-port <RLBOT_PORT>  The port to connect to RLBot on [default: 23233]
  -m, --meshes <MESHES>          Load collision meshes from this directory instead of the embedded meshes
      --debug-mesh-init          Enable debug info when loading collision meshes
  -h, --help                     Print help
  -V, --version                  Print version
```

`--rlbot-port` is the RLBotServer Core sim/game port. The backend connects to
this port. Start Core on the same port before you start the backend.

The backend supports Soccar, Snowday, Hoops, Dropshot, and Heatseeker with
custom bots and up to one human. It uses Octane for the human and for bots
that do not specify a car. An unknown car product ID rejects the match with
the player ID and the hitbox error.

The backend embeds the Soccar, Hoops, and Dropshot collision meshes. A
Soccar, Snowday, and Heatseeker match uses the Soccar meshes. A Hoops match
uses the Hoops meshes. A Dropshot match uses the Dropshot meshes.

Use `--meshes` to load a mesh directory instead. The backend reads the
`soccar/`, `hoops/`, and `dropshot/` folders that exist in that directory. A
match needs the files for its mode. Use `--debug-mesh-init` to print debug
output while the meshes load.

### Match rules and mutators

Kickoff ends on the first ball touch or after two simulated seconds. The
match clock starts once play is active. A team wins immediately when it
reaches `max_score`. With an unlimited score, the match clock controls when
most modes end. Heatseeker uses a seven-goal limit unless you set a different
score limit.

Snowday uses a puck. Hoops and Dropshot launch the ball after the kickoff
countdown. Dropshot sends tile damage and ball charge in every game packet.
After a goal, only the floor of the scored-on team resets. When a tied match
enters overtime, tile damage remains on both sides. Heatseeker serves the ball
at kickoff. After a goal, the team that conceded serves next.

`MatchConfiguration` supports world gravity, ball size and maximum speed,
boost amount and strength, standard demolition modes, demo respawn time, and
`SloMo` (`0.65x`). `NoBoost` disables boost pads and sets the tank to zero.
`Reverse` gravity inverts standard gravity.

Core's native RocketSim prediction sidecar embeds all collision meshes.
Core needs no mesh environment variable. The sidecar models Snowday pucks,
live Dropshot tiles, and Heatseeker homing. If the sidecar is missing, Core
uses its legacy predictor. Forecasts do not include future car touches or
match resets.

### Determinism

`--seed <u64>` sets the RocketSim arena RNG seed. Without it, RocketSim picks
a random seed for each new arena.

Each match creates a new arena. When `--seed` is set, the backend applies it to
every arena. If you start the same configuration again, the new arena starts
the same arena RNG sequence. A new backend process with the same `--seed` and
configuration does the same. When `--seed` is set, the backend logs
`Simulation RNG seed: <value>` at match start.

The arena RNG persists within a match. Kickoff spawn order, demo respawn pads,
and the initial Heatseeker serve side use the same stream. Each event advances
the stream. After a Heatseeker goal, the simulator gives the serve to the
conceding team, but the RocketSim kickoff reset still consumes the arena RNG.
Two runs that differ in those events can produce different results from that
point.

A seed does not make a whole match bit-identical. The backend does not control
bot decisions or input timing. A real-time or capped match maps inputs to ticks
by wall-clock arrival. An uncapped match removes the timer wait, but the bots
must still send the same inputs on the same ticks. Use the same backend and
RocketSim build for both runs. Different builds can change the physics results.

### Unsupported settings and rejected matches

The backend checks the match settings that it cannot apply. A valid match still
starts. The backend prints one warning that lists each unsupported setting with
a non-default value. For each setting, the warning gives the requested value
and the value used instead. Settings at their default values produce no
warning. The warning does not stop the match.

The warning includes map overrides, replay saving, freeplay, multi-ball,
series, `TimeWarp`, ball type, ball weight, ball bounciness, ball gravity,
rumble, ball-contact demolitions, goal-reset disabling, and scoring rules.

An invalid configuration does not start. Examples are an unsupported game
mode, more than 64 players, an invalid team, more than one human, a Psyonix
bot, an unknown car product ID, or an arena that cannot be created. The backend
logs the reason, clears the match, and sends a `MatchRejected` message to Core.
Core logs the reason, which names the failing setting, player, or arena. The
backend keeps the connection and waits for another configuration, so you can
start a new match without a backend restart.

Use a compatible RLBot Core and RLBotSim pair. An older Core without support
for the simulator `MatchRejected` message can stay waiting for the match to
start, and cannot show the rejection reason.

### Bot commands

`DesiredGameState` can change ball and car position, rotation, linear and
angular velocity, car boost, gravity, and game speed. Unset components keep
their values. A gravity value of `0` restores the match's configured gravity.
Game speed accepts finite positive values. The backend clamps the value to
`0.05x` through `4x`, or to `0.05x` through `1x` when a human plays. Lockstep
still waits for custom bot input. Rocket League console commands are not
supported.

`SetLoadout` accepts a car product ID and changes the car's RocketSim hitbox
family. It does not apply paint or other cosmetics. The car keeps its slot,
pose, and controls. A change can reset transient contacts for rebuilt bodies.

The backend rate-limits wait messages for custom bot input. It checks every
`0.5 s`. The first message arrives after at least two seconds and names each
missing player. Later messages repeat after at least five seconds. A simulated
tick resets the timer.

### Viewer

Rendered mode is the default. The backend uses `rocketsim_vis` 0.4.3 to attach
to `rocketsim-viewer` at `127.0.0.1:39201`. If the viewer is missing or does
not start, the backend continues without rendering. The match does not stop.
The backend logs viewer connection changes. It reports when it waits for the
viewer, when the viewer connects, when the connection drops, and when the viewer
reconnects. A dropped viewer does not stop the match. The backend logs each new
viewer error once. It does not repeat an error that stays the same. Coalesced
frames are normal and do not produce an error. `--headless` skips the viewer
attach. Use `--viewer-addr` with a numeric address and port to connect to a
viewer that you start separately.

Bot render groups support lines, polylines, screen text, world text, and
screen rectangles. Lines can follow a car or the ball. The viewer does not
support `Rect3D`, text attached to a car or ball, or world offsets on relative
anchors. Replacing or removing a render group affects only its sender's group.

The viewer shows each player's name above their car. Use **Car name tags** in the
viewer settings to turn the tags on or off.

The viewer shows both team scores, the match clock, and the kickoff countdown.
If the debug overlay is hidden, press `F3` to show it.
The match clock counts up in overtime and in matches with unlimited time.

Use **Slower** and **Faster** to step through `0.25x`, `0.5x`, `1x`, `2x`, and
`4x`. Use **Real-time (1x)** to return to `1x`. **Max (uncapped)** is available
only when the match has custom bots and no human. At uncapped speed, the
simulator waits for input from all custom bots before each tick. `--lockstep`
also waits for input from all custom bots at capped speeds.

`--lockstep` starts a match with custom bots and no human at uncapped speed.
A `SloMo` match starts capped at `0.65x`. Every other match starts at `1x`.
A zero-bot lockstep match does not wait for input. Only a match with custom
bots and no human can use uncapped speed.
Use **Pause / Resume** to stop or resume the simulation. The match clock and
kickoff countdown stop while the match is paused.
If the buttons are hidden, enable **Action buttons** in the viewer settings.

#### Human players

Add a car with `type = "human"` to the RLBot match configuration. Use a Core
build that supports simulator startup without bots or scripts for a human-only
match.

The viewer starts in the human car's chase camera. Use your viewer keyboard
or controller bindings to drive. If you change cameras, use **Follow my car**
to return. Turn off the viewer's local **No inputs** setting if it is on.
In a bot-only match, RLBotSim locks the viewer to spectate-only mode.

Human matches run at `1x` or slower. A requested game speed above `1x` clamps
to `1x`. **Max (uncapped)** is not available. `--lockstep` still waits for
custom bot input. It does not wait for viewer input. If the viewer
disconnects, the human car has neutral controls and the match continues. The
backend does not keep the last driving input while the viewer is disconnected.
A headless human match is useful for bot tests: the human car stays neutral and
the match continues.

#### Install the viewer

The viewer needs a desktop display and OpenGL 3.3 support. The launcher uses
the path in `ROCKETSIM_VIEWER` when the variable is set. Otherwise it looks
for `rocketsim-viewer` beside the backend executable and then on `PATH`.

Install the viewer before a rendered run. The crate is `rocketsim_viewer`.
The installed binary is `rocketsim-viewer`.

```sh
cargo install --locked rocketsim_viewer --version 0.4.3
```

A source build needs your platform's graphics libraries. On Linux, install
`pkg-config` and the `libudev` development package. On Debian or Ubuntu, the
packages are `pkg-config` and `libudev-dev`.

If you have [cargo-binstall](https://github.com/cargo-bins/cargo-binstall),
install a prebuilt binary:

```sh
cargo binstall rocketsim_viewer@0.4.3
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
  - Lockstep waits for input from all custom bots before it sends the next
    `GamePacket`.

## Tests

Run the full suite with:

```sh
cargo test --locked
```

The TCP tests start the backend and send packets from a test server. They do
not need Core or the viewer. The backend uses the embedded collision meshes by
default.

Set `RLBOTSIM_TEST_MESHES` to start the test backend with `--meshes` and a
different mesh directory. The directory must contain the mesh files for every
mode that a test uses.
