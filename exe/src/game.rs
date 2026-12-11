use std::{
    fmt,
    net::SocketAddr,
    ops::ControlFlow,
    time::{Duration, Instant},
};

use rlbot_flat::flat;
use rlbot_rocketsim::to_rlbot::{ArenaExt as _, ToRlbotError};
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
    CliArgs, compatibility,
    connection::{RLBotConnection, RLBotError, connect_rlbot},
    conversion::{
        GamePacketExt, PlayerObserver, ball_info, boost_pad_state, car_controls, field_info,
        reset_kickoff, tile_damage_levels,
    },
    hud::{HudState, MatchHud},
    loadout,
    lockstep_speed::LockstepSpeedTracker,
    match_clock::{MatchClock, TICKS_PER_SECOND},
    match_rejection, mutators,
    playback::{Playback, PlaybackCapability},
    rendering::RenderGroups,
    stall_diagnostics::StallDiagnostics,
    state_setting,
    viewer_diagnostics::{ViewerDiagnostics, ViewerEvent},
};

const FOLLOW_HUMAN: &str = "rlbotsim.follow_human";

/// Interval between stall checks while the simulation waits for bot input.
const STALL_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Number of viewer polls between diagnostics samples.
const VIEWER_DIAGNOSTIC_POLLS: u32 = 32;

/// A failure that stops the backend.
#[derive(Debug)]
pub enum GameError {
    /// The RLBot Core connection failed.
    Transport(RLBotError),
    /// A simulated state could not become an RLBot message.
    Conversion(ToRlbotError),
}

impl fmt::Display for GameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(error) => write!(formatter, "{error}"),
            Self::Conversion(error) => {
                write!(formatter, "Cannot convert the simulated state: {error}")
            }
        }
    }
}

impl GameError {
    /// Return true for a clean peer disconnect.
    pub fn is_normal_shutdown(&self) -> bool {
        matches!(self, Self::Transport(RLBotError::Closed { .. }))
    }
}

impl From<RLBotError> for GameError {
    fn from(error: RLBotError) -> Self {
        Self::Transport(error)
    }
}

impl From<ToRlbotError> for GameError {
    fn from(error: ToRlbotError) -> Self {
        Self::Conversion(error)
    }
}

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
    seed: Option<u64>,
    countdown_start: Option<u32>,
    clock: MatchClock,
    hud: Option<MatchHud>,
    render_groups: Option<RenderGroups>,
    playback: Playback,
    slots: PlayerSlots,
    state: flat::GamePacket,
    lockstep_speed: LockstepSpeedTracker,
    stall: StallDiagnostics,
    stall_waiting: bool,
    viewer_diag: ViewerDiagnostics,
    /// True until the first game packet of the current match is published.
    ///
    /// Bots cannot send input until they receive a game packet. The first tick
    /// of a match runs without bot input and publishes that packet. Later
    /// ticks wait for bot input when the playback mode requires it.
    first_tick_pending: bool,
}

impl GameState {
    const DT: f64 = 1.0 / TICKS_PER_SECOND as f64;
    const NUM_COUNTDOWN_TICKS: u32 = 3 * TICKS_PER_SECOND as u32;

    pub async fn new(args: CliArgs) -> Result<Self, GameError> {
        let connection = connect_rlbot(args.rlbot_port).await?;

        Ok(Self {
            connection,
            arena: None,
            car_observers: Vec::new(),
            match_config: None,
            headless: args.headless,
            viewer_addr: args.viewer_addr,
            lockstep: args.lockstep,
            seed: args.seed,
            countdown_start: None,
            slots: PlayerSlots::default(),
            clock: MatchClock::default(),
            hud: None,
            render_groups: None,
            playback: Playback::new(PlaybackCapability::new(false, false), false),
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
            stall: StallDiagnostics::new(),
            stall_waiting: false,
            viewer_diag: ViewerDiagnostics::new(),
            first_tick_pending: true,
        })
    }

