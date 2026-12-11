use std::{
    net::SocketAddr,
    ops::ControlFlow,
    time::{Duration, Instant},
};

use rlbot_flat::flat;
use rlbot_rocketsim::to_rlbot::ArenaExt as _;
use rocketsim::{
    Arena, ArenaConfig, CarBodyConfig, CarControls, GameMode, Team, consts::GRAVITY_Z,
};
use rocketsim_vis::{
    ArenaVisExt as _,
    proto::{CustomActionDef, MAX_CAR_NAME_BYTES, ViewerCamera},
};
use tokio::select;
use tokio_hrtime::{MissedTickBehavior, interval, sleep};

use crate::{
    CliArgs,
    connection::{RLBotConnection, connect_rlbot},
    conversion::{
        GamePacketExt, PlayerObserver, ball_info, boost_pad_state, car_controls, field_info,
        reset_kickoff, tile_damage_levels,
    },
    hud::{HudState, MatchHud},
    loadout,
    lockstep_speed::LockstepSpeedTracker,
    match_clock::{MatchClock, TICKS_PER_SECOND},
    mutators,
    playback::Playback,
    rendering::RenderGroups,
    state_setting,
};

const FOLLOW_HUMAN: &str = "rlbotsim.follow_human";

#[derive(Default)]
struct PlayerSlots {
    human: Option<u32>,
    bots: u64,
    received: u64,
}

pub struct GameState {
    connection: RLBotConnection,
    arena: Option<Arena>,
    car_observers: Vec<PlayerObserver>,
    match_config: Option<Box<flat::MatchConfiguration>>,
    headless: bool,
    viewer_addr: Option<SocketAddr>,
    lockstep: bool,
    countdown_start: Option<u32>,
    clock: MatchClock,
    hud: Option<MatchHud>,
    render_groups: Option<RenderGroups>,
    playback: Playback,
    slots: PlayerSlots,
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
            viewer_addr: args.viewer_addr,
            lockstep: args.lockstep,
            countdown_start: None,
            slots: PlayerSlots::default(),
            clock: MatchClock::default(),
            hud: None,
            render_groups: None,
            playback: Playback::new(args.lockstep, false),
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

        let viewer_input = arena.latest_vis_controls();
        if let Some(index) = viewer_input
            .and_then(|message| message.spectated_car)
            .filter(|&index| (index as usize) < arena.num_cars())
        {
            self.state.match_info.last_spectated = index;
        }

        if self.state.match_info.match_phase == flat::MatchPhase::Countdown {
            for idx in 0..arena.num_cars() {
                arena.set_car_controls(idx, CarControls::DEFAULT);
            }
        } else if let Some(human) = self.slots.human {
            let controls = viewer_input
                .filter(|message| message.car_index == human)
                .map_or(CarControls::DEFAULT, |message| message.controls);
            arena.set_car_controls(human as usize, controls);
        }

        if self.lockstep
            && let Some(speed) = self.lockstep_speed.on_step(TICKS_PER_SECOND)
        {
            println!("Current speed: {speed:.1}x");
        }

