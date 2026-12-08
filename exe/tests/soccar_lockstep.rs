use std::{
    future::Future,
    net::Ipv6Addr,
    path::Path,
    process::{Child, Command},
    time::Duration,
};

use rlbot_flat::{
    flat,
    planus::{Builder, ReadAsRoot},
};
use rocketsim::{
    CarBodyConfig, GameMode,
    consts::{TICK_RATE, TICK_TIME, ball, boost_pads, car::jump, dropshot, goal, snowday},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_hrtime::sleep;

const KICKOFF_TICKS: u32 = 2 * TICK_RATE as u32;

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

fn bot(player_id: i32, team: u32, car_id: u32) -> flat::PlayerConfiguration {
    flat::PlayerConfiguration {
        player_id,
        team,
        variety: flat::PlayerClass::CustomBot(Box::new(flat::CustomBot {
            loadout: Some(Box::new(flat::PlayerLoadout {
                car_id,
                ..flat::PlayerLoadout::default()
            })),
            ..flat::CustomBot::default()
        })),
    }
}

async fn play_match(mut stream: TcpStream) {
    send(
        &mut stream,
        flat::MatchConfiguration {
            game_mode: flat::GameMode::Soccar,
            player_configurations: vec![bot(108, 0, 29), bot(201, 1, 0)],
            instant_start: true,
            ..flat::MatchConfiguration::default()
        },
    )
    .await;
    let flat::CoreMessage::FieldInfo(field) = recv(&mut stream).await else {
        panic!("Expected field info before the first game packet");
    };
    assert_eq!(field.goals.len(), 2);
    assert!(field.tiles.is_empty());
    assert_eq!(
        field.goals[0].width,
        2.0 * rocketsim::consts::goal::SOCCAR_GOAL_HALF_WIDTH
    );
    assert_eq!(
        field.goals[0].height,
        rocketsim::consts::goal::SOCCAR_GOAL_HEIGHT
    );

    send(&mut stream, car_loadout(0, 30)).await;
    send(&mut stream, flat::StartCommand::default()).await;
    let flat::CoreMessage::GamePacket(initial) = recv(&mut stream).await else {
        panic!("Expected the initial game packet");
    };
    assert_eq!(initial.boost_pads.len(), field.boost_pads.len());
    assert!(
        initial
            .boost_pads
            .iter()
            .all(|pad| pad.is_active && pad.timer == 0.0)
    );
    assert_eq!(initial.players[0].player_id, 108);
    assert_eq!(initial.players[1].player_id, 201);
    assert_eq!(
        initial.players[0].hitbox.length,
        CarBodyConfig::MERC.hitbox_size().x
    );
    assert_eq!(
        initial.players[1].hitbox.length,
        CarBodyConfig::OCTANE.hitbox_size().x
    );

    send(&mut stream, car_loadout(0, 29)).await;
    send(
        &mut stream,
        flat::DesiredGameState {
            ball_states: vec![flat::DesiredBallState {
                physics: Box::new(flat::DesiredPhysics {
                    location: Some(Box::new(flat::Vector3Partial {
                        x: Some(500.0.into()),
                        ..Default::default()
                    })),
                    rotation: Some(Box::new(flat::RotatorPartial {
                        yaw: Some(0.5.into()),
                        ..Default::default()
                    })),
                    ..Default::default()
                }),
            }],
            car_states: vec![flat::DesiredCarState {
                boost_amount: Some(56.25.into()),
                ..Default::default()
            }],
            match_info: Some(Box::new(flat::DesiredMatchInfo {
                world_gravity_z: Some((-400.0).into()),
                game_speed: Some(1.5.into()),
            })),
        },
    )
    .await;

    for (player_index, throttle) in [(1, 0.25), (1, 0.5), (0, 1.0)] {
        send(
            &mut stream,
            flat::PlayerInput {
                player_index,
                controller_state: flat::ControllerState {
                    throttle,
                    ..flat::ControllerState::default()
                },
            },
        )
        .await;
    }
    let flat::CoreMessage::GamePacket(next) = recv(&mut stream).await else {
        panic!("Expected a game packet after both inputs");
    };
    assert_eq!(next.match_info.frame_num, initial.match_info.frame_num + 1);
    assert_eq!(next.players[0].last_input.throttle, 1.0);
    assert_eq!(next.players[1].last_input.throttle, 0.5);
    assert_eq!(next.players[0].player_id, 108);
    assert_eq!(next.players[1].player_id, 201);
    assert_eq!(
        next.players[0].hitbox.length,
        CarBodyConfig::DOMINUS.hitbox_size().x
    );
    assert_eq!(
        next.players[1].hitbox.length,
        CarBodyConfig::OCTANE.hitbox_size().x
    );
    assert_eq!(next.players[0].boost, 56.25);
    assert_eq!(next.match_info.world_gravity_z, -400.0);
    assert_eq!(next.match_info.game_speed, 1.5);
    let ball = &next.balls[0].physics;
    assert!((ball.location.x - 500.0).abs() < 0.02);
    assert!((ball.rotation.yaw - 0.5).abs() < 0.001);
    assert_eq!(initial.match_info.match_phase, flat::MatchPhase::Kickoff);
    assert_eq!(next.match_info.game_time_remaining, 300.0);

    check_countdown(&mut stream).await;
    check_double_jump(&mut stream).await;
    check_first_touch(&mut stream).await;
    check_kickoff_timeout(&mut stream).await;
    check_max_score(&mut stream).await;
    check_mutators(&mut stream).await;

    send(
        &mut stream,
        flat::StopCommand {
            shutdown_server: true,
        },
    )
    .await;
}

fn car_loadout(index: u32, car_id: u32) -> flat::SetLoadout {
    flat::SetLoadout {
        index,
        loadout: Box::new(flat::PlayerLoadout {
            car_id,
            ..Default::default()
        }),
    }
}

async fn check_countdown(stream: &mut TcpStream) {
    send(
        stream,
        flat::MatchConfiguration {
            game_mode: flat::GameMode::Soccar,
            player_configurations: vec![bot(108, 0, 29)],
            ..flat::MatchConfiguration::default()
        },
    )
    .await;
    assert!(matches!(
        recv(stream).await,
        flat::CoreMessage::FieldInfo(_)
    ));
    send(stream, flat::StartCommand::default()).await;

    let kickoff_frame = 3 * TICK_RATE as u32;
    for frame in 1..=kickoff_frame + 2 {
        let flat::CoreMessage::GamePacket(packet) = recv(stream).await else {
            panic!("Expected a game packet at frame {frame}");
        };
        assert_eq!(packet.match_info.frame_num, frame);
        assert_eq!(packet.match_info.game_time_remaining, 300.0);
        assert_eq!(packet.teams[0].score, 0);
        assert_eq!(packet.teams[1].score, 0);
        if frame < kickoff_frame {
            assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Countdown);
            assert_eq!(packet.players[0].last_input.throttle, 0.0);
        } else {
            assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Kickoff);
        }
        if frame <= kickoff_frame + 1 {
            send(
                stream,
                flat::PlayerInput {
                    player_index: 0,
                    controller_state: flat::ControllerState {
                        throttle: 1.0,
                        ..flat::ControllerState::default()
                    },
                },
            )
            .await;
        }
    }
}

