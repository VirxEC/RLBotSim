//! Repeated mode switches, Heatseeker serves, goal boundaries, countdown
//! goals, and overtime.
//!
//! These tests use the real RLBot TCP protocol and the `rlbot_sim` binary.
//! They set every tested state with `DesiredGameState` so the result does not
//! depend on random kickoff poses.
//!
//! Run them with:
//!
//! ```sh
//! cargo test --locked -p rlbot_sim --test mode_regression
//! ```
//!
//! The backend uses the embedded collision meshes. Set
//! `RLBOTSIM_TEST_MESHES` to use another mesh folder instead.

use std::{
    future::Future,
    net::Ipv6Addr,
    path::PathBuf,
    process::{Child, Command},
    time::Duration,
};

use rlbot_flat::{
    flat,
    planus::{Builder, ReadAsRoot},
};
use rocketsim::{
    CarBodyConfig, GameMode, Team, Vec3A,
    consts::{
        GRAVITY_Z, TICK_RATE, TICK_TIME, ball, boost_pads, dropshot, goal, heatseeker, snowday,
    },
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_hrtime::sleep;

const TICKS_PER_SECOND: u32 = TICK_RATE as u32;
const KICKOFF_TICKS: u32 = 2 * TICKS_PER_SECOND;
const COUNTDOWN_TICKS: u32 = 3 * TICKS_PER_SECOND;
const REGULATION_TICKS: u32 = 5 * 60 * TICKS_PER_SECOND;

/// Hoops scoring uses `y.abs() * 0.9 - 2770` as the vertical offset from the
/// hoop center. These values match RocketSim's hoop check.
const HOOPS_GOAL_SCALE_Y: f32 = 0.9;
const HOOPS_GOAL_OFFSET_Y: f32 = 2770.0;

struct Backend(Child);

impl Drop for Backend {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn send(stream: &mut TcpStream, message: impl Into<flat::InterfaceMessage>) {
    let mut builder = Builder::new();
    let payload = builder.finish(flat::InterfacePacket::from(message.into()), None);
    stream
        .write_u16(u16::try_from(payload.len()).unwrap())
        .await
        .unwrap();
    stream.write_all(payload).await.unwrap();
}

async fn recv(stream: &mut TcpStream) -> flat::CoreMessage {
    let len = stream.read_u16().await.unwrap();
    let mut payload = vec![0; usize::from(len)];
    stream.read_exact(&mut payload).await.unwrap();
    flat::CorePacket::try_from(flat::CorePacketRef::read_as_root(&payload).unwrap())
        .unwrap()
        .message
}

async fn recv_game_packet(stream: &mut TcpStream) -> flat::GamePacket {
    let flat::CoreMessage::GamePacket(packet) = recv(stream).await else {
        panic!("Expected a game packet");
    };
    *packet
}

fn bot(player_id: i32, team: u32, car_id: u32, name: &str) -> flat::PlayerConfiguration {
    flat::PlayerConfiguration {
        player_id,
        team,
        variety: flat::PlayerClass::CustomBot(Box::new(flat::CustomBot {
            name: name.to_owned(),
            loadout: Some(Box::new(flat::PlayerLoadout {
                car_id,
                ..flat::PlayerLoadout::default()
            })),
            ..flat::CustomBot::default()
        })),
    }
}

fn custom_bot_name(config: &flat::PlayerConfiguration) -> &str {
    let flat::PlayerClass::CustomBot(bot) = &config.variety else {
        panic!("Expected a custom bot");
    };
    &bot.name
}

async fn send_input(stream: &mut TcpStream, player_index: u32) {
    send(
        stream,
        flat::PlayerInput {
            player_index,
            controller_state: flat::ControllerState::default(),
        },
    )
    .await;
}

async fn step_idle(stream: &mut TcpStream, num_players: usize) -> flat::GamePacket {
    for index in 0..num_players {
        send_input(stream, index as u32).await;
    }
    recv_game_packet(stream).await
}

async fn force_ball(stream: &mut TcpStream, x: f32, y: f32, z: f32) {
    send(
        stream,
        flat::DesiredGameState {
            ball_states: vec![flat::DesiredBallState {
                physics: Box::new(flat::DesiredPhysics {
                    location: Some(Box::new(flat::Vector3Partial {
                        x: Some(x.into()),
                        y: Some(y.into()),
                        z: Some(z.into()),
                    })),
                    velocity: Some(Box::new(flat::Vector3Partial {
                        x: Some(0.0.into()),
                        y: Some(0.0.into()),
                        z: Some(0.0.into()),
                    })),
                    ..flat::DesiredPhysics::default()
                }),
            }],
            ..flat::DesiredGameState::default()
        },
    )
    .await;
}

async fn assert_no_packet(stream: &mut TcpStream) {
    tokio::select! {
        _ = recv(stream) => panic!("An ended match must not send another packet"),
        () = sleep(Duration::from_millis(100)) => {}
    }
}

async fn step_to_kickoff(stream: &mut TcpStream, num_players: usize) -> flat::GamePacket {
    for _ in 0..COUNTDOWN_TICKS + 2 {
        let packet = step_idle(stream, num_players).await;
        match packet.match_info.match_phase {
            flat::MatchPhase::Countdown => {}
            flat::MatchPhase::Kickoff => return packet,
            other => panic!("Expected Countdown or Kickoff, got {other:?}"),
        }
    }
    panic!("The countdown did not reach the kickoff");
}

/// Heatseeker serve pose and velocity for `serving_team`.
///
/// RocketSim's base serve is on the Blue side. Orange mirrors it through the
/// arena center.
fn heatseeker_serve_state(team: Team) -> (Vec3A, Vec3A) {
    let y_dir = team.get_y_dir();
    let scale = Vec3A::new(y_dir, -y_dir, 1.0);
    (
        heatseeker::BALL_START_POS * scale,
        heatseeker::BALL_START_VEL * scale,
    )
}

fn heatseeker_serve_team(ball: &flat::BallInfo) -> Team {
    if ball.physics.location.y < 0.0 {
        Team::Blue
    } else {
        Team::Orange
    }
}

fn assert_vec3_near(actual: &flat::Vector3, expected: Vec3A, tolerance: f32, context: &str) {
    assert!(
        (actual.x - expected.x).abs() <= tolerance,
        "{context}: x {} != {}",
        actual.x,
        expected.x
    );
    assert!(
        (actual.y - expected.y).abs() <= tolerance,
        "{context}: y {} != {}",
        actual.y,
        expected.y
    );
    assert!(
        (actual.z - expected.z).abs() <= tolerance,
        "{context}: z {} != {}",
        actual.z,
        expected.z
    );
}

fn assert_ball_idle(ball: &flat::BallInfo, expected_pos: Vec3A, context: &str) {
    assert_vec3_near(&ball.physics.location, expected_pos, 0.01, context);
    let velocity = &ball.physics.velocity;
    assert!(
        velocity.x.abs() < 1e-3 && velocity.y.abs() < 1e-3 && velocity.z.abs() < 1e-3,
        "{context}: ball must not move, velocity is {velocity:?}"
    );
    let angular_velocity = &ball.physics.angular_velocity;
    assert!(
        angular_velocity.x.abs() < 1e-3
            && angular_velocity.y.abs() < 1e-3
            && angular_velocity.z.abs() < 1e-3,
        "{context}: ball must not spin, angular velocity is {angular_velocity:?}"
    );
    assert_eq!(
        ball.target_speed,
        heatseeker::INITIAL_TARGET_SPEED,
        "{context}: target speed"
    );
}

fn assert_ball_served(ball: &flat::BallInfo, served_by: Team, context: &str) {
    let (_, expected_velocity) = heatseeker_serve_state(served_by);
    let velocity = &ball.physics.velocity;
    assert!(
        velocity.x.abs() < 5.0,
        "{context}: unexpected x velocity {}",
        velocity.x
    );
    assert!(
        (velocity.y - expected_velocity.y).abs() < 5.0,
        "{context}: y velocity {} != {}",
        velocity.y,
        expected_velocity.y
    );
    assert!(
        velocity.z > 0.0 && (velocity.z - expected_velocity.z).abs() < 20.0,
        "{context}: z velocity {} is not near {}",
        velocity.z,
        expected_velocity.z
    );
    assert_eq!(
        ball.target_speed,
        heatseeker::INITIAL_TARGET_SPEED,
        "{context}: target speed"
    );
}

/// Returns the explicit mesh directory from `RLBOTSIM_TEST_MESHES`.
/// Tests use the embedded meshes when the variable is unset.
fn mesh_override() -> Option<PathBuf> {
    std::env::var_os("RLBOTSIM_TEST_MESHES").map(PathBuf::from)
}

fn spawn_backend(port: u16) -> Backend {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rlbot_sim"));
    command
        .args(["--headless", "--lockstep", "--rlbot-port"])
        .arg(port.to_string());
    if let Some(meshes) = mesh_override() {
        command.arg("--meshes").arg(meshes);
    }
    Backend(command.spawn().unwrap())
}

async fn run_backend<F, Fut>(label: &str, timeout: Duration, exchange: F)
where
    F: FnOnce(TcpStream) -> Fut,
    Fut: Future<Output = ()>,
{
    let listener = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut backend = spawn_backend(port);
    let run = async {
        let (stream, _) = listener.accept().await.unwrap();
        stream.set_nodelay(true).unwrap();
        exchange(stream).await;
        loop {
            if let Some(status) = backend.0.try_wait().unwrap() {
                assert!(status.success(), "{label} backend exited with {status}");
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        () = run => {},
        () = sleep(timeout) => panic!("{label} timed out after {timeout:?}"),
    }
}

struct MatchSpec<'a> {
    mode: flat::GameMode,
    players: &'a [flat::PlayerConfiguration],
    instant_start: bool,
    mutators: Option<Box<flat::MutatorSettings>>,
}

async fn start_match(
    stream: &mut TcpStream,
    spec: MatchSpec<'_>,
) -> (flat::FieldInfo, flat::GamePacket) {
    send(
        stream,
        flat::MatchConfiguration {
            game_mode: spec.mode,
            player_configurations: spec.players.to_vec(),
            instant_start: spec.instant_start,
            enable_state_setting: true,
            mutators: spec.mutators,
            ..flat::MatchConfiguration::default()
        },
    )
    .await;
    let flat::CoreMessage::FieldInfo(field) = recv(stream).await else {
        panic!("Expected field info for {:?}", spec.mode);
    };
    send(stream, flat::StartCommand::default()).await;
    (*field, recv_game_packet(stream).await)
}

struct ModeSpec {
    label: &'static str,
    mode: flat::GameMode,
    sim_mode: GameMode,
    players: Vec<flat::PlayerConfiguration>,
}

fn mode_specs() -> Vec<ModeSpec> {
    vec![
        ModeSpec {
            label: "Dropshot",
            mode: flat::GameMode::Dropshot,
            sim_mode: GameMode::Dropshot,
            players: vec![
                bot(1100, 0, 29, "Drop Blue"),
                bot(1101, 1, 0, "Drop Orange"),
            ],
        },
        ModeSpec {
            label: "Hoops",
            mode: flat::GameMode::Hoops,
            sim_mode: GameMode::Hoops,
            // Reverse the roster order to prove the list follows the
            // configuration and is not sorted by team.
            players: vec![
                bot(1200, 1, 0, "Hoops Orange"),
                bot(1201, 0, 29, "Hoops Blue"),
            ],
        },
        ModeSpec {
            label: "Snowday",
            mode: flat::GameMode::Snowday,
            sim_mode: GameMode::Snowday,
            players: vec![
                bot(1300, 0, 29, "Snow Blue A"),
                bot(1301, 1, 0, "Snow Orange A"),
                bot(1302, 0, 30, "Snow Blue B"),
            ],
        },
        ModeSpec {
            label: "Soccar",
            mode: flat::GameMode::Soccar,
            sim_mode: GameMode::Soccar,
            // Shrink the roster to prove that old cars do not survive.
            players: vec![bot(1400, 0, 29, "Soccar Blue")],
        },
    ]
}

fn sphere_diameter(ball: &flat::BallInfo) -> f32 {
    let flat::CollisionShape::SphereShape(shape) = &ball.shape else {
        panic!("Expected a sphere ball");
    };
    shape.diameter
}

fn cylinder_dimensions(ball: &flat::BallInfo) -> (f32, f32) {
    let flat::CollisionShape::CylinderShape(shape) = &ball.shape else {
        panic!("Expected a cylinder puck");
    };
    (shape.diameter, shape.height)
}

fn check_mode_initial(spec: &ModeSpec, field: &flat::FieldInfo, packet: &flat::GamePacket) {
    // Dropshot disables pads even though RocketSim exposes the Soccar fallback layout.
    let expected_pads = if spec.sim_mode == GameMode::Dropshot {
        0
    } else {
        boost_pads::get_locations(spec.sim_mode, false).len()
            + boost_pads::get_locations(spec.sim_mode, true).len()
    };
    assert_eq!(field.boost_pads.len(), expected_pads, "{}", spec.label);
    assert_eq!(packet.boost_pads.len(), expected_pads, "{}", spec.label);
    assert!(
        packet
            .boost_pads
            .iter()
            .all(|pad| pad.is_active && pad.timer == 0.0),
        "{} must start with every boost pad active",
        spec.label
    );

    assert_eq!(packet.balls.len(), 1, "{}", spec.label);
    match spec.sim_mode {
        GameMode::Dropshot => {
            assert!(field.goals.is_empty(), "Dropshot has no goal openings");
            assert!(field.boost_pads.is_empty(), "Dropshot has no boost pads");
            assert_eq!(field.tiles.len(), 2 * dropshot::NUM_TILES_PER_TEAM);
            assert_eq!(packet.tiles.len(), 2 * dropshot::NUM_TILES_PER_TEAM);
            assert!(
                packet
                    .tiles
                    .iter()
                    .all(|tile| *tile == flat::TileDamageLevel::Start),
                "Dropshot tiles must start undamaged"
            );
            assert_eq!(
                sphere_diameter(&packet.balls[0]),
                2.0 * ball::get_radius(GameMode::Dropshot)
            );
            assert_eq!(packet.balls[0].charge_level, 0);
        }
        GameMode::Hoops => {
            assert_eq!(field.goals.len(), 2);
            assert!(field.tiles.is_empty(), "Hoops has no tiles");
            assert!(packet.tiles.is_empty(), "Hoops has no tiles");
            assert_eq!(
                sphere_diameter(&packet.balls[0]),
                2.0 * ball::get_radius(GameMode::Hoops)
            );
            assert_eq!(packet.balls[0].charge_level, -1);
        }
        GameMode::Snowday => {
            assert_eq!(field.goals.len(), 2);
            assert!(field.tiles.is_empty(), "Snowday has no tiles");
            assert!(packet.tiles.is_empty(), "Snowday has no tiles");
            let (diameter, height) = cylinder_dimensions(&packet.balls[0]);
            assert_eq!(diameter, 2.0 * snowday::PUCK_RADIUS);
            assert_eq!(height, snowday::PUCK_HEIGHT);
            assert_eq!(packet.balls[0].charge_level, -1);
        }
        GameMode::Soccar => {
            assert_eq!(field.goals.len(), 2);
            for (index, goal_info) in field.goals.iter().enumerate() {
                assert_eq!(goal_info.team_num, index as i32);
                assert_eq!(goal_info.width, 2.0 * goal::SOCCAR_GOAL_HALF_WIDTH);
                assert_eq!(goal_info.height, goal::SOCCAR_GOAL_HEIGHT);
            }
            assert!(field.tiles.is_empty(), "Soccar has no tiles");
            assert!(packet.tiles.is_empty(), "Soccar has no tiles");
            assert_eq!(
                sphere_diameter(&packet.balls[0]),
                2.0 * ball::get_radius(GameMode::Soccar)
            );
            assert_eq!(packet.balls[0].charge_level, -1);
        }
        other => panic!("Unsupported mode in the mode switch test: {other:?}"),
    }

    assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Kickoff);
    assert_eq!(
        packet.match_info.frame_num, 1,
        "{} must start at frame 1",
        spec.label
    );
    assert_eq!(packet.match_info.game_time_remaining, 300.0);
    assert_eq!(packet.match_info.seconds_elapsed, TICK_TIME);
    assert!(!packet.match_info.is_overtime);
    assert!(!packet.match_info.is_unlimited_time);
    assert_eq!(packet.match_info.game_speed, 1.0);
    assert_eq!(packet.match_info.world_gravity_z, GRAVITY_Z);
    assert_eq!(packet.match_info.last_spectated, u32::MAX);
    assert_eq!(packet.teams[0].score, 0, "{}", spec.label);
    assert_eq!(packet.teams[1].score, 0, "{}", spec.label);

    assert_eq!(packet.players.len(), spec.players.len(), "{}", spec.label);
    for (player, config) in packet.players.iter().zip(&spec.players) {
        assert_eq!(player.player_id, config.player_id, "{}", spec.label);
        assert_eq!(player.team, config.team, "{}", spec.label);
        assert_eq!(player.name, custom_bot_name(config), "{}", spec.label);
        assert_eq!(player.latest_touch, None, "{}", spec.label);
        assert_eq!(player.score_info.goals, 0, "{}", spec.label);
        assert_eq!(player.score_info.own_goals, 0, "{}", spec.label);
        assert_eq!(player.score_info.assists, 0, "{}", spec.label);
        assert_eq!(player.score_info.saves, 0, "{}", spec.label);
        assert_eq!(player.score_info.shots, 0, "{}", spec.label);
        assert_eq!(player.score_info.demolitions, 0, "{}", spec.label);
    }

    let ball_pos = packet.balls[0].physics.location;
    assert!(ball_pos.x.abs() < 1.0, "{}", spec.label);
    assert!(ball_pos.y.abs() < 1.0, "{}", spec.label);
}

async fn score_once(stream: &mut TcpStream, spec: &ModeSpec) -> flat::GamePacket {
    let (x, y, z) = match spec.sim_mode {
        GameMode::Dropshot => (0.0, 2000.0, -2.0 * ball::get_radius(GameMode::Dropshot)),
        GameMode::Hoops => (
            0.0,
            HOOPS_GOAL_OFFSET_Y / HOOPS_GOAL_SCALE_Y,
            goal::HOOPS_GOAL_SCORE_THRESHOLD_Z - 70.0,
        ),
        GameMode::Snowday => (
            0.0,
            goal::SOCCAR_GOAL_SCORE_BASE_THRESHOLD_Y + snowday::PUCK_RADIUS + 200.0,
            300.0,
        ),
        GameMode::Soccar => (
            0.0,
            goal::SOCCAR_GOAL_SCORE_BASE_THRESHOLD_Y + ball::get_radius(GameMode::Soccar) + 200.0,
            300.0,
        ),
        other => panic!("Unsupported mode in the mode switch test: {other:?}"),
    };
    force_ball(stream, x, y, z).await;
    step_idle(stream, spec.players.len()).await
}

async fn dirty_state(stream: &mut TcpStream, spec: &ModeSpec) -> flat::GamePacket {
    send(
        stream,
        flat::SetLoadout {
            index: 0,
            loadout: Box::new(flat::PlayerLoadout {
                car_id: 30,
                ..flat::PlayerLoadout::default()
            }),
        },
    )
    .await;
    send(
        stream,
        flat::DesiredGameState {
            car_states: vec![flat::DesiredCarState {
                boost_amount: Some(77.0.into()),
                ..flat::DesiredCarState::default()
            }],
            match_info: Some(Box::new(flat::DesiredMatchInfo {
                world_gravity_z: Some((-900.0).into()),
                game_speed: Some(2.0.into()),
            })),
            ..flat::DesiredGameState::default()
        },
    )
    .await;
    step_idle(stream, spec.players.len()).await
}

async fn play_mode_switching(mut stream: TcpStream) {
    let all = mode_specs();

    // Two passes prove that repeated switches do not accumulate state.
    for pass in 0..2 {
        for spec in &all {
            let (field, initial) = start_match(
                &mut stream,
                MatchSpec {
                    mode: spec.mode,
                    players: &spec.players,
                    instant_start: true,
                    mutators: None,
                },
            )
            .await;
            check_mode_initial(spec, &field, &initial);

            let scored = score_once(&mut stream, spec).await;
            assert_eq!(scored.teams[0].score, 1, "{} pass {pass}", spec.label);
            assert_eq!(scored.teams[1].score, 0, "{} pass {pass}", spec.label);
            assert_eq!(
                scored.match_info.match_phase,
                flat::MatchPhase::Kickoff,
                "{} pass {pass}",
                spec.label
            );

            let dirty = dirty_state(&mut stream, spec).await;
            assert_eq!(dirty.teams[0].score, 1, "{} pass {pass}", spec.label);
            assert_eq!(dirty.teams[1].score, 0, "{} pass {pass}", spec.label);
            assert_eq!(dirty.match_info.world_gravity_z, -900.0);
            assert_eq!(dirty.match_info.game_speed, 2.0);
            assert_eq!(
                dirty.players[0].hitbox.length,
                CarBodyConfig::MERC.hitbox_size().x,
                "{} pass {pass}",
                spec.label
            );
            assert_eq!(dirty.players[0].boost, 77.0, "{} pass {pass}", spec.label);
        }
    }

    // The next mode must replace the previous score, loadout, ball shape,
    // tiles, gravity, game speed, and roster.
    send(
        &mut stream,
        flat::StopCommand {
            shutdown_server: true,
        },
    )
    .await;
}

async fn play_goal_boundaries(mut stream: TcpStream) {
    let players = vec![bot(2100, 0, 29, "Goal Boundary")];
    let (_, initial) = start_match(
        &mut stream,
        MatchSpec {
            mode: flat::GameMode::Soccar,
            players: &players,
            instant_start: true,
            mutators: None,
        },
    )
    .await;
    assert_eq!(initial.match_info.match_phase, flat::MatchPhase::Kickoff);

    // RocketSim scores a Soccar ball when `abs(y)` is greater than the base
    // threshold plus the ball radius. The comparison is strict.
    let threshold = goal::SOCCAR_GOAL_SCORE_BASE_THRESHOLD_Y + ball::get_radius(GameMode::Soccar);

    for y in [threshold - 0.5, threshold, -(threshold - 0.5), -threshold] {
        force_ball(&mut stream, 0.0, y, 300.0).await;
        let packet = step_idle(&mut stream, players.len()).await;
        assert_eq!(
            packet.teams[0].score, 0,
            "Blue goal must ignore y = {y} (threshold {threshold})"
        );
        assert_eq!(
            packet.teams[1].score, 0,
            "Orange goal must ignore y = {y} (threshold {threshold})"
        );
        assert_eq!(
            packet.match_info.match_phase,
            flat::MatchPhase::Kickoff,
            "A no-goal must not restart the kickoff"
        );
    }

    // One unit past the threshold must score for the blue team.
    force_ball(&mut stream, 0.0, threshold + 1.0, 300.0).await;
    let packet = step_idle(&mut stream, players.len()).await;
    assert_eq!(packet.teams[0].score, 1);
    assert_eq!(packet.teams[1].score, 0);
    assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Kickoff);

    // One unit past the other threshold must score for the orange team.
    force_ball(&mut stream, 0.0, -(threshold + 1.0), 300.0).await;
    let packet = step_idle(&mut stream, players.len()).await;
    assert_eq!(packet.teams[0].score, 1);
    assert_eq!(packet.teams[1].score, 1);
    assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Kickoff);

    send(
        &mut stream,
        flat::StopCommand {
            shutdown_server: true,
        },
    )
    .await;
}

