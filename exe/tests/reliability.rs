//! Reliability regressions over the real RLBot TCP protocol.
//!
//! The tests start the `rlbot_sim` binary in headless lockstep mode. They cover
//! rejected match configurations, zero-bot progression, the bot input gate,
//! stall reporting, seeded kickoff replay, and disconnect handling.
//!
//! Run them with:
//!
//! ```sh
//! cargo test --locked -p rlbot_sim --test reliability
//! ```
//!
//! The backend uses the embedded collision meshes. Set `RLBOTSIM_TEST_MESHES`
//! to use another mesh folder.

use std::{
    future::Future,
    io::{BufRead, BufReader},
    net::Ipv6Addr,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use rlbot_flat::{
    flat,
    planus::{
        self, Builder, ReadAsRoot, SliceWithStartOffset, TableRead, TableReadUnion,
        errors::ErrorKind,
    },
};
use rocketsim::{
    GameMode,
    consts::{ball, goal},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_hrtime::sleep;

/// The `CoreMessage` union tag for the simulator-only `MatchRejected` message.
const MATCH_REJECTED_TAG: u8 = 11;

/// Number of goals in one seeded kickoff replay.
const SEEDED_GOALS: usize = 5;

/// A short wait that proves the backend did not send a packet.
const QUIET_WAIT: Duration = Duration::from_millis(150);

/// Timeout for one seeded replay. A replay starts two configs in one process.
const SEED_TIMEOUT: Duration = Duration::from_secs(60);

/// Timeout for the other exchanges.
const TEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Timeout for one stall report. The first notice is due after two seconds.
const STALL_REPORT_TIMEOUT: Duration = Duration::from_secs(8);

/// The first notice is due after two seconds. A slow host can delay it.
const STALL_NOTICE_MIN_SECONDS: f64 = 1.9;

/// A reset notice must stay below the ~7 s total of an unreset wait.
const STALL_NOTICE_MAX_SECONDS: f64 = 6.0;

type Position = [f32; 3];
type KickoffSequence = Vec<Vec<Position>>;

struct Backend(Child);

impl Drop for Backend {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Returns the explicit mesh directory from `RLBOTSIM_TEST_MESHES`.
/// Tests use the embedded meshes when the variable is unset.
fn mesh_override() -> Option<PathBuf> {
    std::env::var_os("RLBOTSIM_TEST_MESHES").map(PathBuf::from)
}

fn backend_command(port: u16, extra: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rlbot_sim"));
    command
        .args(["--headless", "--lockstep", "--rlbot-port"])
        .arg(port.to_string())
        .args(extra);
    if let Some(meshes) = mesh_override() {
        command.arg("--meshes").arg(meshes);
    }
    command
}

fn spawn_backend(port: u16, extra: &[&str]) -> Backend {
    Backend(backend_command(port, extra).spawn().unwrap())
}

/// Spawn a backend and read its stderr lines into a channel.
fn spawn_backend_captured(port: u16, extra: &[&str]) -> (Backend, mpsc::Receiver<String>) {
    let mut command = backend_command(port, extra);
    command.stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let stderr = child.stderr.take().expect("captured backend stderr");
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                return;
            }
        }
    });
    (Backend(child), receiver)
}

/// Run one exchange with a fresh backend. The backend must exit with success.
/// `spawn` receives the port and returns the backend and exchange context.
async fn run_exchange<T, C, S, F, Fut>(label: &str, timeout: Duration, spawn: S, exchange: F) -> T
where
    S: FnOnce(u16) -> (Backend, C),
    F: FnOnce(TcpStream, C) -> Fut,
    Fut: Future<Output = T>,
{
    let listener = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (mut backend, context) = spawn(port);
    let run = async {
        let (stream, _) = listener.accept().await.unwrap();
        stream.set_nodelay(true).unwrap();
        let output = exchange(stream, context).await;
        loop {
            if let Some(status) = backend.0.try_wait().unwrap() {
                assert!(status.success(), "{label} backend exited with {status}");
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        output
    };
    tokio::select! {
        output = run => output,
        () = sleep(timeout) => panic!("{label} timed out after {timeout:?}"),
    }
}

/// Run one exchange with a fresh backend.
async fn run_backend<T, F, Fut>(label: &str, timeout: Duration, extra: &[&str], exchange: F) -> T
where
    F: FnOnce(TcpStream) -> Fut,
    Fut: Future<Output = T>,
{
    run_exchange(
        label,
        timeout,
        |port| (spawn_backend(port, extra), ()),
        |stream, ()| exchange(stream),
    )
    .await
}

/// Run one exchange with a fresh backend and pass its captured stderr.
async fn run_captured_backend<T, F, Fut>(
    label: &str,
    timeout: Duration,
    extra: &[&str],
    exchange: F,
) -> T
where
    F: FnOnce(TcpStream, mpsc::Receiver<String>) -> Fut,
    Fut: Future<Output = T>,
{
    run_exchange(
        label,
        timeout,
        |port| spawn_backend_captured(port, extra),
        exchange,
    )
    .await
}

/// Wait on a blocking thread for the next stall report line.
async fn wait_for_stall_report(
    receiver: mpsc::Receiver<String>,
    label: &str,
) -> (String, mpsc::Receiver<String>) {
    let outcome = tokio::task::spawn_blocking(move || {
        let deadline = Instant::now() + STALL_REPORT_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("timed out waiting for the stall report");
            }
            match receiver.recv_timeout(remaining) {
                Ok(line) if line.starts_with("Waiting for bot input") => {
                    return Ok((line, receiver));
                }
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err("timed out waiting for the stall report");
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("stderr closed before the stall report");
                }
            }
        }
    })
    .await
    .unwrap();
    outcome.unwrap_or_else(|reason| panic!("{label}: {reason}"))
}