async fn send_input(stream: &mut TcpStream, player_index: u32, throttle: f32) {
    send(
        stream,
        flat::PlayerInput {
            player_index,
            controller_state: flat::ControllerState {
                throttle,
                ..flat::ControllerState::default()
            },
        },
    )
    .await;
}

async fn recv_game_packet(stream: &mut TcpStream) -> flat::GamePacket {
    let flat::CoreMessage::GamePacket(packet) = recv(stream).await else {
        panic!("Expected a game packet");
    };
    *packet
}

async fn start_instant_match(
    stream: &mut TcpStream,
    mutators: Option<Box<flat::MutatorSettings>>,
) -> flat::GamePacket {
    send(
        stream,
        flat::MatchConfiguration {
            game_mode: flat::GameMode::Soccar,
            player_configurations: vec![bot(108, 0, 29)],
            instant_start: true,
            mutators,
            ..flat::MatchConfiguration::default()
        },
    )
    .await;
    assert!(matches!(
        recv(stream).await,
        flat::CoreMessage::FieldInfo(_)
    ));
    send(stream, flat::StartCommand::default()).await;
    recv_game_packet(stream).await
}

async fn check_first_touch(stream: &mut TcpStream) {
    let initial = start_instant_match(stream, None).await;
    assert_eq!(initial.match_info.match_phase, flat::MatchPhase::Kickoff);

    let car = initial.players[0].physics.location;
    send(
        stream,
        flat::DesiredGameState {
            ball_states: vec![flat::DesiredBallState {
                physics: Box::new(flat::DesiredPhysics {
                    location: Some(Box::new(flat::Vector3Partial {
                        x: Some(car.x.into()),
                        y: Some(car.y.into()),
                        z: Some((car.z + 100.0).into()),
                    })),
                    ..flat::DesiredPhysics::default()
                }),
            }],
            ..flat::DesiredGameState::default()
        },
    )
    .await;

    for frame in 2..=KICKOFF_TICKS {
        send_input(stream, 0, 0.0).await;
        let packet = recv_game_packet(stream).await;
        assert_eq!(packet.match_info.frame_num, frame);
        if packet.match_info.match_phase == flat::MatchPhase::Active {
            assert!(frame < KICKOFF_TICKS, "first touch must beat the timeout");
            assert!(packet.players[0].latest_touch.is_some(), "frame {frame}");
            return;
        }
    }
    panic!("First touch did not end the kickoff");
}