    pub async fn step(&mut self) -> Result<(), GameError> {
        let Some(arena) = self.arena.as_mut() else {
            return Ok(());
        };

        let Some(match_config) = self.match_config.as_deref() else {
            return Ok(());
        };

        if matches!(
            self.state.match_info.match_phase,
            flat::MatchPhase::Paused | flat::MatchPhase::Ended | flat::MatchPhase::Inactive
        ) {
            if self.stall_waiting {
                self.stall_waiting = false;
                self.stall.reset();
            }
            self.send_game_state().await?;

            return Ok(());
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
            // A lost viewer connection must not keep the last driving input.
            let controls = viewer_input
                .filter(|_| arena.vis_connected())
                .filter(|message| message.car_index == human)
                .map_or(CarControls::DEFAULT, |message| message.controls);
            arena.set_car_controls(human as usize, controls);
        }

        if self.lockstep
            && let Some(speed) = self.lockstep_speed.on_step(TICKS_PER_SECOND)
        {
            println!("Current speed: {speed:.1}x");
        }

        // A real tick is progress. Restart the input-wait timer after it.
        self.stall.reset();
        self.slots.received = 0;
        let restarted_kickoff = self.state.step(
            arena,
            match_config,
            &mut self.clock,
            &mut self.car_observers,
        )?;
        if restarted_kickoff {
            self.countdown_start = None;
        }
        self.update_countdown();
        self.update_hud();
        self.send_game_state().await?;
        // The first frame is now published. Bots can send input for later ticks.
        self.first_tick_pending = false;
        self.refresh_stall_wait();
        Ok(())
    }