/// Read the wait time in seconds from a stall report line.
fn report_seconds(line: &str) -> f64 {
    line.strip_prefix("Waiting for bot input for ")
        .and_then(|rest| rest.split(" s.").next())
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| panic!("cannot read the wait time from: {line}"))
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

async fn recv_raw_payload(stream: &mut TcpStream) -> Vec<u8> {
    let len = stream.read_u16().await.unwrap();
    let mut payload = vec![0; usize::from(len)];
    stream.read_exact(&mut payload).await.unwrap();
    payload
}

async fn recv(stream: &mut TcpStream) -> flat::CoreMessage {
    let payload = recv_raw_payload(stream).await;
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

/// Read the private `MatchRejected` union. The tag is the message discriminator.
struct Rejected<'a> {
    tag: u8,
    command: flat::ConsoleCommandRef<'a>,
}

impl<'a> TableReadUnion<'a> for Rejected<'a> {
    fn from_buffer(
        buffer: SliceWithStartOffset<'a>,
        tag: u8,
        offset: usize,
    ) -> Result<Self, ErrorKind> {
        Ok(Self {
            tag,
            command: <flat::ConsoleCommandRef<'a> as TableRead<'a>>::from_buffer(buffer, offset)?,
        })
    }
}

/// Decode the discrimination tag and the reason text of a rejection payload.
fn decode_rejection(payload: &[u8]) -> (u8, String) {
    let root = SliceWithStartOffset {
        buffer: payload,
        offset_from_start: 0,
    };
    let packet = planus::table_reader::Table::from_buffer(root, 0).expect("root table");
    let rejected: Rejected<'_> = packet
        .access_union_required(0, "CorePacket", "message")
        .expect("rejection union");
    (
        rejected.tag,
        rejected.command.command().expect("reason").to_owned(),
    )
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

fn match_configuration(
    mode: flat::GameMode,
    players: Vec<flat::PlayerConfiguration>,
    instant_start: bool,
) -> flat::MatchConfiguration {
    flat::MatchConfiguration {
        game_mode: mode,
        player_configurations: players,
        instant_start,
        enable_state_setting: true,
        ..flat::MatchConfiguration::default()
    }
}

async fn start_match(stream: &mut TcpStream, config: flat::MatchConfiguration) -> flat::GamePacket {
    send(stream, config).await;
    assert!(matches!(
        recv(stream).await,
        flat::CoreMessage::FieldInfo(_)
    ));
    send(stream, flat::StartCommand::default()).await;
    recv_game_packet(stream).await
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

async fn assert_no_packet(stream: &mut TcpStream, label: &str) {
    tokio::select! {
        _ = recv(stream) => panic!("{label}: the backend sent an unexpected packet"),
        () = sleep(QUIET_WAIT) => {}
    }
}

async fn recv_until(
    stream: &mut TcpStream,
    label: &str,
    mut predicate: impl FnMut(&flat::GamePacket) -> bool,
) -> flat::GamePacket {
    for _ in 0..120 {
        let packet = recv_game_packet(stream).await;
        if predicate(&packet) {
            return packet;
        }
    }
    panic!("{label}: condition not reached");
}

fn soccar_goal_y() -> f32 {
    goal::SOCCAR_GOAL_SCORE_BASE_THRESHOLD_Y + ball::get_radius(GameMode::Soccar)
}

fn kickoff_positions(packet: &flat::GamePacket) -> Vec<Position> {
    packet
        .players
        .iter()
        .map(|player| {
            let location = &player.physics.location;
            [location.x, location.y, location.z]
        })
        .collect()
}

fn positions_match(left: &[Position], right: &[Position]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(a, b)| a.iter().zip(b).all(|(x, y)| (x - y).abs() <= 0.01))
}

fn sequences_match(left: &KickoffSequence, right: &KickoffSequence) -> bool {
    left.len() == right.len() && left.iter().zip(right).all(|(a, b)| positions_match(a, b))
}

fn sequence_varies(sequence: &KickoffSequence) -> bool {
    sequence
        .windows(2)
        .any(|pair| !positions_match(&pair[0], &pair[1]))
}

/// A rejected match must send tag 11 with a reason, clear the old match, and
/// accept a valid configuration afterwards.
async fn play_rejection_and_recovery(mut stream: TcpStream) {
    let players = vec![bot(3000, 0, 29, "Reject Blue")];
    let initial = start_match(
        &mut stream,
        match_configuration(flat::GameMode::Soccar, players.clone(), true),
    )
    .await;
    assert_eq!(initial.match_info.frame_num, 1);
    assert_eq!(initial.teams[0].score, 0);

    // Create old match state that must not continue after a rejection.
    force_ball(&mut stream, 0.0, soccar_goal_y() + 1.0, 300.0).await;
    let scored = step_idle(&mut stream, 1).await;
    assert_eq!(scored.teams[0].score, 1);

    // Gridiron is not a supported simulation mode.
    send(
        &mut stream,
        match_configuration(flat::GameMode::Gridiron, players.clone(), true),
    )
    .await;
    let (tag, reason) = decode_rejection(&recv_raw_payload(&mut stream).await);
    assert_eq!(tag, MATCH_REJECTED_TAG, "rejection discriminator");
    assert!(
        reason.contains("Unsupported game mode"),
        "unexpected rejection reason: {reason}"
    );
    assert!(
        reason.contains("Gridiron"),
        "unexpected rejection reason: {reason}"
    );

    // The old match must not send frames or keep its score.
    assert_no_packet(&mut stream, "after rejection").await;

    // A valid configuration must start a new match from the first frame.
    let recovered = start_match(
        &mut stream,
        match_configuration(flat::GameMode::Soccar, players, true),
    )
    .await;
    assert_eq!(recovered.match_info.frame_num, 1);
    assert_eq!(recovered.match_info.match_phase, flat::MatchPhase::Kickoff);
    assert_eq!(recovered.teams[0].score, 0);
    assert_eq!(recovered.teams[1].score, 0);
    assert_eq!(recovered.players.len(), 1);
    assert_eq!(recovered.players[0].player_id, 3000);

    send(
        &mut stream,
        flat::StopCommand {
            shutdown_server: true,
        },
    )
    .await;
}

#[tokio::test]
async fn rejected_match_reports_tag_11_and_recovers() {
    run_backend("Rejection", TEST_TIMEOUT, &[], play_rejection_and_recovery).await;
}

/// A zero-bot match must advance in lockstep without input. A state-set speed
/// change must keep it advancing.
async fn play_zero_bot_lockstep(mut stream: TcpStream) {
    let initial = start_match(
        &mut stream,
        match_configuration(flat::GameMode::Soccar, Vec::new(), true),
    )
    .await;
    assert_eq!(initial.match_info.frame_num, 1);
    assert_eq!(initial.match_info.match_phase, flat::MatchPhase::Kickoff);
    assert!(initial.players.is_empty());

    // No input is necessary because the gate has no bots to wait for.
    for expected in 2..=6 {
        let packet = recv_game_packet(&mut stream).await;
        assert_eq!(packet.match_info.frame_num, expected);
        assert!(packet.players.is_empty());
    }

    send(
        &mut stream,
        flat::DesiredGameState {
            match_info: Some(Box::new(flat::DesiredMatchInfo {
                game_speed: Some(2.0.into()),
                ..flat::DesiredMatchInfo::default()
            })),
            ..flat::DesiredGameState::default()
        },
    )
    .await;

    let changed = recv_until(&mut stream, "zero-bot speed change", |packet| {
        packet.match_info.game_speed == 2.0
    })
    .await;
    let base = changed.match_info.frame_num;
    for offset in 1..=3 {
        let packet = recv_game_packet(&mut stream).await;
        assert_eq!(packet.match_info.game_speed, 2.0);
        assert_eq!(packet.match_info.frame_num, base + offset);
        assert!(packet.players.is_empty());
    }

    send(
        &mut stream,
        flat::StopCommand {
            shutdown_server: true,
        },
    )
    .await;
}

#[tokio::test]
async fn zero_bot_lockstep_progresses_without_input() {
    run_backend(
        "Zero-bot lockstep",
        TEST_TIMEOUT,
        &[],
        play_zero_bot_lockstep,
    )
    .await;
}

/// The bot input gate must wait for every bot. Inputs from other indices do not
/// count.
async fn play_bot_input_gate(mut stream: TcpStream) {
    let players = vec![
        bot(3100, 0, 29, "Gate Blue"),
        bot(3101, 1, 0, "Gate Orange"),
    ];
    let initial = start_match(
        &mut stream,
        match_configuration(flat::GameMode::Soccar, players, true),
    )
    .await;
    assert_eq!(initial.match_info.frame_num, 1);
    assert_eq!(initial.players.len(), 2);

    // One bot input is not enough when two bots must report.
    send_input(&mut stream, 0).await;
    assert_no_packet(&mut stream, "one of two bot inputs").await;

    // An input for an index without a bot does not open the gate.
    send_input(&mut stream, 2).await;
    assert_no_packet(&mut stream, "input for a missing bot").await;

    // The second bot input completes the set and advances the match.
    send_input(&mut stream, 1).await;
    let next = recv_game_packet(&mut stream).await;
    assert_eq!(next.match_info.frame_num, initial.match_info.frame_num + 1);

    send(
        &mut stream,
        flat::StopCommand {
            shutdown_server: true,
        },
    )
    .await;
}

#[tokio::test]
async fn bot_input_gate_waits_for_every_bot() {
    run_backend("Bot input gate", TEST_TIMEOUT, &[], play_bot_input_gate).await;
}

/// A stall report must name only the bot that did not send input. The match
/// must step when that input arrives, and a later wait must restart its timer.
async fn play_stall_report(mut stream: TcpStream, lines: mpsc::Receiver<String>) {
    let players = vec![
        bot(3400, 0, 29, "Stall Blue"),
        bot(3401, 1, 0, "Stall Orange"),
    ];
    let initial = start_match(
        &mut stream,
        match_configuration(flat::GameMode::Soccar, players, true),
    )
    .await;
    assert_eq!(initial.match_info.frame_num, 1);
    assert_eq!(initial.players.len(), 2);

    // Send one input. The match must wait for the other bot and report it.
    send_input(&mut stream, 0).await;
    let (first, lines) = wait_for_stall_report(lines, "Stall report").await;

    let seconds = report_seconds(&first);
    assert!(
        (STALL_NOTICE_MIN_SECONDS..STALL_NOTICE_MAX_SECONDS).contains(&seconds),
        "the first notice came after {seconds} s: {first}"
    );
    assert!(
        first.contains("orange #1 (Stall Orange)"),
        "the notice must name the missing bot: {first}"
    );
    assert_eq!(
        first.matches(" #").count(),
        1,
        "the notice must list only the missing bot: {first}"
    );
    assert!(
        !first.contains("blue #0") && !first.contains("Stall Blue"),
        "the notice listed the bot that sent input: {first}"
    );

    // The missing input opens the gate and the match advances.
    send_input(&mut stream, 1).await;
    let next = recv_game_packet(&mut stream).await;
    assert_eq!(next.match_info.frame_num, initial.match_info.frame_num + 1);

    // Normal input must keep working after the stall.
    send_input(&mut stream, 0).await;
    send_input(&mut stream, 1).await;
    let later = recv_game_packet(&mut stream).await;
    assert_eq!(later.match_info.frame_num, next.match_info.frame_num + 1);

    // A new wait must restart its notice timer instead of repeating the old one.
    send_input(&mut stream, 0).await;
    let (second, lines) = wait_for_stall_report(lines, "Stall report reset").await;
    assert!(
        second.contains("orange #1 (Stall Orange)"),
        "the second notice must name the missing bot: {second}"
    );
    let restarted = report_seconds(&second);
    assert!(
        (STALL_NOTICE_MIN_SECONDS..STALL_NOTICE_MAX_SECONDS).contains(&restarted),
        "the second notice did not restart the timer: {second}"
    );

    // Finish the second wait so the backend can stop cleanly.
    send_input(&mut stream, 1).await;
    recv_game_packet(&mut stream).await;
    drop(lines);

    send(
        &mut stream,
        flat::StopCommand {
            shutdown_server: true,
        },
    )
    .await;
}

#[tokio::test]
async fn stall_report_names_only_the_missing_bot() {
    run_captured_backend("Stall report", TEST_TIMEOUT, &[], play_stall_report).await;
}

/// Start one seeded match and return the kickoff positions after each goal.
async fn play_seed_sequence(stream: &mut TcpStream) -> KickoffSequence {
    let players = vec![
        bot(3200, 0, 29, "Seed Blue A"),
        bot(3201, 0, 30, "Seed Blue B"),
        bot(3202, 1, 0, "Seed Orange A"),
        bot(3203, 1, 29, "Seed Orange B"),
    ];
    let initial = start_match(
        stream,
        match_configuration(flat::GameMode::Soccar, players.clone(), true),
    )
    .await;
    assert_eq!(initial.match_info.frame_num, 1);
    assert_eq!(initial.players.len(), players.len());

    let threshold = soccar_goal_y();
    let mut sequence = Vec::with_capacity(SEEDED_GOALS);
    for expected_score in 1..=SEEDED_GOALS {
        force_ball(stream, 0.0, threshold + 1.0, 300.0).await;
        let packet = step_idle(stream, players.len()).await;
        assert_eq!(packet.teams[0].score as usize, expected_score);
        assert_eq!(packet.match_info.match_phase, flat::MatchPhase::Kickoff);
        sequence.push(kickoff_positions(&packet));
    }
    sequence
}

async fn play_two_seed_configs(mut stream: TcpStream) -> (KickoffSequence, KickoffSequence) {
    let first = play_seed_sequence(&mut stream).await;
    let second = play_seed_sequence(&mut stream).await;
    send(
        &mut stream,
        flat::StopCommand {
            shutdown_server: true,
        },
    )
    .await;
    (first, second)
}

async fn play_one_seed_config(mut stream: TcpStream) -> KickoffSequence {
    let sequence = play_seed_sequence(&mut stream).await;
    send(
        &mut stream,
        flat::StopCommand {
            shutdown_server: true,
        },
    )
    .await;
    sequence
}

#[tokio::test]
async fn seeded_kickoff_sequence_repeats_and_varies() {
    const SEED: &str = "8675309";
    let (first_config, second_config) = run_backend(
        "Seeded kickoff (same process)",
        SEED_TIMEOUT,
        &["--seed", SEED],
        play_two_seed_configs,
    )
    .await;

    assert!(
        sequence_varies(&first_config),
        "one seed produced a constant kickoff sequence"
    );
    assert!(
        sequences_match(&first_config, &second_config),
        "one seed and a new configuration produced different kickoff sequences"
    );

    let fresh = run_backend(
        "Seeded kickoff (fresh process)",
        SEED_TIMEOUT,
        &["--seed", SEED],
        play_one_seed_config,
    )
    .await;
    assert!(
        sequences_match(&first_config, &fresh),
        "one seed in a fresh process produced a different kickoff sequence"
    );
}

/// Close the connection while the simulator writes frames. The backend must
/// stop cleanly. Unread frames turn the close into a TCP reset.
async fn play_disconnect_while_writing(mut stream: TcpStream) {
    let players = vec![
        bot(3300, 0, 29, "Write Blue"),
        bot(3301, 1, 0, "Write Orange"),
    ];
    start_match(
        &mut stream,
        match_configuration(flat::GameMode::Soccar, players, true),
    )
    .await;

    // Keep the simulator writing frames. Do not read them.
    for _ in 0..64 {
        send_input(&mut stream, 0).await;
        send_input(&mut stream, 1).await;
    }

    drop(stream);
}

#[tokio::test]
async fn disconnect_while_writing_exits_cleanly() {
    run_backend(
        "Disconnect while writing",
        TEST_TIMEOUT,
        &[],
        play_disconnect_while_writing,
    )
    .await;
}

/// Close the connection after a partial packet. The backend must stop cleanly
/// and must not parse the partial body.
async fn play_partial_packet_disconnect(mut stream: TcpStream) {
    stream.write_u16(64).await.unwrap();
    stream.write_all(&[0_u8; 8]).await.unwrap();
    stream.flush().await.unwrap();
    drop(stream);
}

#[tokio::test]
async fn disconnect_during_partial_packet_exits_cleanly() {
    run_backend(
        "Disconnect during a partial packet",
        TEST_TIMEOUT,
        &[],
        play_partial_packet_disconnect,
    )
    .await;
}