async fn check_kickoff_timeout(stream: &mut TcpStream) {
    let initial = start_instant_match(stream, None).await;
    assert_eq!(initial.match_info.frame_num, 1);
    assert_eq!(initial.match_info.match_phase, flat::MatchPhase::Kickoff);

    for frame in 2..=KICKOFF_TICKS {
        send_input(stream, 0, 0.0).await;
        let packet = recv_game_packet(stream).await;
        assert_eq!(packet.match_info.frame_num, frame);
        let expected = if frame < KICKOFF_TICKS {
            flat::MatchPhase::Kickoff
        } else {
            flat::MatchPhase::Active
        };
        assert_eq!(packet.match_info.match_phase, expected, "frame {frame}");
    }
}

async fn score_blue(stream: &mut TcpStream) -> flat::GamePacket {
    send(
        stream,
        flat::DesiredGameState {
            ball_states: vec![flat::DesiredBallState {
                physics: Box::new(flat::DesiredPhysics {
                    location: Some(Box::new(flat::Vector3Partial {
                        x: Some(0.0.into()),
                        y: Some((goal::SOCCAR_GOAL_SCORE_BASE_THRESHOLD_Y + 200.0).into()),
                        z: Some(300.0.into()),
                    })),
                    ..flat::DesiredPhysics::default()
                }),
            }],
            ..flat::DesiredGameState::default()
        },
    )
    .await;

    send_input(stream, 0, 0.0).await;
    recv_game_packet(stream).await
}

async fn check_max_score(stream: &mut TcpStream) {
    for (max_score, limit) in [
        (flat::MaxScoreMutator::OneGoal, 1),
        (flat::MaxScoreMutator::ThreeGoals, 3),
    ] {
        let settings = flat::MutatorSettings {
            max_score,
            ..flat::MutatorSettings::default()
        };
        let initial = start_instant_match(stream, Some(Box::new(settings))).await;
        assert_eq!(initial.match_info.match_phase, flat::MatchPhase::Kickoff);
        for score in 1..=limit {
            let packet = score_blue(stream).await;
            assert_eq!(
                packet.match_info.frame_num,
                initial.match_info.frame_num + score
            );
            assert_eq!(packet.teams[0].score, score);
            assert_eq!(packet.teams[1].score, 0);
            let expected = if score == limit {
                flat::MatchPhase::Ended
            } else {
                flat::MatchPhase::Kickoff
            };
            assert_eq!(packet.match_info.match_phase, expected);
        }

        send_input(stream, 0, 0.0).await;
        assert_no_packet(stream).await;
    }
}

