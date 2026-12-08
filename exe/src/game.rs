use std::{ops::ControlFlow, time::Duration};

use rlbot_flat::flat;
use rlbot_rocketsim::{body::car_body_config_for_product_id, to_rlbot::ArenaExt as _};
use rocketsim::{
    Arena, ArenaConfig, CarBodyConfig, CarControls, GameMode, Team, consts::GRAVITY_Z,
};
use rocketsim_vis::{ArenaVisExt as _, proto::MAX_CAR_NAME_BYTES};
use tokio::select;
use tokio_hrtime::{MissedTickBehavior, interval, sleep};

use crate::{
    CliArgs,
    connection::{RLBotConnection, connect_rlbot},
    conversion::{
        GamePacketExt, PlayerObserver, ball_info, boost_pad_state, car_controls, reset_kickoff,
        soccar_field_info,
    },
    hud::{HudState, MatchHud},
    lockstep_speed::LockstepSpeedTracker,
    match_clock::{MatchClock, TICKS_PER_SECOND},
    playback::Playback,
};

pub struct GameState {
    connection: RLBotConnection,
    arena: Option<Arena>,
    car_observers: Vec<PlayerObserver>,
    match_config: Option<Box<flat::MatchConfiguration>>,
    headless: bool,
    lockstep: bool,
    countdown_start: Option<u32>,
    clock: MatchClock,
    hud: Option<MatchHud>,
    playback: Playback,
    /// One bit for each player who sent input since the last tick.
    num_inputs: u64,
    state: flat::GamePacket,
    lockstep_speed: LockstepSpeedTracker,
}

impl GameState {
    const DT: f64 = 1.0 / TICKS_PER_SECOND as f64;
    const NUM_COUNTDOWN_TICKS: u32 = 3 * TICKS_PER_SECOND as u32;

    pub async fn new(args: CliArgs) -> Self {
        let connection = connect_rlbot(args.rlbot_port).await;

        Self {
            connection,
            arena: None,
            car_observers: Vec::new(),
            match_config: None,
            headless: args.headless,
            lockstep: args.lockstep,
            countdown_start: None,
            num_inputs: 0,
            clock: MatchClock::default(),
            hud: None,
            playback: Playback::new(args.lockstep),
            state: flat::GamePacket {
                teams: vec![
                    flat::TeamInfo {
                        team_index: 0,
                        score: 0,
                    },
                    flat::TeamInfo {
                        team_index: 1,
                        score: 0,
                    },
                ],
                ..flat::GamePacket::default()
            },
            lockstep_speed: LockstepSpeedTracker::new(
                Duration::from_secs(1),
                Duration::from_secs(5),
            ),
        }
    }

    pub async fn step(&mut self) {
        let Some(arena) = self.arena.as_mut() else {
            return;
        };

        let Some(match_config) = self.match_config.as_deref() else {
            return;
        };

        if matches!(
            self.state.match_info.match_phase,
            flat::MatchPhase::Paused | flat::MatchPhase::Ended | flat::MatchPhase::Inactive
        ) {
            self.send_game_state().await;

            return;
        }

        if self.state.match_info.match_phase == flat::MatchPhase::Countdown {
            for idx in 0..arena.num_cars() {
                arena.set_car_controls(idx, CarControls::DEFAULT);
            }
        }

        if self.lockstep
            && let Some(speed) = self.lockstep_speed.on_step(TICKS_PER_SECOND)
        {
            println!("Current speed: {speed:.1}x");
        }

        self.num_inputs = 0;
        self.state
            .step(
                arena,
                match_config,
                &mut self.clock,
                &mut self.car_observers,
            )
            .expect("Failed to convert simulated players");
        self.update_countdown();
        self.update_hud();
        self.send_game_state().await;
    }

    async fn send_game_state(&mut self) {
        self.connection
            .send_packet(self.state.clone())
            .await
            .expect("Failed to send game state");
    }

    fn countdown_ticks_left(&self) -> Option<u32> {
        self.countdown_start.map(|start| {
            Self::NUM_COUNTDOWN_TICKS.saturating_sub(self.state.match_info.frame_num - start)
        })
    }

