use std::{ops::ControlFlow, time::Duration};

use async_timer::Interval;
use rlbot_flat::flat;
use rlbot_rocketsim::{body::car_body_config_for_product_id, to_rlbot::ArenaExt as _};
use rocketsim::{
    Arena, ArenaConfig, CarBodyConfig, CarControls, GameMode, Team, consts::GRAVITY_Z,
};
use rocketsim_vis::{ArenaVisExt as _, proto::MAX_CAR_NAME_BYTES};
use tokio::select;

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
            self.connection
                .send_packet(self.state.clone())
                .await
                .expect("Failed to send game state");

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
        };
        if let Some(hud) = &mut self.hud
            && let Err(error) = hud.update(state)
        {
            eprintln!("Cannot update the match HUD: {error}");
            self.hud = None;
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

                if let Some(renderer) = arena.debug_renderer() {
                    if let Err(error) =
                        arena.set_vis_car_names(viewer_car_names(&self.state.players))
                    {
                        eprintln!("Cannot set the viewer car name tags: {error}");
                    }
                    self.hud = Some(MatchHud::new(renderer));
                    self.update_hud();
                }

                self.connection
                    .send_packet(soccar_field_info(&arena))
                    .await
                    .expect("Failed to send field info");

                self.arena = Some(arena);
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

                if self.lockstep {
                    self.num_inputs |= 1 << input.player_index;

                    if self.num_inputs.count_ones() == arena.num_cars() as u32 {
                        self.step().await;
                    }
                }
            }
            flat::InterfaceMessage::DisconnectSignal(_) => return ControlFlow::Break(()),
            flat::InterfaceMessage::StartCommand(_) => {
                // improvised ready message telling us all the bots have connected
                let Some(match_config) = self.match_config.as_deref() else {
                    return ControlFlow::Continue(());
                };

                // Start the game
                self.state.match_info.match_phase = if match_config.instant_start {
                    flat::MatchPhase::Kickoff
                } else {
                    flat::MatchPhase::Countdown
                };
                self.update_countdown();
                self.update_hud();

                if self.lockstep {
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
                self.state.match_info.match_phase = flat::MatchPhase::Ended;
            }
            _ => {}
        }

        ControlFlow::Continue(())
    }

    async fn run_realtime(&mut self) {
        let mut tick_interval = Interval::platform_new(Duration::from_secs_f64(Self::DT));

        loop {
            select! {
                biased;
                () = tick_interval.wait() => self.step().await,
                Ok(msg) = self.connection.recv_packet() => {
                    if self.handle_interface_msg(msg).await == ControlFlow::Break(()) {
                        break;
                    }
                }
                else => break,
            }
        }
    }

    async fn run_lockstep(&mut self) {
        while let Ok(msg) = self.connection.recv_packet().await {
            if self.handle_interface_msg(msg).await == ControlFlow::Break(()) {
                break;
            }
        }
    }

    pub async fn run(&mut self) {
        if self.lockstep {
            self.run_lockstep().await;
        } else {
            self.run_realtime().await;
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