async fn check_mutators(stream: &mut TcpStream) {
    let mutators = flat::MutatorSettings {
        game_speed: flat::GameSpeedMutator::SloMo,
        gravity: flat::GravityMutator::Low,
        ball_size: flat::BallSizeMutator::Large,
        ball_max_speed: flat::BallMaxSpeedMutator::Slow,
        boost_amount: flat::BoostAmountMutator::NoBoost,
        ..flat::MutatorSettings::default()
    };
    let initial = start_instant_match(stream, Some(Box::new(mutators))).await;
    assert_eq!(initial.match_info.world_gravity_z, -325.0);
    assert_eq!(initial.match_info.game_speed, 0.65);
    assert_eq!(initial.players[0].boost, 0.0);
    assert!(
        initial
            .boost_pads
            .iter()
            .all(|pad| !pad.is_active && pad.timer == 0.0)
    );
    let flat::CollisionShape::SphereShape(shape) = &initial.balls[0].shape else {
        panic!("Expected a sphere");
    };
    let stock_radius = rocketsim::consts::ball::get_radius(rocketsim::GameMode::Soccar);
    assert!((shape.diameter - 3.0 * stock_radius).abs() < 0.01);
    let kickoff_height = rocketsim::consts::ball::REST_Z + 0.5 * stock_radius;
    assert!((initial.balls[0].physics.location.z - kickoff_height).abs() < 1.0);

    send(
        stream,
        flat::DesiredGameState {
            ball_states: vec![flat::DesiredBallState {
                physics: Box::new(flat::DesiredPhysics {
                    velocity: Some(Box::new(flat::Vector3Partial {
                        x: Some(4000.0.into()),
                        ..Default::default()
                    })),
                    ..Default::default()
                }),
            }],
            car_states: vec![flat::DesiredCarState {
                boost_amount: Some(100.0.into()),
                ..Default::default()
            }],
            match_info: Some(Box::new(flat::DesiredMatchInfo {
                world_gravity_z: Some((-900.0).into()),
                ..Default::default()
            })),
        },
    )
    .await;
    send_input(stream, 0, 0.0).await;
    let next = recv_game_packet(stream).await;
    assert_eq!(next.match_info.world_gravity_z, -900.0);
    assert!((next.balls[0].physics.velocity.x - 1500.0).abs() < 5.0);
    assert_eq!(next.players[0].boost, 0.0);

    send(
        stream,
        flat::DesiredGameState {
            match_info: Some(Box::new(flat::DesiredMatchInfo {
                world_gravity_z: Some(0.0.into()),
                ..Default::default()
            })),
            ..Default::default()
        },
    )
    .await;
    send_input(stream, 0, 0.0).await;
    assert_eq!(
        recv_game_packet(stream).await.match_info.world_gravity_z,
        -325.0
    );
}

async fn assert_no_packet(stream: &mut TcpStream) {
    tokio::select! {
        _ = recv(stream) => panic!("The ended match must not send another packet"),
        () = sleep(Duration::from_millis(100)) => {}
    }
}

async fn step_jump(stream: &mut TcpStream, jump: bool) -> flat::PlayerInfo {
    send(
        stream,
        flat::PlayerInput {
            player_index: 0,
            controller_state: flat::ControllerState {
                jump,
                ..flat::ControllerState::default()
            },
        },
    )
    .await;
    let flat::CoreMessage::GamePacket(mut packet) = recv(stream).await else {
        panic!("Expected a game packet after jump input");
    };
    packet.players.pop().unwrap()
}