    fn update_countdown(&mut self) {
        if self.state.match_info.match_phase != flat::MatchPhase::Countdown {
            self.countdown_start = None;
            return;
        }

        match self.countdown_ticks_left() {
            None => self.countdown_start = Some(self.state.match_info.frame_num),
            Some(0) => {
                self.countdown_start = None;
                self.state.match_info.match_phase = flat::MatchPhase::Kickoff;
            }
            Some(_) => {}
        }
    }

    fn update_hud(&mut self) {
        if self.hud.is_none() {
            return;
        }
        let state = HudState {
            blue: self.state.teams[0].score,
            orange: self.state.teams[1].score,
            seconds: self.clock.display_seconds(),
            overtime: self.state.match_info.is_overtime,
            countdown: self
                .countdown_ticks_left()
                .map(|ticks| ticks.div_ceil(u32::from(TICKS_PER_SECOND))),
            playback: self.playback,
        };
        if let Some(hud) = &mut self.hud
            && let Err(error) = hud.update(state)
        {
            eprintln!("Cannot update the match HUD: {error}");
            self.hud = None;
        }
    }

    fn configure_viewer(&mut self) {
        let Some(arena) = &self.arena else {
            return;
        };
        let Some(renderer) = arena.debug_renderer() else {
            return;
        };
        if let Err(error) = arena.set_vis_car_names(viewer_car_names(&self.state.players)) {
            eprintln!("Cannot set the viewer car name tags: {error}");
        }
        if let Err(error) = arena.set_vis_custom_actions(Playback::actions()) {
            eprintln!("Cannot set the viewer action buttons: {error}");
        }
        self.hud = Some(MatchHud::new(renderer));
        self.update_hud();
    }

    async fn poll_viewer_actions(&mut self) {
        let Some(arena) = &mut self.arena else {
            return;
        };
        let before = self.playback;
        for action in arena.take_vis_custom_actions() {
            self.playback
                .apply(&action, &mut self.state.match_info.match_phase);
        }
        if self.playback != before {
            self.state.match_info.game_speed = self.playback.speed().unwrap_or(1.0);
            self.lockstep_speed.reset();
            self.update_hud();
            if before.is_paused() != self.playback.is_paused() {
                self.send_game_state().await;
            }
        }
    }

