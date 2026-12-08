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
    consts::{TICK_RATE, TICK_TIME, car::jump},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_hrtime::sleep;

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
        _ = sleep(Duration::from_secs(5)) => panic!("Soccar smoke test timed out"),
    }
}
