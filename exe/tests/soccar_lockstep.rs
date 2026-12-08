use std::{
    net::Ipv6Addr,
    path::Path,
    process::{Child, Command},
    time::Duration,
};

use async_timer::new_timer;
use rlbot_flat::{
    flat,
    planus::{Builder, ReadAsRoot},
};
use rocketsim::CarBodyConfig;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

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

    send(&mut stream, flat::StartCommand::default()).await;
    let flat::CoreMessage::GamePacket(initial) = recv(&mut stream).await else {
        panic!("Expected the initial game packet");
    };
    assert_eq!(initial.boost_pads.len(), field.boost_pads.len());
    assert_eq!(initial.players[0].player_id, 108);
    assert_eq!(initial.players[1].player_id, 201);
    assert_eq!(
        initial.players[0].hitbox.length,
        CarBodyConfig::DOMINUS.hitbox_size().x
    );
    assert_eq!(
        initial.players[1].hitbox.length,
        CarBodyConfig::OCTANE.hitbox_size().x
    );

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
            new_timer(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        () = exchange => {},
        _ = new_timer(Duration::from_secs(5)) => panic!("Soccar smoke test timed out"),
    }
}