        self.slots.received = 0;
        let restarted_kickoff = self
            .state
            .step(
                arena,
                match_config,
                &mut self.clock,
                &mut self.car_observers,
            )
            .expect("Failed to convert simulated players");
        if restarted_kickoff {
            self.countdown_start = None;
        }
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
        if let Err(error) = arena.set_vis_spectate_only(self.slots.human.is_none()) {
            eprintln!("Cannot set the viewer input mode: {error}");
        }
        let mut actions = self.playback.actions();
        if let Some(human) = self.slots.human {
            follow_human(arena, human);
            actions.push(CustomActionDef::new(FOLLOW_HUMAN).with_button("Follow my car"));
        }
        if let Err(error) = arena.set_vis_custom_actions(actions) {
            eprintln!("Cannot set the viewer action buttons: {error}");
        }
        self.hud = Some(MatchHud::new(renderer.clone()));
        self.render_groups = Some(RenderGroups::new(renderer));
        self.update_hud();
    }

    async fn poll_viewer_actions(&mut self) {
        let Some(arena) = &mut self.arena else {
            return;
        };
        let before = self.playback;
        for action in arena.take_vis_custom_actions() {
            if action == FOLLOW_HUMAN {
                if let Some(human) = self.slots.human {
                    follow_human(arena, human);
                }
            } else {
                self.playback
                    .apply(&action, &mut self.state.match_info.match_phase);
            }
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
                let (mut arena, slots) = match create_arena(&mut match_config) {
                    Ok(result) => result,
                    Err(error) => {
                        eprintln!("Cannot start the match: {error}");
                        return ControlFlow::Continue(());
                    }
                };

                assert_eq!(self.state.teams.len(), 2);
                for team in &mut self.state.teams {
                    team.score = 0;
                }

                let settings = match_config.mutators.as_deref();
                let match_length =
                    settings.map_or(flat::MatchLengthMutator::FiveMinutes, |m| m.match_length);
                let game_speed = settings.map_or(1.0, |m| mutators::game_speed(m.game_speed));

                self.slots = slots;
                self.countdown_start = None;
                self.clock = MatchClock::new(match_length);
                self.playback = Playback::new(self.lockstep, self.slots.human.is_some());
                if game_speed != 1.0 {
                    self.playback.set_game_speed(game_speed);
                }

                self.state.match_info.seconds_elapsed = 0.0;
                self.state.match_info.frame_num = 0;
                self.state.match_info.game_speed = game_speed;
                self.state.match_info.is_unlimited_time =
                    match_length == flat::MatchLengthMutator::Unlimited;
                self.state.match_info.game_time_remaining = self.clock.seconds();
                self.state.match_info.is_overtime = false;
                self.state.match_info.last_spectated = u32::MAX;
                self.state.match_info.match_phase = flat::MatchPhase::Paused;
                self.state.match_info.world_gravity_z = arena.mutator_config().gravity.z;

                self.lockstep_speed.reset();

                self.car_observers
                    .resize(arena.num_cars(), PlayerObserver::default());
                reset_kickoff(&mut arena, &mut self.car_observers);

                // Release the previous arena's viewer attachment before attaching again.
                self.hud = None;
                self.render_groups = None;
                self.arena = None;
                if !self.headless {
                    let result = if let Some(addr) = self.viewer_addr {
                        arena.try_set_net_vis(Some(&addr.to_string()))
                    } else {
                        arena.try_set_vis_enabled(true)
                    };
                    if let Err(error) = result {
                        eprintln!("Cannot attach the RocketSim viewer: {error}");
                    }
                }
                if self.slots.human.is_some() && !arena.is_vis_enabled() {
                    eprintln!("The human car has no viewer input. Its controls will stay neutral.");
                }

                self.state.boost_pads = (0..arena.num_boost_pads())
                    .map(|index| boost_pad_state(&arena, index))
                    .collect();
                self.state.balls = vec![ball_info(&arena)];
                self.state.tiles = tile_damage_levels(&arena);
                self.state.players = arena
                    .to_rlbot_players(&match_config)
                    .expect("Failed to convert the initial players");

                let field_info = field_info(&arena);
                self.arena = Some(arena);
                self.configure_viewer();
                self.connection
                    .send_packet(field_info)
                    .await
                    .expect("Failed to send field info");
                self.match_config = Some(match_config);
            }
            flat::InterfaceMessage::DesiredGameState(desired) => {
                if let (Some(arena), Some(config)) = (&mut self.arena, &self.match_config) {
                    let match_gravity_z = config
                        .mutators
                        .as_deref()
                        .map_or(GRAVITY_Z, |m| mutators::gravity_z(m.gravity));
                    state_setting::apply(arena, &desired, match_gravity_z, |index| {
                        self.car_observers[index].boost_was_set()
                    });
                    self.state
                        .refresh(arena, config, &self.car_observers)
                        .expect("Failed to convert the updated game state");
                    if let Some(speed) = desired
                        .match_info
                        .as_deref()
                        .and_then(|info| info.game_speed)
                        .map(|speed| speed.val)
                    {
                        self.playback.set_game_speed(speed);
                        self.state.match_info.game_speed = self.playback.speed().unwrap_or(1.0);
                        self.update_hud();
                    }
                }
            }
            flat::InterfaceMessage::SetLoadout(request) => {
                if let (Some(arena), Some(config)) = (&mut self.arena, &mut self.match_config) {
                    match loadout::apply(arena, config, &request) {
                        Ok(_) => self
                            .state
                            .refresh(arena, config, &self.car_observers)
                            .expect("Failed to convert players after a loadout change"),
                        Err(error) => eprintln!(
                            "Cannot change the hitbox for car {}: {error}",
                            request.index
                        ),
                    }
                }
            }
            flat::InterfaceMessage::RenderGroup(group) => {
                if let Some(render_groups) = &mut self.render_groups
                    && let Err(error) = render_groups.handle_group(&group)
                {
                    eprintln!("Cannot render group {}: {error}", group.id);
                }
            }
            flat::InterfaceMessage::RemoveRenderGroup(group) => {
                if let Some(render_groups) = &mut self.render_groups
                    && let Err(error) = render_groups.handle_remove(&group)
                {
                    eprintln!("Cannot remove render group {}: {error}", group.id);
                }
            }
            flat::InterfaceMessage::PlayerInput(input) => {
                let Some(arena) = self.arena.as_mut() else {
                    return ControlFlow::Continue(());
                };

                let Some(bit) = 1_u64.checked_shl(input.player_index) else {
                    return ControlFlow::Continue(());
                };
                let index = input.player_index as usize;
                if index >= arena.num_cars() || self.slots.bots & bit == 0 {
                    return ControlFlow::Continue(());
                }
                arena.set_car_controls(index, car_controls(input.controller_state));
                self.slots.received |= bit;
            }
            flat::InterfaceMessage::DisconnectSignal(_) => return ControlFlow::Break(()),
            flat::InterfaceMessage::StartCommand(_) => {
                // improvised ready message telling us all the bots have connected
                let Some(match_config) = self.match_config.as_deref() else {
                    return ControlFlow::Continue(());
                };

                self.playback.clear_pause();
                self.clock.reset_kickoff();
                self.state.match_info.match_phase = if match_config.instant_start {
                    flat::MatchPhase::Kickoff
                } else {
                    flat::MatchPhase::Countdown
                };
                self.update_countdown();
                self.update_hud();

                if self.waits_for_inputs() && self.slots.bots != 0 {
                    self.lockstep_speed.reset();

                    // Bots need the first game packet before they can send input.
                    self.step().await;
                }
            }
            flat::InterfaceMessage::StopCommand(cmd) => {
                if cmd.shutdown_server {
                    return ControlFlow::Break(());
                }

                self.hud = None;
                self.render_groups = None;
                self.arena = None;
                self.car_observers.clear();
                self.slots = PlayerSlots::default();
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
        self.is_playing()
            && (self.slots.bots != 0 || self.playback.speed().is_some())
            && self.slots.received == self.slots.bots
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
                        tick_timer.reset(Instant::now() + period);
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
                tick_timer.reset(Instant::now() + next_period);
            }
        }
    }
}