async fn play_countdown_forced_goal(mut stream: TcpStream) {
    let players = vec![bot(2200, 0, 29, "Countdown Goal")];
    let (_, initial) = start_match(
        &mut stream,
        MatchSpec {
            mode: flat::GameMode::Soccar,
            players: &players,
            instant_start: false,
            mutators: None,
        },
    )
    .await;
    assert_eq!(initial.match_info.match_phase, flat::MatchPhase::Countdown);
    assert_eq!(initial.match_info.frame_num, 1);

    // Force the ball over the goal line while the countdown runs.
    let threshold = goal::SOCCAR_GOAL_SCORE_BASE_THRESHOLD_Y + ball::get_radius(GameMode::Soccar);
    force_ball(&mut stream, 0.0, threshold + 1.0, 300.0).await;
    let packet = step_idle(&mut stream, players.len()).await;
    assert_eq!(packet.teams[0].score, 1);
    assert_eq!(packet.teams[1].score, 0);
    assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Countdown);

    // The ball must reset to the kickoff position.
    let ball_pos = packet.balls[0].physics.location;
    assert!(ball_pos.x.abs() < 1.0);
    assert!(ball_pos.y.abs() < 1.0);

    // The countdown must still finish and hand over to the kickoff. A correct
    // fix restarts the countdown, so allow two countdown periods here.
    let mut packet = packet;
    let goal_frame = packet.match_info.frame_num;
    let mut frame = goal_frame;
    while packet.match_info.match_phase == flat::MatchPhase::Countdown {
        packet = step_idle(&mut stream, players.len()).await;
        frame += 1;
        assert!(
            frame <= goal_frame + 2 * COUNTDOWN_TICKS,
            "The countdown did not finish after a forced goal"
        );
    }
    assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Kickoff);

    send(
        &mut stream,
        flat::StopCommand {
            shutdown_server: true,
        },
    )
    .await;
}