    pub async fn handle_interface_msg(&mut self, msg: flat::InterfaceMessage) -> ControlFlow<()> {
        match msg {
            flat::InterfaceMessage::MatchConfiguration(mut match_config) => {
                let mut arena = match create_arena(&mut match_config, self.headless) {
                    Ok(arena) => arena,
                    Err(error) => {
                        eprintln!("Cannot start the match: {error}");
                        return ControlFlow::Continue(());
                    }
                };

                assert_eq!(self.state.teams.len(), 2);
                for team in &mut self.state.teams {
                    team.score = 0;
                }

                let match_length = match_config
                    .mutators
                    .as_ref()
                    .map_or(flat::MatchLengthMutator::FiveMinutes, |m| m.match_length);

                self.num_inputs = 0;
                self.countdown_start = None;
                self.clock = MatchClock::new(match_length);
                self.playback = Playback::new(self.lockstep);

                self.state.match_info.seconds_elapsed = 0.0;
                self.state.match_info.frame_num = 0;
                self.state.match_info.game_speed = 1.0;
                self.state.match_info.is_unlimited_time =
                    match_length == flat::MatchLengthMutator::Unlimited;
                self.state.match_info.game_time_remaining = self.clock.seconds();
                self.state.match_info.is_overtime = false;
                self.state.match_info.last_spectated = u32::MAX;
                self.state.match_info.match_phase = flat::MatchPhase::Paused;
                self.state.match_info.world_gravity_z = GRAVITY_Z;

                self.lockstep_speed.reset();

                self.car_observers
                    .resize(arena.num_cars(), PlayerObserver::default());
                reset_kickoff(&mut arena, &mut self.car_observers);

                // Release the previous arena's viewer attachment before attaching again.
                self.hud = None;
                self.arena = None;
                if !self.headless
                    && let Err(error) = arena.try_set_vis_enabled(true)
                {
                    eprintln!("Cannot attach the RocketSim viewer: {error}");
                }

                self.state.boost_pads = (0..arena.num_boost_pads())
                    .map(|index| boost_pad_state(&arena, index))
                    .collect();
                self.state.balls = vec![ball_info(&arena)];
                self.state.players = arena
                    .to_rlbot_players(&match_config)
                    .expect("Failed to convert the initial players");

                let field_info = soccar_field_info(&arena);
                self.arena = Some(arena);
                self.configure_viewer();
                self.connection
                    .send_packet(field_info)
                    .await
                    .expect("Failed to send field info");
                self.match_config = Some(match_config);
            }
            flat::InterfaceMessage::PlayerInput(input) => {
                let Some(arena) = self.arena.as_mut() else {
                    return ControlFlow::Continue(());
                };

                let index = input.player_index as usize;
                if index >= arena.num_cars() {
                    return ControlFlow::Continue(());
                }
                arena.set_car_controls(index, car_controls(input.controller_state));

                self.num_inputs |= 1 << input.player_index;
            }
            flat::InterfaceMessage::DisconnectSignal(_) => return ControlFlow::Break(()),
            flat::InterfaceMessage::StartCommand(_) => {
                // improvised ready message telling us all the bots have connected
                let Some(match_config) = self.match_config.as_deref() else {
                    return ControlFlow::Continue(());
                };

                self.playback.clear_pause();
                self.state.match_info.match_phase = if match_config.instant_start {
                    flat::MatchPhase::Kickoff
                } else {
                    flat::MatchPhase::Countdown
                };
                self.update_countdown();
                self.update_hud();

                if self.waits_for_inputs() {
                    self.lockstep_speed.reset();

                    // Send out the initial game state
                    self.step().await;
                }
            }
            flat::InterfaceMessage::StopCommand(cmd) => {
                if cmd.shutdown_server {
                    return ControlFlow::Break(());
                }

                self.hud = None;
                self.arena = None;
                self.car_observers.clear();
                self.playback.clear_pause();
                self.state.match_info.match_phase = flat::MatchPhase::Ended;
            }
            _ => {}
        }

        ControlFlow::Continue(())
    }

    fn tick_period(&self) -> Option<Duration> {
        self.playback
            .speed()
            .map(|speed| Duration::from_secs_f64(Self::DT / f64::from(speed)))
    }

    fn is_playing(&self) -> bool {
        matches!(
            self.state.match_info.match_phase,
            flat::MatchPhase::Countdown | flat::MatchPhase::Kickoff | flat::MatchPhase::Active
        )
    }

    fn waits_for_inputs(&self) -> bool {
        // Without a timer cap, wait for bot feedback before publishing another frame.
        self.lockstep || self.playback.speed().is_none()
    }

    fn can_step(&self) -> bool {
        if self.arena.is_none() || self.playback.is_paused() {
            return false;
        }
        if !self.waits_for_inputs() {
            return true;
        }
        self.num_inputs != 0
            && self.num_inputs.count_ones() as usize == self.state.players.len()
            && self.is_playing()
    }

    pub async fn run(&mut self) {
        let mut tick_timer = sleep(Duration::from_secs_f64(Self::DT));
        let mut viewer_poll = interval(Duration::from_millis(16));
        viewer_poll.set_missed_tick_behavior(MissedTickBehavior::Skip);

        loop {
            let period = self.tick_period();
            let was_paused = self.playback.is_paused();
            select! {
                biased;
                _ = viewer_poll.tick(), if self.arena.as_ref().is_some_and(Arena::is_vis_enabled) => {
                    self.poll_viewer_actions().await;
                }
                () = async {
                    if period.is_some() {
                        (&mut tick_timer).await;
                    }
                }, if self.can_step() => {
                    if let Some(period) = period {
                        tick_timer = sleep(period);
                    }
                    self.step().await;
                }
                result = self.connection.recv_packet() => {
                    let msg = match result {
                        Ok(msg) => msg,
                        Err(error) => {
                            eprintln!("Cannot read from RLBot Core: {error:?}");
                            break;
                        }
                    };
                    if self.handle_interface_msg(msg).await == ControlFlow::Break(()) {
                        break;
                    }
                }

            }
            if let Some(next_period) = self.tick_period()
                && (period != Some(next_period) || (was_paused && !self.playback.is_paused()))
            {
                tick_timer = sleep(next_period);
            }
        }
    }
}