async fn check_double_jump(stream: &mut TcpStream) {
    for _ in 0..jump::MAX_TICKS {
        let player = step_jump(stream, true).await;
        assert_eq!(player.air_state, flat::AirState::Jumping);
        assert_eq!(player.dodge_timeout, -1.0);
    }
    let released = step_jump(stream, false).await;
    assert_eq!(released.air_state, flat::AirState::InAir);
    assert_eq!(released.dodge_timeout, jump::DOUBLEJUMP_MAX_DELAY);
    let airborne = step_jump(stream, false).await;
    assert_eq!(
        airborne.dodge_timeout,
        jump::DOUBLEJUMP_MAX_DELAY - TICK_TIME
    );

    for age in 0..13 {
        let player = step_jump(stream, age == 0).await;
        assert_eq!(player.air_state, flat::AirState::DoubleJumping, "age {age}");
        assert!(player.has_double_jumped);
        assert_eq!(player.dodge_timeout, -1.0);
    }
    let player = step_jump(stream, false).await;
    assert_eq!(player.air_state, flat::AirState::InAir);
    assert!(player.has_double_jumped);
}

#[tokio::test]
#[ignore = "requires Soccar collision meshes"]
async fn soccar_lockstep_over_tcp() {
    run_mode_match("Soccar", play_match).await;
}

/// Hoops scoring uses `y.abs() * 0.9 - 2770` as the vertical offset from the
/// hoop center. These values match RocketSim's hoop check.
const HOOPS_GOAL_SCALE_Y: f32 = 0.9;
const HOOPS_GOAL_OFFSET_Y: f32 = 2770.0;

fn collision_meshes_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../collision_meshes")
}

fn has_collision_meshes(folder: &str) -> bool {
    std::fs::read_dir(collision_meshes_dir().join(folder)).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| entry.path().extension().is_some_and(|ext| ext == "cmf"))
    })
}

fn spawn_backend(port: u16) -> Backend {
    Backend(
        Command::new(env!("CARGO_BIN_EXE_rlbot_sim"))
            .args(["--headless", "--lockstep", "--rlbot-port"])
            .arg(port.to_string())
            .arg("--meshes")
            .arg(collision_meshes_dir())
            .spawn()
            .unwrap(),
    )
}

async fn run_mode_match<F, Fut>(label: &str, exchange: F)
where
    F: FnOnce(TcpStream) -> Fut,
    Fut: Future<Output = ()>,
{
    let listener = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap();
    let mut backend = spawn_backend(listener.local_addr().unwrap().port());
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
        _ = sleep(Duration::from_secs(15)) => panic!("{label} smoke test timed out"),
    }
}