    async fn send_game_state(&mut self) -> Result<(), RLBotError> {
        self.connection.send_packet(self.state.clone()).await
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

    async fn poll_viewer_actions(&mut self) -> Result<(), GameError> {
        let was_able = self.can_wait_for_inputs();
        let Some(arena) = &mut self.arena else {
            return Ok(());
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
            self.update_stall_capability(was_able);
            self.update_hud();
            if before.is_paused() != self.playback.is_paused() {
                self.send_game_state().await?;
            }
        }
        Ok(())
    }

    pub async fn handle_interface_msg(
        &mut self,
        msg: flat::InterfaceMessage,
    ) -> Result<ControlFlow<()>, GameError> {
        match msg {
            flat::InterfaceMessage::MatchConfiguration(mut match_config) => {
                // Clear the previous match before a replacement. A rejected
                // configuration must not leave stale match state behind.
                self.clear_match(flat::MatchPhase::Inactive);

                let (mut arena, slots) = match create_arena(&mut match_config, self.seed) {
                    Ok(result) => result,
                    Err(reason) => {
                        self.reject_match(&reason).await?;
                        return Ok(ControlFlow::Continue(()));
                    }
                };

                let mut car_observers = vec![PlayerObserver::default(); arena.num_cars()];
                reset_kickoff(&mut arena, &mut car_observers);
                let players = match arena.to_rlbot_players(&match_config) {
                    Ok(players) => players,
                    Err(error) => {
                        let reason = format!("Cannot convert the initial players: {error}");
                        self.reject_match(&reason).await?;
                        return Ok(ControlFlow::Continue(()));
                    }
                };

                compatibility::warn(&match_config);

                let settings = match_config.mutators.as_deref();
                let match_length =
                    settings.map_or(flat::MatchLengthMutator::FiveMinutes, |m| m.match_length);
                let game_speed = settings.map_or(1.0, |m| mutators::game_speed(m.game_speed));

                let capability = PlaybackCapability::new(slots.bots != 0, slots.human.is_some());
                self.slots = slots;
                self.countdown_start = None;
                self.clock = MatchClock::new(match_length);
                self.playback = Playback::new(capability, self.lockstep);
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
                self.stall.reset();
                self.viewer_diag.reset();

                self.car_observers = car_observers;

                // `clear_match` removed the previous viewer attachment.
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
                if !self.headless && self.slots.human.is_some() && !arena.is_vis_enabled() {
                    eprintln!("The human car has no viewer input. Its controls will stay neutral.");
                }

                self.state.boost_pads = (0..arena.num_boost_pads())
                    .map(|index| boost_pad_state(&arena, index))
                    .collect();
                self.state.balls = vec![ball_info(&arena)];
                self.state.tiles = tile_damage_levels(&arena);
                self.state.players = players;

                let field_info = field_info(&arena);
                self.arena = Some(arena);
                self.configure_viewer();
                self.match_config = Some(match_config);
                self.connection.send_packet(field_info).await?;
                if let Some(seed) = self.seed {
                    eprintln!("Simulation RNG seed: {seed}");
                }
            }
            flat::InterfaceMessage::DesiredGameState(desired) => {
                let was_able = self.can_wait_for_inputs();
                if let (Some(arena), Some(config)) = (&mut self.arena, &self.match_config) {
                    let match_gravity_z = config
                        .mutators
                        .as_deref()
                        .map_or(GRAVITY_Z, |m| mutators::gravity_z(m.gravity));
                    state_setting::apply(arena, &desired, match_gravity_z, |index| {
                        self.car_observers[index].boost_was_set()
                    });
                    self.state.refresh(arena, config, &self.car_observers)?;
                    if let Some(speed) = desired
                        .match_info
                        .as_deref()
                        .and_then(|info| info.game_speed)
                        .map(|speed| speed.val)
                    {
                        self.playback.set_game_speed(speed);
                        self.state.match_info.game_speed = self.playback.speed().unwrap_or(1.0);
                        self.update_stall_capability(was_able);
                        self.update_hud();
                    }
                }
            }
            flat::InterfaceMessage::SetLoadout(request) => {
                if let (Some(arena), Some(config)) = (&mut self.arena, &mut self.match_config) {
                    match loadout::apply(arena, config, &request) {
                        Ok(_) => self.state.refresh(arena, config, &self.car_observers)?,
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
                    return Ok(ControlFlow::Continue(()));
                };

                let Some(bit) = 1_u64.checked_shl(input.player_index) else {
                    return Ok(ControlFlow::Continue(()));
                };
                let index = input.player_index as usize;
                if index >= arena.num_cars() || self.slots.bots & bit == 0 {
                    return Ok(ControlFlow::Continue(()));
                }
                arena.set_car_controls(index, car_controls(input.controller_state));
                self.slots.received |= bit;
                if self.stall_waiting && self.slots.received == self.slots.bots {
                    self.stall_waiting = false;
                    self.stall.reset();
                }
            }
            flat::InterfaceMessage::DisconnectSignal(_) => {
                return Ok(ControlFlow::Break(()));
            }
            flat::InterfaceMessage::StartCommand(_) => {
                // Core sends this command when every agent is ready.
                let Some(match_config) = self.match_config.as_deref() else {
                    return Ok(ControlFlow::Continue(()));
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

                self.lockstep_speed.reset();
                self.stall.reset();
                self.stall_waiting = false;

                if self.first_tick_pending && self.waits_for_inputs() && self.slots.bots != 0 {
                    // Bots need the first game packet before they can send input.
                    self.step().await?;
                }
            }
            flat::InterfaceMessage::StopCommand(cmd) => {
                if cmd.shutdown_server {
                    return Ok(ControlFlow::Break(()));
                }

                self.clear_match(flat::MatchPhase::Ended);
            }
            _ => {}
        }

        Ok(ControlFlow::Continue(()))
    }

    /// Remove all match state. Keep the connection and the CLI options.
    fn clear_match(&mut self, phase: flat::MatchPhase) {
        self.arena = None;
        self.match_config = None;
        self.car_observers.clear();
        self.slots = PlayerSlots::default();
        self.countdown_start = None;
        self.clock = MatchClock::default();
        self.hud = None;
        self.render_groups = None;
        self.playback = Playback::new(PlaybackCapability::new(false, false), false);
        self.lockstep_speed.reset();
        self.stall.reset();
        self.stall_waiting = false;
        self.viewer_diag.reset();
        self.first_tick_pending = true;

        self.state.match_info.match_phase = phase;
        self.state.match_info.frame_num = 0;
        self.state.match_info.seconds_elapsed = 0.0;
        self.state.match_info.game_time_remaining = 0.0;
        self.state.match_info.game_speed = 1.0;
        self.state.match_info.is_overtime = false;
        self.state.match_info.is_unlimited_time = false;
        self.state.match_info.last_spectated = u32::MAX;
        self.state.players.clear();
        self.state.balls.clear();
        self.state.boost_pads.clear();
        self.state.tiles.clear();
        for team in &mut self.state.teams {
            team.score = 0;
        }
    }

    /// Send one rejection reply and stay idle.
    ///
    /// The configuration handler clears the previous match before it calls
    /// this function.
    async fn reject_match(&mut self, reason: &str) -> Result<(), RLBotError> {
        eprintln!("Cannot start the match: {reason}");
        let payload = match_rejection::encode(reason);
        self.connection.send_payload(&payload).await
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
            && (self.first_tick_pending || self.slots.received == self.slots.bots)
    }

    /// Return true while the loop can wait for bot input in the current phase.
    fn can_wait_for_inputs(&self) -> bool {
        self.waits_for_inputs()
            && self.arena.is_some()
            && self.match_config.is_some()
            && self.is_playing()
            && !self.playback.is_paused()
            && self.slots.bots != 0
            && !self.first_tick_pending
    }

    fn missing_inputs(&self) -> u64 {
        self.slots.bots & !self.slots.received
    }

    /// Start a wait timer when the loop enters a missing-input wait.
    fn refresh_stall_wait(&mut self) {
        if !self.can_wait_for_inputs() {
            if self.stall_waiting {
                self.stall_waiting = false;
                self.stall.reset();
            }
            return;
        }

        let missing = self.missing_inputs();
        if missing == 0 {
            if self.stall_waiting {
                self.stall_waiting = false;
                self.stall.reset();
            }
            return;
        }

        self.stall_waiting = true;
        let Some(config) = self.match_config.as_deref() else {
            return;
        };
        let _ = self.stall.poll(Instant::now(), true, missing, config);
    }

    /// Report a due stall notice. The run loop calls this only for a wait.
    fn report_stall(&mut self) {
        if !self.stall_waiting {
            return;
        }
        let missing = self.missing_inputs();
        if missing == 0 {
            self.stall_waiting = false;
            self.stall.reset();
            return;
        }

        let Some(config) = self.match_config.as_deref() else {
            self.stall_waiting = false;
            self.stall.reset();
            return;
        };
        if let Some(report) = self.stall.poll(Instant::now(), true, missing, config) {
            eprintln!("{report}");
        }
    }

    /// Reset the wait timer only when the waiting capability changes.
    fn update_stall_capability(&mut self, was_able: bool) {
        if was_able == self.can_wait_for_inputs() {
            return;
        }
        self.stall.reset();
        self.stall_waiting = false;
        self.refresh_stall_wait();
    }

    fn viewer_poll_enabled(&self) -> bool {
        self.arena.as_ref().is_some_and(Arena::is_vis_enabled)
    }

    fn poll_viewer_diagnostics(&mut self, polls: &mut u32) {
        if self.headless {
            return;
        }
        *polls = polls.wrapping_add(1);
        if *polls < VIEWER_DIAGNOSTIC_POLLS {
            return;
        }
        *polls = 0;

        let diagnostics = self
            .arena
            .as_ref()
            .and_then(|arena| arena.vis_diagnostics());
        // Keep the sender error for the match. Clearing it would make the
        // diagnostics module forget the reported value and repeat an identical
        // error. The sender can also record a new error during this call.
        for event in self.viewer_diag.poll(diagnostics) {
            eprintln!("{event}");
            if self.slots.human.is_some() {
                match event {
                    ViewerEvent::Starting => {
                        eprintln!("The human car controls are neutral until the viewer connects.")
                    }
                    ViewerEvent::Disconnected => eprintln!(
                        "The human car controls are neutral while the viewer is disconnected."
                    ),
                    _ => {}
                }
            }
        }
    }

    pub async fn run(&mut self) -> Result<(), GameError> {
        let mut tick_timer = sleep(Duration::from_secs_f64(Self::DT));
        let mut viewer_poll = interval(Duration::from_millis(16));
        viewer_poll.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut stall_poll = interval(STALL_POLL_INTERVAL);
        stall_poll.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut viewer_diagnostic_polls = 0_u32;

        loop {
            let period = self.tick_period();
            let was_paused = self.playback.is_paused();
            select! {
                biased;
                _ = viewer_poll.tick(), if self.viewer_poll_enabled() => {
                    self.poll_viewer_actions().await?;
                    self.poll_viewer_diagnostics(&mut viewer_diagnostic_polls);
                }
                _ = stall_poll.tick(), if self.stall_waiting => {
                    self.report_stall();
                }
                () = async {
                    if period.is_some() {
                        (&mut tick_timer).await;
                    }
                }, if self.can_step() => {
                    if let Some(period) = period {
                        tick_timer.reset(Instant::now() + period);
                    }
                    self.step().await?;
                }
                result = self.connection.recv_packet() => {
                    let msg = result?;
                    if self.handle_interface_msg(msg).await? == ControlFlow::Break(()) {
                        return Ok(());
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

fn create_arena(
    config: &mut flat::MatchConfiguration,
    seed: Option<u64>,
) -> Result<(Arena, PlayerSlots), String> {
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
    if let Some(seed) = seed {
        arena_config = arena_config.with_rng_seed(seed);
    }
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

#[cfg(test)]
mod tests {
    use std::{net::Ipv6Addr, time::Duration};

    use rlbot_flat::{flat, planus::ReadAsRoot};
    use tokio::{
        io::AsyncReadExt,
        net::{TcpListener, TcpStream},
    };
    use tokio_hrtime::sleep;

    use super::*;

    const MAX_SPEED: &str = "rlbotsim.max_speed";

    /// Create a game state that uses a local socket as RLBot Core.
    async fn connected_game() -> (GameState, TcpStream) {
        crate::meshes::init(true).expect("Cannot load the embedded collision meshes");

        let listener = TcpListener::bind((Ipv6Addr::LOCALHOST, 0))
            .await
            .expect("Cannot bind the test listener");
        let port = listener.local_addr().expect("No local address").port();
        let args = CliArgs {
            headless: true,
            viewer_addr: None,
            lockstep: false,
            seed: Some(0),
            rlbot_port: port,
            meshes: None,
            debug_mesh_init: false,
        };
        let game = GameState::new(args)
            .await
            .expect("Cannot create the game state");
        let (peer, _) = listener
            .accept()
            .await
            .expect("Cannot accept the connection");
        peer.set_nodelay(true).expect("Cannot set TCP_NODELAY");
        (game, peer)
    }

    fn bot(player_id: i32, team: u32) -> flat::PlayerConfiguration {
        flat::PlayerConfiguration {
            player_id,
            team,
            variety: flat::PlayerClass::CustomBot(Box::default()),
        }
    }

    fn match_config() -> flat::MatchConfiguration {
        flat::MatchConfiguration {
            game_mode: flat::GameMode::Soccar,
            player_configurations: vec![bot(0, 0), bot(1, 1)],
            instant_start: true,
            ..flat::MatchConfiguration::default()
        }
    }

    async fn configure_match(game: &mut GameState) {
        let _ = game
            .handle_interface_msg(flat::InterfaceMessage::MatchConfiguration(Box::new(
                match_config(),
            )))
            .await
            .expect("Cannot configure the match");
    }

    async fn start_match(game: &mut GameState) {
        let _ = game
            .handle_interface_msg(flat::InterfaceMessage::StartCommand(Box::default()))
            .await
            .expect("Cannot start the match");
    }

    async fn send_input(game: &mut GameState, player_index: u32) {
        let _ = game
            .handle_interface_msg(flat::InterfaceMessage::PlayerInput(Box::new(
                flat::PlayerInput {
                    player_index,
                    controller_state: flat::ControllerState::default(),
                },
            )))
            .await
            .expect("Cannot send the player input");
    }

    fn set_uncapped(game: &mut GameState) {
        let mut phase = game.state.match_info.match_phase;
        game.playback.apply(MAX_SPEED, &mut phase);
        assert_eq!(
            game.playback.speed(),
            None,
            "Max must select uncapped speed"
        );
    }

    async fn recv_core(stream: &mut TcpStream) -> flat::CoreMessage {
        let len = stream
            .read_u16()
            .await
            .expect("Cannot read the Core packet length");
        let mut payload = vec![0; usize::from(len)];
        stream
            .read_exact(&mut payload)
            .await
            .expect("Cannot read the Core packet body");
        flat::CorePacket::try_from(
            flat::CorePacketRef::read_as_root(&payload).expect("Cannot parse the Core packet"),
        )
        .expect("Cannot convert the Core packet")
        .message
    }

    async fn recv_core_within(stream: &mut TcpStream) -> flat::CoreMessage {
        tokio::select! {
            message = recv_core(stream) => message,
            () = sleep(Duration::from_secs(5)) => panic!("The backend did not send a packet"),
        }
    }

    async fn recv_game_packet(stream: &mut TcpStream) -> flat::GamePacket {
        let flat::CoreMessage::GamePacket(packet) = recv_core_within(stream).await else {
            panic!("Expected a game packet");
        };
        *packet
    }

    async fn assert_no_packet(stream: &mut TcpStream) {
        tokio::select! {
            _ = recv_core(stream) => panic!("The backend published an unexpected packet"),
            () = sleep(Duration::from_millis(50)) => {}
        }
    }

    #[tokio::test]
    async fn capped_start_then_max_bootstraps_one_tick() {
        let (mut game, mut peer) = connected_game().await;

        // The configuration publishes field info and no game packet.
        configure_match(&mut game).await;
        let flat::CoreMessage::FieldInfo(field) = recv_core_within(&mut peer).await else {
            panic!("Expected field info after the match configuration");
        };
        assert_eq!(field.goals.len(), 2);
        assert!(field.tiles.is_empty());

        // Capped playback starts the match without publishing a frame.
        start_match(&mut game).await;
        assert_eq!(game.playback.speed(), Some(1.0));
        assert_eq!(game.state.match_info.frame_num, 0);
        assert!(game.first_tick_pending);
        assert_no_packet(&mut peer).await;

        // Max before the first frame publishes kickoff frame 1 without input.
        set_uncapped(&mut game);
        assert!(
            game.can_step(),
            "the first uncapped tick must run without bot input"
        );
        game.step().await.expect("Cannot run the first tick");
        let first = recv_game_packet(&mut peer).await;
        assert_eq!(first.match_info.frame_num, 1);
        assert_eq!(first.match_info.match_phase, flat::MatchPhase::Kickoff);
        assert_eq!(first.players.len(), 2);
        assert_eq!(first.boost_pads.len(), field.boost_pads.len());
        assert!(!game.first_tick_pending);

        // A repeated Start must not bypass the input gate after frame 1.
        start_match(&mut game).await;
        assert!(!game.can_step(), "a repeated Start must not step");
        assert_no_packet(&mut peer).await;

        // Later ticks need every bot input.
        send_input(&mut game, 0).await;
        assert!(!game.can_step(), "one bot is not enough");
        assert_no_packet(&mut peer).await;
        send_input(&mut game, 1).await;
        assert!(game.can_step(), "every bot input allows a tick");
        game.step().await.expect("Cannot run the second tick");
        let second = recv_game_packet(&mut peer).await;
        assert_eq!(second.match_info.frame_num, 2);

        // A new match publishes new field info and bootstraps again.
        configure_match(&mut game).await;
        assert!(matches!(
            recv_core_within(&mut peer).await,
            flat::CoreMessage::FieldInfo(_)
        ));
        assert!(game.first_tick_pending);
        assert_eq!(game.state.match_info.frame_num, 0);
        start_match(&mut game).await;
        assert_no_packet(&mut peer).await;
        set_uncapped(&mut game);
        assert!(game.can_step(), "a new match must bootstrap its first tick");
        game.step().await.expect("Cannot run the new first tick");
        let first = recv_game_packet(&mut peer).await;
        assert_eq!(first.match_info.frame_num, 1);

        // A stop clears the match and resets the invariant.
        let _ = game
            .handle_interface_msg(flat::InterfaceMessage::StopCommand(Box::new(
                flat::StopCommand {
                    shutdown_server: false,
                },
            )))
            .await
            .expect("Cannot stop the match");
        assert!(game.first_tick_pending);
        assert_eq!(game.state.match_info.match_phase, flat::MatchPhase::Ended);
        assert!(!game.can_step());
    }
}