fn viewer_car_names(players: &[flat::PlayerInfo]) -> Vec<(usize, String)> {
    players
        .iter()
        .enumerate()
        .filter_map(|(index, player)| {
            let name = player.name.replace(char::is_control, " ");
            let name = name.trim();
            let name = name[..name.floor_char_boundary(MAX_CAR_NAME_BYTES)].trim_end();
            (!name.is_empty()).then(|| (index, name.to_owned()))
        })
        .collect()
}

fn create_arena(config: &mut flat::MatchConfiguration, headless: bool) -> Result<Arena, String> {
    if config.game_mode != flat::GameMode::Soccar {
        return Err(format!("Unsupported game mode: {:?}", config.game_mode));
    }
    if config.player_configurations.len() > u64::BITS as usize {
        return Err("RLBotSim supports at most 64 players".into());
    }

    let cars = config
        .player_configurations
        .iter_mut()
        .map(|player| {
            let flat::PlayerClass::CustomBot(bot) = &mut player.variety else {
                return Err(format!("Player {} must be a custom bot", player.player_id));
            };
            let team = u8::try_from(player.team)
                .ok()
                .and_then(|team| Team::try_from(team).ok())
                .ok_or_else(|| {
                    format!(
                        "Invalid team {} for player {}",
                        player.team, player.player_id
                    )
                })?;
            let body = match &mut bot.loadout {
                Some(loadout) => {
                    if loadout.car_id == 0 {
                        // Core supplies an empty loadout when the bot does not select a car.
                        loadout.car_id = 23; // Octane
                    }
                    car_body_config_for_product_id(loadout.car_id).ok_or_else(|| {
                        format!(
                            "Unknown car product ID {} for player {}",
                            loadout.car_id, player.player_id
                        )
                    })?
                }
                None => CarBodyConfig::OCTANE,
            };
            Ok((team, body))
        })
        .collect::<Result<Vec<_>, String>>()?;

    let mut arena =
        Arena::new_with_config(ArenaConfig::new(GameMode::Soccar).with_no_ball_rot(headless));
    for (team, body) in cars {
        arena.add_car(team, body);
    }
    Ok(arena)
}

#[cfg(test)]
mod tests {
    use std::net::Ipv6Addr;

    use tokio::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn max_speed_waits_for_each_bot_in_realtime_mode() {
        let core = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap();
        let mut game = GameState::new(CliArgs {
            headless: true,
            lockstep: false,
            rlbot_port: core.local_addr().unwrap().port(),
            meshes: "collision_meshes".into(),
            debug_mesh_init: false,
        })
        .await;
        let mut arena = Arena::new(GameMode::TheVoid);
        for team in Team::ALL {
            arena.add_car(team, CarBodyConfig::OCTANE);
        }
        game.arena = Some(arena);
        game.state.players.resize_with(2, flat::PlayerInfo::default);
        game.state.match_info.match_phase = flat::MatchPhase::Active;

        assert!(game.can_step());
        game.playback
            .apply("rlbotsim.max_speed", &mut game.state.match_info.match_phase);
        assert!(!game.can_step());
        for (player_index, ready) in [(0, false), (0, false), (1, true)] {
            let _ = game
                .handle_interface_msg(
                    flat::PlayerInput {
                        player_index,
                        ..Default::default()
                    }
                    .into(),
                )
                .await;
            assert_eq!(game.can_step(), ready);
        }
        game.num_inputs = 0;
        assert!(!game.can_step());
        game.playback
            .apply("rlbotsim.real_time", &mut game.state.match_info.match_phase);
        assert!(game.can_step());
    }
}