async fn play_countdown_goal_restart(mut stream: TcpStream) {
    let players = vec![bot(2300, 0, 29, "Countdown Restart")];
    let (_, initial) = start_match(
        &mut stream,
        MatchSpec {
            mode: flat::GameMode::Soccar,
            players: &players,
            instant_start: false,
            mutators: None,
        },
    )
    .await;

    // Move to the frame just before the first countdown would end.
    let mut packet = initial;
    for _ in 1..COUNTDOWN_TICKS - 1 {
        packet = step_idle(&mut stream, players.len()).await;
    }
    assert_eq!(
        packet.match_info.match_phase,
        flat::MatchPhase::Countdown,
        "Precondition: a countdown must be running"
    );

    // Score at the end of the countdown. A goal resets the kickoff, so a new
    // three-second countdown must begin.
    let threshold = goal::SOCCAR_GOAL_SCORE_BASE_THRESHOLD_Y + ball::get_radius(GameMode::Soccar);
    force_ball(&mut stream, 0.0, threshold + 1.0, 300.0).await;
    let packet = step_idle(&mut stream, players.len()).await;
    assert_eq!(packet.teams[0].score, 1);
    assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Countdown);

    // The countdown must restart with a full length. A stale anchor would
    // end the new countdown after one tick.
    for _ in 0..COUNTDOWN_TICKS - 1 {
        let packet = step_idle(&mut stream, players.len()).await;
        assert_eq!(
            packet.match_info.match_phase,
            flat::MatchPhase::Countdown,
            "The countdown must restart after a goal"
        );
    }

    send(
        &mut stream,
        flat::StopCommand {
            shutdown_server: true,
        },
    )
    .await;
}

