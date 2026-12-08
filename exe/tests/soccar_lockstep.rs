use std::{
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
    CarBodyConfig,
    consts::{TICK_RATE, TICK_TIME, car::jump, goal},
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

async fn play_match(listener: TcpListener) {
    let (mut stream, _) = listener.accept().await.unwrap();
    stream.set_nodelay(true).unwrap();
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
    let meshes = Path::new(env!("CARGO_MANIFEST_DIR")).join("../collision_meshes");
    let listener = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap();
    let mut backend = Backend(
        Command::new(env!("CARGO_BIN_EXE_rlbot_sim"))
            .args(["--headless", "--lockstep", "--rlbot-port"])
            .arg(listener.local_addr().unwrap().port().to_string())
            .arg("--meshes")
            .arg(meshes)
            .spawn()
            .unwrap(),
    );
    let exchange = async {
        play_match(listener).await;
        loop {
            if let Some(status) = backend.0.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        () = exchange => {},
        _ = sleep(Duration::from_secs(10)) => panic!("Soccar smoke test timed out"),
    }
}