async fn start_mode(
    stream: &mut TcpStream,
    game_mode: flat::GameMode,
    instant_start: bool,
) -> (flat::FieldInfo, flat::GamePacket) {
    send(
        stream,
        flat::MatchConfiguration {
            game_mode,
            player_configurations: vec![bot(108, 0, 29)],
            instant_start,
            enable_state_setting: true,
            ..flat::MatchConfiguration::default()
        },
    )
    .await;
    let flat::CoreMessage::FieldInfo(field) = recv(stream).await else {
        panic!("Expected field info for {game_mode:?}");
    };
    send(stream, flat::StartCommand::default()).await;
    (*field, recv_game_packet(stream).await)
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

async fn score_ball(stream: &mut TcpStream, x: f32, y: f32, z: f32) -> flat::GamePacket {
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
    send_input(stream, 0, 0.0).await;
    recv_game_packet(stream).await
}

async fn play_snowday(mut stream: TcpStream) {
    let (field, initial) = start_mode(&mut stream, flat::GameMode::Snowday, true).await;

    assert_eq!(field.goals.len(), 2);
    for (index, goal_info) in field.goals.iter().enumerate() {
        assert_eq!(goal_info.team_num, index as i32);
        assert_eq!(goal_info.width, 2.0 * goal::SOCCAR_GOAL_HALF_WIDTH);
        assert_eq!(goal_info.height, goal::SOCCAR_GOAL_HEIGHT);
    }
    assert!(field.tiles.is_empty());
    assert_eq!(
        field.boost_pads.len(),
        boost_pads::get_locations(GameMode::Snowday, false).len()
            + boost_pads::get_locations(GameMode::Snowday, true).len()
    );

    assert_eq!(initial.balls.len(), 1);
    let (diameter, height) = cylinder_dimensions(&initial.balls[0]);
    assert_eq!(diameter, 2.0 * snowday::PUCK_RADIUS);
    assert_eq!(height, snowday::PUCK_HEIGHT);
    assert_eq!(initial.balls[0].charge_level, -1);
    assert_eq!(initial.boost_pads.len(), field.boost_pads.len());
    assert!(
        initial
            .boost_pads
            .iter()
            .all(|pad| pad.is_active && pad.timer == 0.0)
    );
    assert_eq!(initial.match_info.match_phase, flat::MatchPhase::Kickoff);

    let score_y = goal::SOCCAR_GOAL_SCORE_BASE_THRESHOLD_Y + snowday::PUCK_RADIUS + 200.0;
    let packet = score_ball(&mut stream, 0.0, score_y, 300.0).await;
    assert_eq!(packet.teams[0].score, 1);
    assert_eq!(packet.teams[1].score, 0);
    assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Kickoff);

    let packet = score_ball(&mut stream, 0.0, -score_y, 300.0).await;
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

async fn play_hoops(mut stream: TcpStream) {
    let (field, initial) = start_mode(&mut stream, flat::GameMode::Hoops, true).await;

    assert_eq!(field.goals.len(), 2);
    assert!(field.goals.iter().all(|goal_info| goal_info.team_num < 2));
    assert!(field.tiles.is_empty());
    assert_eq!(
        field.boost_pads.len(),
        boost_pads::get_locations(GameMode::Hoops, false).len()
            + boost_pads::get_locations(GameMode::Hoops, true).len()
    );

    assert_eq!(initial.balls.len(), 1);
    let radius = ball::get_radius(GameMode::Hoops);
    assert_eq!(sphere_diameter(&initial.balls[0]), 2.0 * radius);
    assert_eq!(initial.balls[0].charge_level, -1);
    assert_eq!(initial.boost_pads.len(), field.boost_pads.len());
    assert!(
        initial
            .boost_pads
            .iter()
            .all(|pad| pad.is_active && pad.timer == 0.0)
    );
    assert_eq!(initial.match_info.match_phase, flat::MatchPhase::Kickoff);

    let goal_y = HOOPS_GOAL_OFFSET_Y / HOOPS_GOAL_SCALE_Y;
    let goal_z = goal::HOOPS_GOAL_SCORE_THRESHOLD_Z - 70.0;
    let packet = score_ball(&mut stream, 0.0, goal_y, goal_z).await;
    assert_eq!(packet.teams[0].score, 1);
    assert_eq!(packet.teams[1].score, 0);
    assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Kickoff);

    let packet = score_ball(&mut stream, 0.0, -goal_y, goal_z).await;
    assert_eq!(packet.teams[0].score, 1);
    assert_eq!(packet.teams[1].score, 1);
    assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Kickoff);

    let (_, mut packet) = start_mode(&mut stream, flat::GameMode::Hoops, false).await;
    while packet.match_info.match_phase == flat::MatchPhase::Countdown {
        assert!(
            packet.balls[0].physics.location.z < 110.0,
            "The ball launched during countdown"
        );
        send_input(&mut stream, 0, 0.0).await;
        packet = recv_game_packet(&mut stream).await;
    }
    assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Kickoff);
    assert_eq!(packet.match_info.frame_num, 3 * TICK_RATE as u32);
    check_jump_ball(&mut stream).await;

    send(
        &mut stream,
        flat::StopCommand {
            shutdown_server: true,
        },
    )
    .await;
}