async fn play_overtime_winner(mut stream: TcpStream) {
    let players = vec![bot(2400, 0, 29, "Overtime")];
    let (_, initial) = start_match(
        &mut stream,
        MatchSpec {
            mode: flat::GameMode::Soccar,
            players: &players,
            instant_start: true,
            mutators: None,
        },
    )
    .await;
    assert_eq!(initial.match_info.match_phase, flat::MatchPhase::Kickoff);

    let mut packet = initial;
    let mut frames = packet.match_info.frame_num;
    while !packet.match_info.is_overtime {
        packet = step_idle(&mut stream, players.len()).await;
        frames += 1;
        assert!(
            frames <= KICKOFF_TICKS + REGULATION_TICKS + 2,
            "Regulation did not end after {frames} ticks"
        );
    }
    assert_eq!(packet.teams[0].score, 0);
    assert_eq!(packet.teams[1].score, 0);
    assert_eq!(packet.match_info.game_time_remaining, 0.0);
    assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Kickoff);

    // A single overtime goal wins the match.
    let threshold = goal::SOCCAR_GOAL_SCORE_BASE_THRESHOLD_Y + ball::get_radius(GameMode::Soccar);
    force_ball(&mut stream, 0.0, threshold + 1.0, 300.0).await;
    let packet = step_idle(&mut stream, players.len()).await;
    assert_eq!(packet.teams[0].score, 1);
    assert_eq!(packet.teams[1].score, 0);
    assert!(packet.match_info.is_overtime);
    assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Ended);

    assert_no_packet(&mut stream).await;

    send(
        &mut stream,
        flat::StopCommand {
            shutdown_server: true,
        },
    )
    .await;
}

