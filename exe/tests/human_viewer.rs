//! RLBot Human input through a loopback viewer.
//!
//! The backend attaches to a `ViewerListener` with `--viewer-addr`. The tests
//! use the real RLBot TCP protocol and the real viewer socket protocol. They
//! check input ownership, lockstep readiness, the viewer camera and spectate
//! lock, and the human 1x speed cap.
//!
//! Run them with:
//!
//! ```sh
//! cargo test --locked -p rlbot_sim --test human_viewer
//! ```
//!
//! The backend uses the embedded collision meshes. Set
//! `RLBOTSIM_TEST_MESHES` to use another mesh folder instead.

use std::{
    net::{Ipv6Addr, SocketAddr},
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use rlbot_flat::{
    flat,
    planus::{Builder, ReadAsRoot},
};
use rocketsim::CarControls;
use rocketsim_vis::{
    proto::{ControlMsg, CustomActionDef, ViewerCamera, ViewerOptions},
    transport::viewer::{ConnStatus, ViewerListener, ViewerSnapshot},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_hrtime::sleep;

const FASTER_ACTION: &str = "rlbotsim.faster";
const MAX_ACTION: &str = "rlbotsim.max_speed";
const FOLLOW_HUMAN_ACTION: &str = "rlbotsim.follow_human";
const WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const TEST_TIMEOUT: Duration = Duration::from_secs(20);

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

fn human(player_id: i32, team: u32) -> flat::PlayerConfiguration {
    flat::PlayerConfiguration {
        player_id,
        team,
        variety: flat::PlayerClass::Human(Box::default()),
    }
}

fn driving(throttle: f32) -> CarControls {
    CarControls {
        throttle,
        ..CarControls::default()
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

async fn step_with_bot(stream: &mut TcpStream, bot_index: u32) -> flat::GamePacket {
    send_input(stream, bot_index, 0.0).await;
    recv_game_packet(stream).await
}

async fn send_game_speed(stream: &mut TcpStream, speed: f32) {
    send(
        stream,
        flat::DesiredGameState {
            match_info: Some(Box::new(flat::DesiredMatchInfo {
                game_speed: Some(speed.into()),
                ..flat::DesiredMatchInfo::default()
            })),
            ..flat::DesiredGameState::default()
        },
    )
    .await;
}

async fn assert_no_packet(stream: &mut TcpStream) {
    tokio::select! {
        _ = recv(stream) => panic!("The human input alone must not advance the match"),
        () = sleep(Duration::from_millis(100)) => {}
    }
}

/// Returns the explicit mesh directory from `RLBOTSIM_TEST_MESHES`.
/// Tests use the embedded meshes when the variable is unset.
fn mesh_override() -> Option<PathBuf> {
    std::env::var_os("RLBOTSIM_TEST_MESHES").map(PathBuf::from)
}

fn spawn_backend(rlbot_port: u16, args: &[&str]) -> Backend {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rlbot_sim"));
    command
        .args(args)
        .arg("--rlbot-port")
        .arg(rlbot_port.to_string());
    if let Some(meshes) = mesh_override() {
        command.arg("--meshes").arg(meshes);
    }
    Backend(command.spawn().unwrap())
}

fn spawn_viewer_backend(rlbot_port: u16, viewer_addr: SocketAddr) -> Backend {
    let addr = viewer_addr.to_string();
    spawn_backend(rlbot_port, &["--lockstep", "--viewer-addr", &addr])
}

fn spawn_headless_backend(rlbot_port: u16) -> Backend {
    spawn_backend(rlbot_port, &["--headless", "--lockstep"])
}

async fn start_match(
    stream: &mut TcpStream,
    viewer: &ViewerListener,
    config: flat::MatchConfiguration,
    label: &str,
) -> (u64, flat::GamePacket) {
    // The backend recreates the arena and its viewer attachment for each
    // match. Keep the connection generation so the waits below ignore the
    // previous match.
    let previous_generation = viewer.snapshot().generation;
    send(stream, config).await;
    let flat::CoreMessage::FieldInfo(_) = recv(stream).await else {
        panic!("{label}: expected field info");
    };
    send(stream, flat::StartCommand::default()).await;
    (previous_generation, recv_game_packet(stream).await)
}

async fn wait_for<T>(
    viewer: &ViewerListener,
    label: &str,
    mut check: impl FnMut(&ViewerSnapshot) -> Option<T>,
) -> T {
    let deadline = Instant::now() + WAIT_TIMEOUT;
    loop {
        if let Some(value) = check(&viewer.snapshot()) {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {label}");
        sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_for_human_options(
    viewer: &ViewerListener,
    previous_generation: u64,
    human_index: u32,
    label: &str,
) -> ViewerOptions {
    wait_for(viewer, label, |snapshot| {
        (snapshot.generation > previous_generation
            && matches!(snapshot.status, ConnStatus::Connected { .. })
            && !snapshot.viewer_options.spectate_only
            && snapshot.viewer_options.camera == Some(ViewerCamera::Follow(human_index)))
        .then_some(snapshot.viewer_options)
    })
    .await
}

async fn wait_for_spectate_lock(viewer: &ViewerListener, previous_generation: u64, label: &str) {
    wait_for(viewer, label, |snapshot| {
        (snapshot.generation > previous_generation
            && matches!(snapshot.status, ConnStatus::Connected { .. })
            && snapshot.viewer_options.spectate_only)
            .then_some(())
    })
    .await;
}

async fn wait_for_actions(
    viewer: &ViewerListener,
    previous_generation: u64,
    label: &str,
    predicate: impl Fn(&[CustomActionDef]) -> bool,
) -> Vec<CustomActionDef> {
    wait_for(viewer, label, |snapshot| {
        let actions = &snapshot.custom_actions.actions;
        (snapshot.generation > previous_generation
            && matches!(snapshot.status, ConnStatus::Connected { .. })
            && !actions.is_empty()
            && predicate(actions))
        .then(|| actions.clone())
    })
    .await
}

fn action_index(actions: &[CustomActionDef], name: &str) -> usize {
    actions
        .iter()
        .position(|action| action.name == name)
        .unwrap_or_else(|| panic!("Missing custom action {name}"))
}

fn has_action(actions: &[CustomActionDef], name: &str) -> bool {
    actions.iter().any(|action| action.name == name)
}

/// Send viewer controls and wait until the backend applies them to `car_index`.
/// A reconnect can drop one control message, so retry a few times.
async fn apply_viewer_controls(
    viewer: &ViewerListener,
    stream: &mut TcpStream,
    car_index: u32,
    bot_index: u32,
    throttle: f32,
    seq: u64,
) -> flat::GamePacket {
    for attempt in 0..5 {
        let controls = ControlMsg::new(car_index, driving(throttle), 0, seq + attempt);
        if !viewer.send_controls(controls) {
            sleep(Duration::from_millis(50)).await;
            continue;
        }
        sleep(Duration::from_millis(30)).await;
        let packet = step_with_bot(stream, bot_index).await;
        if packet.players[car_index as usize].last_input.throttle == throttle {
            return packet;
        }
    }
    panic!("The backend did not apply the viewer controls to car {car_index}");
}

async fn press_action_and_step(
    viewer: &ViewerListener,
    stream: &mut TcpStream,
    human_index: u32,
    bot_index: u32,
    action: usize,
    seq: u64,
) -> flat::GamePacket {
    assert!(viewer.queue_custom_press(action), "viewer is not connected");
    assert!(
        viewer.send_controls(ControlMsg::new(human_index, CarControls::default(), 0, seq)),
        "viewer is not connected"
    );
    sleep(Duration::from_millis(50)).await;
    step_with_bot(stream, bot_index).await
}

async fn wait_backend_exit(backend: &mut Backend) {
    let deadline = Instant::now() + WAIT_TIMEOUT;
    loop {
        if let Some(status) = backend.0.try_wait().unwrap() {
            assert!(status.success(), "backend exited with {status}");
            return;
        }
        assert!(Instant::now() < deadline, "backend did not exit");
        sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn human_viewer_over_tcp() {
    tokio::select! {
        () = run_human_viewer() => {}
        () = sleep(TEST_TIMEOUT) => panic!("human viewer test timed out"),
    }
}

async fn run_human_viewer() {
    const BOT: u32 = 0;
    const HUMAN: u32 = 1;

    let core = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap();
    let port = core.local_addr().unwrap().port();
    let viewer = ViewerListener::try_bind("127.0.0.1:0").unwrap();
    let mut backend = spawn_viewer_backend(port, viewer.local_addr());
    let (mut stream, _) = core.accept().await.unwrap();
    stream.set_nodelay(true).unwrap();

    // A bot-only match must lock the viewer and offer the uncapped speed.
    let (previous, initial) = start_match(
        &mut stream,
        &viewer,
        flat::MatchConfiguration {
            game_mode: flat::GameMode::Soccar,
            player_configurations: vec![bot(201, 0, 29)],
            instant_start: true,
            ..flat::MatchConfiguration::default()
        },
        "bot-only match",
    )
    .await;
    assert_eq!(initial.match_info.match_phase, flat::MatchPhase::Kickoff);
    wait_for_spectate_lock(&viewer, previous, "bot-only spectate lock").await;
    let bot_actions = wait_for_actions(&viewer, previous, "bot-only actions", |actions| {
        has_action(actions, MAX_ACTION)
    })
    .await;
    assert!(has_action(&bot_actions, MAX_ACTION));

    // Add a human. The viewer must unlock driving and follow the human.
    let (previous, initial) = start_match(
        &mut stream,
        &viewer,
        flat::MatchConfiguration {
            game_mode: flat::GameMode::Soccar,
            player_configurations: vec![bot(201, 0, 29), human(108, 1)],
            instant_start: true,
            enable_state_setting: true,
            ..flat::MatchConfiguration::default()
        },
        "human match",
    )
    .await;
    assert_eq!(initial.players.len(), 2);
    let human_player = &initial.players[HUMAN as usize];
    assert_eq!(human_player.player_id, 108);
    assert_eq!(human_player.team, 1);
    assert!(!human_player.is_bot);
    let options = wait_for_human_options(&viewer, previous, HUMAN, "human viewer options").await;
    assert!(options.camera_revision >= 1);
    let actions = wait_for_actions(&viewer, previous, "human actions", |actions| {
        !has_action(actions, MAX_ACTION)
    })
    .await;
    assert!(
        !has_action(&actions, MAX_ACTION),
        "a human match must not offer the uncapped speed"
    );
    let faster = action_index(&actions, FASTER_ACTION);
    let follow = action_index(&actions, FOLLOW_HUMAN_ACTION);
    assert!(viewer.queue_custom_press(follow));
    assert!(viewer.send_controls(ControlMsg::new(HUMAN, CarControls::DEFAULT, 0, 0)));
    wait_for(&viewer, "follow-my-car camera request", |snapshot| {
        let current = snapshot.viewer_options;
        (current.camera_revision > options.camera_revision
            && current.camera == Some(ViewerCamera::Follow(HUMAN)))
        .then_some(())
    })
    .await;

    // The viewer drives the human. It never drives a custom bot.
    let packet = apply_viewer_controls(&viewer, &mut stream, HUMAN, BOT, 1.0, 1).await;
    assert_eq!(packet.players[BOT as usize].last_input.throttle, 0.0);

    // A Core input for the human is ignored while viewer input is fresh.
    send_input(&mut stream, HUMAN, -1.0).await;
    sleep(Duration::from_millis(20)).await;
    let packet = step_with_bot(&mut stream, BOT).await;
    assert_eq!(packet.players[HUMAN as usize].last_input.throttle, 1.0);

    // Controls that target another car leave the human neutral.
    assert!(viewer.send_controls(ControlMsg::new(BOT, driving(1.0), 0, 2)));
    sleep(Duration::from_millis(30)).await;
    let packet = step_with_bot(&mut stream, BOT).await;
    assert_eq!(packet.players[HUMAN as usize].last_input.throttle, 0.0);
    assert_eq!(packet.players[BOT as usize].last_input.throttle, 0.0);

    // Stale viewer controls are neutral, and a Core human input is ignored.
    sleep(Duration::from_millis(300)).await;
    send_input(&mut stream, HUMAN, -1.0).await;
    sleep(Duration::from_millis(20)).await;
    let packet = step_with_bot(&mut stream, BOT).await;
    assert_eq!(packet.players[HUMAN as usize].last_input.throttle, 0.0);

    // Lockstep waits for custom bots only. A human Core input alone must not
    // advance the match.
    send_input(&mut stream, HUMAN, 1.0).await;
    assert_no_packet(&mut stream).await;

    // A human match caps the game speed at 1x, even when Core asks for more.
    send_game_speed(&mut stream, 2.0).await;
    let packet = step_with_bot(&mut stream, BOT).await;
    assert_eq!(packet.match_info.game_speed, 1.0);

    // A speed below the cap is still allowed. Faster cannot pass the cap.
    send_game_speed(&mut stream, 0.5).await;
    let packet = step_with_bot(&mut stream, BOT).await;
    assert_eq!(packet.match_info.game_speed, 0.5);
    let packet = press_action_and_step(&viewer, &mut stream, HUMAN, BOT, faster, 20).await;
    assert_eq!(packet.match_info.game_speed, 1.0);
    let packet = press_action_and_step(&viewer, &mut stream, HUMAN, BOT, faster, 21).await;
    assert_eq!(packet.match_info.game_speed, 1.0);

    // The countdown forces neutral controls, even with fresh viewer input.
    let (previous, initial) = start_match(
        &mut stream,
        &viewer,
        flat::MatchConfiguration {
            game_mode: flat::GameMode::Soccar,
            player_configurations: vec![bot(201, 0, 29), human(108, 1)],
            instant_start: false,
            ..flat::MatchConfiguration::default()
        },
        "countdown match",
    )
    .await;
    assert_eq!(initial.match_info.match_phase, flat::MatchPhase::Countdown);
    wait_for_human_options(&viewer, previous, HUMAN, "countdown viewer options").await;
    assert!(viewer.send_controls(ControlMsg::new(HUMAN, driving(1.0), 0, 30)));
    sleep(Duration::from_millis(30)).await;
    for frame in 0..5 {
        let packet = step_with_bot(&mut stream, BOT).await;
        assert_eq!(
            packet.match_info.match_phase,
            flat::MatchPhase::Countdown,
            "frame {frame}"
        );
        assert_eq!(
            packet.players[HUMAN as usize].last_input.throttle, 0.0,
            "countdown frame {frame}"
        );
    }

    // Remove the human in the same backend. The viewer locks again and the
    // uncapped speed returns.
    let (previous, initial) = start_match(
        &mut stream,
        &viewer,
        flat::MatchConfiguration {
            game_mode: flat::GameMode::Soccar,
            player_configurations: vec![bot(201, 0, 29)],
            instant_start: true,
            ..flat::MatchConfiguration::default()
        },
        "final bot-only match",
    )
    .await;
    assert_eq!(initial.players.len(), 1);
    wait_for_spectate_lock(&viewer, previous, "final bot-only spectate lock").await;
    let final_actions = wait_for_actions(&viewer, previous, "final bot-only actions", |actions| {
        has_action(actions, MAX_ACTION)
    })
    .await;
    assert!(has_action(&final_actions, MAX_ACTION));

    // Without a human, viewer controls must not drive a custom bot.
    assert!(viewer.send_controls(ControlMsg::new(BOT, driving(1.0), 0, 40)));
    sleep(Duration::from_millis(30)).await;
    let packet = step_with_bot(&mut stream, BOT).await;
    assert_eq!(
        packet.players[BOT as usize].last_input.throttle, 0.0,
        "viewer controls must not drive a bot"
    );

    send(
        &mut stream,
        flat::StopCommand {
            shutdown_server: true,
        },
    )
    .await;
    wait_backend_exit(&mut backend).await;
}

#[tokio::test]
async fn human_only_lockstep_runs_at_one_x_without_a_viewer() {
    tokio::select! {
        () = run_human_only_pace() => {}
        () = sleep(TEST_TIMEOUT) => panic!("human-only pace test timed out"),
    }
}

async fn run_human_only_pace() {
    let core = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap();
    let port = core.local_addr().unwrap().port();
    let mut backend = spawn_headless_backend(port);
    let (mut stream, _) = core.accept().await.unwrap();
    stream.set_nodelay(true).unwrap();

    send(
        &mut stream,
        flat::MatchConfiguration {
            game_mode: flat::GameMode::Soccar,
            player_configurations: vec![human(108, 0)],
            instant_start: true,
            ..flat::MatchConfiguration::default()
        },
    )
    .await;
    assert!(matches!(
        recv(&mut stream).await,
        flat::CoreMessage::FieldInfo(_)
    ));
    send(&mut stream, flat::StartCommand::default()).await;
    let initial = recv_game_packet(&mut stream).await;
    assert_eq!(initial.match_info.game_speed, 1.0);

    // The human needs no Core input. The match must advance, but not faster
    // than 1x.
    let started = Instant::now();
    for _ in 0..40 {
        let packet = recv_game_packet(&mut stream).await;
        assert_eq!(packet.match_info.game_speed, 1.0);
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(200),
        "human-only lockstep must not run faster than 1x: {elapsed:?}"
    );

    send(
        &mut stream,
        flat::StopCommand {
            shutdown_server: true,
        },
    )
    .await;
    wait_backend_exit(&mut backend).await;
}

/// `--viewer-addr` attaches to an existing viewer. It must not combine with
/// `--headless`, which promises no rendering.
#[test]
fn viewer_addr_rejects_headless() {
    let core = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = core.local_addr().unwrap().port();
    let mut child = Command::new(env!("CARGO_BIN_EXE_rlbot_sim"))
        .args([
            "--headless",
            "--lockstep",
            "--viewer-addr",
            "127.0.0.1:1",
            "--rlbot-port",
        ])
        .arg(port.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(!status.success(), "--headless must reject --viewer-addr");
            let output = child.wait_with_output().unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains("headless"),
                "unexpected conflict error: {stderr}"
            );
            return;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the backend accepted --headless with --viewer-addr");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