fn follow_human(arena: &Arena, human: u32) {
    if let Err(error) = arena.set_vis_camera(ViewerCamera::Follow(human)) {
        eprintln!("Cannot set the human car camera: {error}");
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

fn create_arena(config: &mut flat::MatchConfiguration) -> Result<(Arena, PlayerSlots), String> {
    let mode = match config.game_mode {
        flat::GameMode::Soccar => GameMode::Soccar,
        flat::GameMode::Snowday => GameMode::Snowday,
        flat::GameMode::Heatseeker => GameMode::Heatseeker,
        flat::GameMode::Hoops => GameMode::Hoops,
        flat::GameMode::Dropshot => GameMode::Dropshot,
        other => return Err(format!("Unsupported game mode: {other:?}")),
    };
    if config.player_configurations.len() > u64::BITS as usize {
        return Err("RLBotSim supports at most 64 players".into());
    }

    let mut slots = PlayerSlots::default();
    let cars = config
        .player_configurations
        .iter_mut()
        .enumerate()
        .map(|(index, player)| {
            let team = u8::try_from(player.team)
                .ok()
                .and_then(|team| Team::try_from(team).ok())
                .ok_or_else(|| {
                    format!(
                        "Invalid team {} for player {}",
                        player.team, player.player_id
                    )
                })?;
            let body = match &mut player.variety {
                flat::PlayerClass::CustomBot(bot) => {
                    slots.bots |= 1 << index;
                    match &mut bot.loadout {
                        Some(loadout) => {
                            let (product_id, body) = loadout::resolve_body(loadout.car_id)
                                .map_err(|error| {
                                    format!(
                                        "Cannot set the hitbox for player {}: {error}",
                                        player.player_id
                                    )
                                })?;
                            loadout.car_id = product_id;
                            body
                        }
                        None => CarBodyConfig::OCTANE,
                    }
                }
                flat::PlayerClass::Human(_) if slots.human.is_none() => {
                    slots.human = Some(index as u32);
                    CarBodyConfig::OCTANE
                }
                flat::PlayerClass::Human(_) => {
                    return Err("RLBotSim supports at most one human player".into());
                }
                flat::PlayerClass::PsyonixBot(_) => {
                    return Err(format!(
                        "Player {} must be a human or a custom bot",
                        player.player_id
                    ));
                }
            };
            Ok((team, body))
        })
        .collect::<Result<Vec<_>, String>>()?;

    let mut arena_config = ArenaConfig::new(mode);
    if let Some(settings) = config.mutators.as_deref() {
        arena_config = arena_config.with_mutators(mutators::for_mode(mode, settings));
    }
    let mut arena = Arena::try_new_with_config(arena_config)
        .map_err(|error| format!("Cannot create the {mode:?} arena: {error}"))?;
    for (team, body) in cars {
        arena.add_car(team, body);
    }
    Ok((arena, slots))
}