async fn play_final_regulation_tick_goal(mut stream: TcpStream) {
    let players = vec![bot(2600, 0, 29, "Final Tick")];
    let (_, initial) = start_match(
        &mut stream,
        MatchSpec {
            mode: flat::GameMode::Soccar,
            players: &players,
            instant_start: true,
            mutators: None,
        },
    )
    .await;
    assert_eq!(initial.match_info.match_phase, flat::MatchPhase::Kickoff);

    // With instant start, the kickoff ends at `KICKOFF_TICKS` and regulation
    // then lasts `REGULATION_TICKS` active ticks.
    let final_frame = KICKOFF_TICKS + REGULATION_TICKS;
    let mut packet = initial;
    while packet.match_info.frame_num < final_frame - 1 {
        packet = step_idle(&mut stream, players.len()).await;
    }
    assert_eq!(packet.match_info.frame_num, final_frame - 1);
    assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Active);
    assert_eq!(packet.teams[0].score, 0);
    assert_eq!(packet.teams[1].score, 0);
    assert!(
        (packet.match_info.game_time_remaining - TICK_TIME).abs() < 1e-6,
        "Expected one tick left, got {}",
        packet.match_info.game_time_remaining
    );

    // A goal on the final regulation tick must win the match instead of
    // forcing overtime.
    let threshold = goal::SOCCAR_GOAL_SCORE_BASE_THRESHOLD_Y + ball::get_radius(GameMode::Soccar);
    force_ball(&mut stream, 0.0, threshold + 1.0, 300.0).await;
    let packet = step_idle(&mut stream, players.len()).await;
    assert_eq!(packet.match_info.frame_num, final_frame);
    assert_eq!(packet.teams[0].score, 1);
    assert_eq!(packet.teams[1].score, 0);
    assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Ended);
    assert!(!packet.match_info.is_overtime);
    assert_eq!(packet.match_info.game_time_remaining, 0.0);

    assert_no_packet(&mut stream).await;

    send(
        &mut stream,
        flat::StopCommand {
            shutdown_server: true,
        },
    )
    .await;
}