async fn check_jump_ball(stream: &mut TcpStream) {
    for _ in 0..40 {
        send_input(stream, 0, 0.0).await;
        let packet = recv_game_packet(stream).await;
        assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Kickoff);
        if packet.balls[0].physics.velocity.z > 900.0 {
            return;
        }
    }
    panic!("The ball did not launch after kickoff");
}

async fn play_dropshot(mut stream: TcpStream) {
    let (field, initial) = start_mode(&mut stream, flat::GameMode::Dropshot, true).await;

    let per_team = dropshot::NUM_TILES_PER_TEAM;
    assert!(field.goals.is_empty());
    assert!(field.boost_pads.is_empty());
    assert_eq!(field.tiles.len(), 2 * per_team);
    assert_eq!(
        field.tiles.iter().filter(|tile| tile.team == 0).count(),
        per_team
    );
    assert_eq!(
        field.tiles.iter().filter(|tile| tile.team == 1).count(),
        per_team
    );
    for tile in &field.tiles {
        assert!(tile.location.z.abs() < 0.01);
        match tile.team {
            0 => assert!(
                tile.location.y <= 0.01,
                "Blue tile must be on the blue half"
            ),
            1 => assert!(
                tile.location.y >= -0.01,
                "Orange tile must be on the orange half"
            ),
            other => panic!("Unexpected tile team {other}"),
        }
    }
    // Both teams use the same layout, mirrored through the arena center.
    for tile in field.tiles.iter().filter(|tile| tile.team == 0) {
        assert!(
            field.tiles.iter().any(|other| {
                other.team == 1
                    && (other.location.x + tile.location.x).abs() < 0.01
                    && (other.location.y + tile.location.y).abs() < 0.01
            }),
            "Missing mirrored tile for ({}, {})",
            tile.location.x,
            tile.location.y
        );
    }

    assert_eq!(initial.balls.len(), 1);
    let radius = ball::get_radius(GameMode::Dropshot);
    assert_eq!(sphere_diameter(&initial.balls[0]), 2.0 * radius);
    assert_eq!(initial.balls[0].charge_level, 0);
    assert!(initial.boost_pads.is_empty());
    assert_eq!(initial.tiles.len(), 2 * per_team);
    assert!(
        initial
            .tiles
            .iter()
            .all(|level| *level == flat::TileDamageLevel::Start)
    );
    assert_eq!(initial.match_info.match_phase, flat::MatchPhase::Kickoff);

    check_jump_ball(&mut stream).await;
    let below_floor = -2.0 * radius;
    let packet = score_ball(&mut stream, 0.0, 2000.0, below_floor).await;
    assert_eq!(packet.teams[0].score, 1);
    assert_eq!(packet.teams[1].score, 0);

    let packet = score_ball(&mut stream, 0.0, -2000.0, below_floor).await;
    assert_eq!(packet.teams[0].score, 1);
    assert_eq!(packet.teams[1].score, 1);

    send(
        &mut stream,
        flat::StopCommand {
            shutdown_server: true,
        },
    )
    .await;
}

#[tokio::test]
#[ignore = "requires Soccar collision meshes"]
async fn snowday_lockstep_over_tcp() {
    if !has_collision_meshes("soccar") {
        eprintln!("Skipping Snowday test: collision_meshes/soccar/*.cmf is missing");
        return;
    }
    run_mode_match("Snowday", play_snowday).await;
}

#[tokio::test]
#[ignore = "requires Hoops collision meshes"]
async fn hoops_lockstep_over_tcp() {
    if !has_collision_meshes("hoops") {
        eprintln!("Skipping Hoops test: collision_meshes/hoops/*.cmf is missing");
        return;
    }
    run_mode_match("Hoops", play_hoops).await;
}

#[tokio::test]
#[ignore = "requires Dropshot collision meshes"]
async fn dropshot_lockstep_over_tcp() {
    if !has_collision_meshes("dropshot") {
        eprintln!("Skipping Dropshot test: collision_meshes/dropshot/*.cmf is missing");
        return;
    }
    run_mode_match("Dropshot", play_dropshot).await;
}