async fn play_heatseeker(mut stream: TcpStream) {
    let players = vec![
        bot(2500, 0, 29, "Heatseeker Blue"),
        bot(2501, 1, 0, "Heatseeker Orange"),
    ];
    let (field, mut packet) = start_match(
        &mut stream,
        MatchSpec {
            mode: flat::GameMode::Heatseeker,
            players: &players,
            instant_start: false,
            mutators: None,
        },
    )
    .await;

    assert_eq!(field.goals.len(), 2);
    for (index, goal_info) in field.goals.iter().enumerate() {
        assert_eq!(goal_info.team_num, index as i32);
        assert_eq!(goal_info.width, 2.0 * goal::SOCCAR_GOAL_HALF_WIDTH);
        assert_eq!(goal_info.height, goal::SOCCAR_GOAL_HEIGHT);
    }
    assert!(field.tiles.is_empty());
    let expected_pads = boost_pads::get_locations(GameMode::Heatseeker, false).len()
        + boost_pads::get_locations(GameMode::Heatseeker, true).len();
    assert_eq!(field.boost_pads.len(), expected_pads);
    assert_eq!(packet.boost_pads.len(), expected_pads);
    assert!(
        packet
            .boost_pads
            .iter()
            .all(|pad| pad.is_active && pad.timer == 0.0)
    );

    assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Countdown);
    assert_eq!(packet.match_info.frame_num, 1);
    assert_eq!(packet.balls.len(), 1);
    assert_eq!(
        sphere_diameter(&packet.balls[0]),
        2.0 * ball::get_radius(GameMode::Heatseeker)
    );
    assert_eq!(packet.balls[0].charge_level, -1);

    let initial_serve = heatseeker_serve_team(&packet.balls[0]);
    let (initial_serve_pos, _) = heatseeker_serve_state(initial_serve);
    assert_ball_idle(&packet.balls[0], initial_serve_pos, "Initial countdown");

    // The ball must stay idle for the whole countdown.
    for _ in 0..30 {
        packet = step_idle(&mut stream, players.len()).await;
        assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Countdown);
        assert_ball_idle(&packet.balls[0], initial_serve_pos, "Countdown");
    }

    // The ball must serve on the first kickoff tick.
    let transition = step_to_kickoff(&mut stream, players.len()).await;
    assert_eq!(transition.match_info.match_phase, flat::MatchPhase::Kickoff);
    assert_ball_idle(
        &transition.balls[0],
        initial_serve_pos,
        "Countdown to Kickoff",
    );
    let served = step_idle(&mut stream, players.len()).await;
    assert_eq!(served.match_info.match_phase, flat::MatchPhase::Kickoff);
    assert_ball_served(&served.balls[0], initial_serve, "Initial serve");

    // Blue scores. Orange conceded, so Orange serves from its own side.
    let threshold =
        goal::SOCCAR_GOAL_SCORE_BASE_THRESHOLD_Y + ball::get_radius(GameMode::Heatseeker);
    force_ball(&mut stream, 0.0, threshold + 1.0, 300.0).await;
    let packet = step_idle(&mut stream, players.len()).await;
    assert_eq!(packet.teams[0].score, 1);
    assert_eq!(packet.teams[1].score, 0);
    assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Countdown);
    let (orange_serve_pos, _) = heatseeker_serve_state(Team::Orange);
    assert_ball_idle(&packet.balls[0], orange_serve_pos, "Post-goal countdown");

    for _ in 0..30 {
        let idle = step_idle(&mut stream, players.len()).await;
        assert_eq!(idle.match_info.match_phase, flat::MatchPhase::Countdown);
        assert_ball_idle(&idle.balls[0], orange_serve_pos, "Post-goal countdown");
    }

    let transition = step_to_kickoff(&mut stream, players.len()).await;
    assert_ball_idle(
        &transition.balls[0],
        orange_serve_pos,
        "Post-goal Kickoff transition",
    );
    let served = step_idle(&mut stream, players.len()).await;
    assert_eq!(served.match_info.match_phase, flat::MatchPhase::Kickoff);
    assert_ball_served(
        &served.balls[0],
        Team::Orange,
        "Orange serve after Blue goal",
    );
    assert_eq!(served.teams[0].score, 1);
    assert_eq!(served.teams[1].score, 0);

    // Orange scores. Blue conceded, so Blue serves from its own side.
    force_ball(&mut stream, 0.0, -(threshold + 1.0), 300.0).await;
    let packet = step_idle(&mut stream, players.len()).await;
    assert_eq!(packet.teams[0].score, 1);
    assert_eq!(packet.teams[1].score, 1);
    assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Countdown);
    let (blue_serve_pos, _) = heatseeker_serve_state(Team::Blue);
    assert_ball_idle(
        &packet.balls[0],
        blue_serve_pos,
        "Post-goal countdown (Blue)",
    );

    let transition = step_to_kickoff(&mut stream, players.len()).await;
    assert_ball_idle(
        &transition.balls[0],
        blue_serve_pos,
        "Post-goal Kickoff transition (Blue)",
    );
    let served = step_idle(&mut stream, players.len()).await;
    assert_eq!(served.match_info.match_phase, flat::MatchPhase::Kickoff);
    assert_ball_served(&served.balls[0], Team::Blue, "Blue serve after Orange goal");
    assert_eq!(served.teams[0].score, 1);
    assert_eq!(served.teams[1].score, 1);

    // Soccar must reset the Heatseeker target speed and serve state.
    let (soccar_field, soccar) = start_match(
        &mut stream,
        MatchSpec {
            mode: flat::GameMode::Soccar,
            players: &players,
            instant_start: true,
            mutators: None,
        },
    )
    .await;
    assert_eq!(soccar_field.goals.len(), 2);
    assert!(soccar_field.tiles.is_empty());
    assert_eq!(soccar.match_info.match_phase, flat::MatchPhase::Kickoff);
    assert_eq!(soccar.match_info.frame_num, 1);
    assert_eq!(soccar.teams[0].score, 0);
    assert_eq!(soccar.teams[1].score, 0);
    assert_eq!(soccar.balls.len(), 1);
    assert_eq!(soccar.balls[0].target_speed, 0.0);
    assert_eq!(
        sphere_diameter(&soccar.balls[0]),
        2.0 * ball::get_radius(GameMode::Soccar)
    );
    assert_eq!(soccar.balls[0].charge_level, -1);
    assert_vec3_near(
        &soccar.balls[0].physics.location,
        Vec3A::new(0.0, 0.0, ball::REST_Z),
        0.01,
        "Soccar kickoff",
    );
    let soccar_velocity = &soccar.balls[0].physics.velocity;
    assert!(
        soccar_velocity.x.abs() < 1e-3 && soccar_velocity.y.abs() < 1e-3,
        "Soccar ball must not move horizontally: {soccar_velocity:?}"
    );

    let next = step_idle(&mut stream, players.len()).await;
    assert_eq!(next.balls[0].target_speed, 0.0);
    assert_eq!(next.match_info.match_phase, flat::MatchPhase::Kickoff);
    assert!(next.balls[0].physics.location.x.abs() < 1.0);
    assert!(next.balls[0].physics.location.y.abs() < 1.0);

    send(
        &mut stream,
        flat::StopCommand {
            shutdown_server: true,
        },
    )
    .await;
}

#[tokio::test]
async fn mode_switch_sequence_over_tcp() {
    run_backend("Mode switch", Duration::from_secs(30), play_mode_switching).await;
}

#[tokio::test]
async fn soccar_goal_boundary_over_tcp() {
    run_backend(
        "Goal boundary",
        Duration::from_secs(15),
        play_goal_boundaries,
    )
    .await;
}

#[tokio::test]
async fn countdown_forced_goal_over_tcp() {
    run_backend(
        "Countdown forced goal",
        Duration::from_secs(15),
        play_countdown_forced_goal,
    )
    .await;
}

#[tokio::test]
async fn countdown_goal_restart_over_tcp() {
    run_backend(
        "Countdown goal restart",
        Duration::from_secs(15),
        play_countdown_goal_restart,
    )
    .await;
}

#[tokio::test]
async fn overtime_winner_over_tcp() {
    run_backend(
        "Overtime winner",
        Duration::from_secs(180),
        play_overtime_winner,
    )
    .await;
}

#[tokio::test]
async fn regulation_final_tick_goal_over_tcp() {
    run_backend(
        "Regulation final tick goal",
        Duration::from_secs(180),
        play_final_regulation_tick_goal,
    )
    .await;
}

#[tokio::test]
async fn heatseeker_over_tcp() {
    run_backend("Heatseeker", Duration::from_secs(30), play_heatseeker).await;
}
