use std::sync::OnceLock;

use rlbot_flat::{flat, glam::EulerRot};
use rlbot_rocketsim::{
    CarConversionHistory,
    to_rlbot::{ToRlbotError, car_to_player_info, car_to_player_info_with_observation},
};
use rocketsim::{
    Arena, ArenaEvent, CarControls, CarState, GameMode, Mat3A, MutatorConfig, PhysState, Team,
    TileDamageState, TileStates, Vec3A,
    consts::{TICK_TIME, ball, dropshot, goal, heatseeker, quantize::POS_SCALE, snowday},
    rlbot::v5::CarObserver,
};

use crate::{match_clock::MatchClock, mutators};

pub fn car_controls(input: flat::ControllerState) -> CarControls {
    CarControls {
        throttle: input.throttle,
        steer: input.steer,
        pitch: input.pitch,
        yaw: input.yaw,
        roll: input.roll,
        jump: input.jump,
        boost: input.boost,
        handbrake: input.handbrake,
    }
}

pub fn rotation_from_rlbot(rotation: flat::Rotator) -> Mat3A {
    Mat3A::from_euler(EulerRot::ZYX, rotation.yaw, -rotation.pitch, -rotation.roll)
}

pub fn rotation_to_rlbot(rotation: Mat3A) -> flat::Rotator {
    // RLBot negates pitch and roll relative to glam's ZYX convention.
    let (yaw, pitch, roll) = rotation.to_euler(EulerRot::ZYX);
    flat::Rotator {
        pitch: -pitch,
        yaw,
        roll: -roll,
    }
}

fn ball_physics(state: PhysState) -> flat::Physics {
    flat::Physics {
        location: state.pos.into(),
        rotation: rotation_to_rlbot(state.rot_mat),
        velocity: state.vel.into(),
        angular_velocity: state.ang_vel.into(),
    }
}

/// Ball collision shape for `arena`.
///
/// Snowday uses a cylinder. All other modes use a sphere.
fn ball_shape(arena: &Arena) -> flat::CollisionShape {
    ball_shape_for(arena.game_mode(), arena.mutator_config().ball_radius)
}

fn ball_shape_for(game_mode: GameMode, radius: f32) -> flat::CollisionShape {
    if game_mode == GameMode::Snowday {
        flat::CollisionShape::CylinderShape(Box::new(flat::CylinderShape {
            diameter: 2.0 * radius,
            // RocketSim keeps the puck height fixed when the ball size changes.
            height: snowday::PUCK_HEIGHT,
        }))
    } else {
        flat::CollisionShape::SphereShape(Box::new(flat::SphereShape {
            diameter: 2.0 * radius,
        }))
    }
}

/// Dropshot charge level for the RLBot protocol.
///
/// Returns `-1` outside Dropshot. In Dropshot it returns `0` for no charge,
/// `1` for charged, and `2` for supercharged.
fn ball_charge_level(arena: &Arena) -> i32 {
    ball_charge_level_for(
        arena.game_mode(),
        arena.get_ball_state().ds_info.charge_level,
    )
}

fn ball_charge_level_for(game_mode: GameMode, charge_level: u8) -> i32 {
    if game_mode != GameMode::Dropshot {
        return -1;
    }
    // RocketSim uses 1..=3 for the tile damage radius. RLBot uses 0..=2.
    i32::from(charge_level).clamp(1, 3) - 1
}

/// Heatseeker target speed for the RLBot protocol.
///
/// Returns `0` outside Heatseeker. In Heatseeker it returns the current
/// target homing speed, including the initial serve speed at kickoff.
fn ball_target_speed(arena: &Arena) -> f32 {
    ball_target_speed_for(
        arena.game_mode(),
        arena.get_ball_state().hs_info.cur_target_speed,
    )
}

fn ball_target_speed_for(game_mode: GameMode, target_speed: f32) -> f32 {
    if game_mode == GameMode::Heatseeker {
        target_speed
    } else {
        0.0
    }
}

pub fn ball_info(arena: &Arena) -> flat::BallInfo {
    flat::BallInfo {
        physics: ball_physics(arena.get_ball_state().phys),
        shape: ball_shape(arena),
        charge_level: ball_charge_level(arena),
        target_speed: ball_target_speed(arena),
    }
}

fn boost_pad_state_from(
    state: &rocketsim::BoostPadState,
    is_big: bool,
    mutators: &MutatorConfig,
) -> flat::BoostPadState {
    let max_cooldown = if is_big {
        mutators.boost_pad_cooldown_big
    } else {
        mutators.boost_pad_cooldown_small
    };
    let is_active = state.is_active();
    flat::BoostPadState {
        is_active,
        // RLBot reports seconds since pickup, but RocketSim reports cooldown remaining.
        // Active pads must report 0, not the full cooldown.
        timer: if is_active {
            0.0
        } else {
            (max_cooldown - state.cooldown).max(0.0)
        },
    }
}

pub fn boost_pad_state(arena: &Arena, index: usize) -> flat::BoostPadState {
    let mutators = arena.mutator_config();
    if !mutators.boost_pads_enabled {
        return flat::BoostPadState {
            is_active: false,
            timer: 0.0,
        };
    }
    let state = arena.get_boost_pad_state(index);
    let is_big = arena.get_boost_pad_config(index).is_big;
    boost_pad_state_from(&state, is_big, mutators)
}

fn soccar_goal_info(team: Team) -> flat::GoalInfo {
    flat::GoalInfo {
        team_num: team as i32,
        location: goal::get_goal_face_center(team).into(),
        direction: if team == Team::Blue {
            Vec3A::Y
        } else {
            Vec3A::NEG_Y
        }
        .into(),
        // RLBot goal width and height are full dimensions, not half extents.
        width: 2.0 * goal::SOCCAR_GOAL_HALF_WIDTH,
        height: goal::SOCCAR_GOAL_HEIGHT,
    }
}

/// Hoops ring center height in uu.
const HOOPS_RING_CENTER_Z: f32 = 364.0;
/// Hoops ring center distance from the field center in uu.
const HOOPS_RING_CENTER_Y: f32 = 2969.0;
/// Hoops ring radius in uu.
const HOOPS_RING_RADIUS: f32 = 655.0;

fn hoops_goal_info(team: Team) -> flat::GoalInfo {
    // Verified Hoops values: <https://wiki.rlbot.org/v5/botmaking/hoops/>
    // The ring is horizontal. GoalInfo cannot encode a ring. This box uses
    // the ring diameter for width and height and points the opening upwards.
    flat::GoalInfo {
        team_num: team as i32,
        location: Vec3A::new(
            0.0,
            HOOPS_RING_CENTER_Y * team.get_y_dir(),
            HOOPS_RING_CENTER_Z,
        )
        .into(),
        direction: Vec3A::Z.into(),
        width: 2.0 * HOOPS_RING_RADIUS,
        height: 2.0 * HOOPS_RING_RADIUS,
    }
}

fn goal_infos(game_mode: GameMode) -> Vec<flat::GoalInfo> {
    match game_mode {
        GameMode::Soccar | GameMode::Heatseeker | GameMode::Snowday => {
            Team::ALL.into_iter().map(soccar_goal_info).collect()
        }
        GameMode::Hoops => Team::ALL.into_iter().map(hoops_goal_info).collect(),
        // Dropshot scores through the floor, not through goal openings.
        GameMode::Dropshot | GameMode::TheVoid => Vec::new(),
    }
}

/// One Dropshot tile in RLBot scan order (y, then x).
#[derive(Clone, Copy)]
struct TileEntry {
    pos: Vec3A,
    team: Team,

    team_index: usize,
}

fn tile_layout() -> &'static [TileEntry] {
    static LAYOUT: OnceLock<Vec<TileEntry>> = OnceLock::new();
    LAYOUT.get_or_init(build_tile_layout)
}

fn build_tile_layout() -> Vec<TileEntry> {
    let capacity = dropshot::TEAM_AMOUNT as usize * dropshot::NUM_TILES_PER_TEAM;
    let mut tiles = Vec::with_capacity(capacity);
    for team in Team::ALL {
        let sign = team.get_y_dir();
        let mut y = dropshot::TILE_OFFSET_Y;
        let mut team_index = 0;
        for row in 0..dropshot::NUM_TILE_ROWS {
            let tiles_in_row = dropshot::TILES_IN_FIRST_ROW - row;
            let row_width = dropshot::TILE_WIDTH_X * f32::from(tiles_in_row);
            let start_x = -row_width / 2.0 + dropshot::TILE_WIDTH_X / 2.0;
            for column in 0..tiles_in_row {
                let x = start_x + dropshot::TILE_WIDTH_X * f32::from(column);
                tiles.push(TileEntry {
                    pos: Vec3A::new(x * sign, y * sign, 0.0),
                    team,
                    team_index,
                });
                team_index += 1;
            }
            y += dropshot::ROW_OFFSET_Y;
        }
    }
    // The protocol requires scan order, not RocketSim team order.
    tiles.sort_by(|a, b| {
        a.pos
            .y
            .total_cmp(&b.pos.y)
            .then_with(|| a.pos.x.total_cmp(&b.pos.x))
    });
    tiles
}

fn tile_damage_level(state: TileDamageState) -> flat::TileDamageLevel {
    match state {
        TileDamageState::Full => flat::TileDamageLevel::Start,
        TileDamageState::Damaged => flat::TileDamageLevel::Damaged,
        TileDamageState::Broken => flat::TileDamageLevel::Broken,
    }
}

pub fn tile_damage_levels(arena: &Arena) -> Vec<flat::TileDamageLevel> {
    if arena.game_mode() != GameMode::Dropshot {
        return Vec::new();
    }
    tile_layout()
        .iter()
        .map(|tile| {
            tile_damage_level(arena.get_tile_states().get_team_states(tile.team)[tile.team_index])
        })
        .collect()
}

pub fn field_info(arena: &Arena) -> flat::FieldInfo {
    let game_mode = arena.game_mode();
    flat::FieldInfo {
        boost_pads: (0..arena.num_boost_pads())
            .map(|index| {
                let config = arena.get_boost_pad_config(index);
                flat::BoostPad {
                    location: config.pos.into(),
                    is_full_boost: config.is_big,
                }
            })
            .collect(),
        goals: goal_infos(game_mode),
        tiles: if game_mode == GameMode::Dropshot {
            tile_layout()
                .iter()
                .map(|tile| flat::Tile {
                    location: tile.pos.into(),
                    team: tile.team as u32,
                })
                .collect()
        } else {
            Vec::new()
        },
    }
}

#[derive(Clone, Copy, Default)]
pub struct PlayerObserver {
    car: CarObserver,
    double_jump_age: Option<u8>,
    use_physics_boost: bool,
}

impl PlayerObserver {
    fn update(&mut self, state: &CarState, mutators: &MutatorConfig) {
        self.car.update(state, mutators);
        if state.is_demoed {
            self.use_physics_boost = false;
        }
        self.double_jump_age = if state.has_double_jumped && !state.is_demoed {
            Some(self.double_jump_age.map_or(0, |age| age.saturating_add(1)))
        } else {
            None
        };
    }

    pub fn boost_was_set(&mut self) {
        // CarObserver cannot seed its boost history with a scripted amount.
        self.use_physics_boost = true;
    }

    fn conversion_history(&self) -> CarConversionHistory {
        const DOUBLE_JUMP_AIR_STATE_TICKS: u8 = 13;
        CarConversionHistory {
            double_jump_active: self
                .double_jump_age
                .is_some_and(|age| age < DOUBLE_JUMP_AIR_STATE_TICKS),
            // RocketSim starts air_time_since_jump after the hold ends. Do not add the hold again.
            ..CarConversionHistory::default()
        }
    }
}

/// Reset a kickoff with a random Heatseeker serve side.
///
/// After a goal, `step` calls the internal variant with the conceding team so
/// that team serves from its own side.
pub fn reset_kickoff(arena: &mut Arena, observers: &mut [PlayerObserver]) {
    reset_kickoff_for(arena, observers, None);
}

fn reset_kickoff_for(arena: &mut Arena, observers: &mut [PlayerObserver], scored_on: Option<Team>) {
    arena.reset_to_random_kickoff(None);
    let mode = arena.game_mode();
    if mode == GameMode::Heatseeker
        && let Some(team) = scored_on
    {
        let (pos, vel) = heatseeker_serve_state(team);
        arena.edit_ball_state(|state| {
            state.pos = pos;
            state.vel = vel;
            state.ang_vel = Vec3A::ZERO;
        });
    }
    let half_height = if mode == GameMode::Snowday {
        snowday::PUCK_HEIGHT / 2.0
    } else {
        arena.mutator_config().ball_radius
    };
    let height = if mode == GameMode::Heatseeker {
        heatseeker::BALL_START_POS.z + half_height - ball::get_radius(mode)
    } else {
        ball::REST_Z + (half_height - ball::get_radius(GameMode::Soccar))
    };
    let launch_tick = jump_ball_launch_tick(mode);
    if height != ball::REST_Z || launch_tick.is_some() {
        arena.edit_ball_state(|state| {
            state.pos.z = height;
            if let Some(tick) = launch_tick {
                // Suppress the native launch until the match countdown ends.
                state.tick_count_since_kickoff = u64::from(tick + 1);
            }
        });
    }
    if mode == GameMode::Heatseeker {
        // RocketSim gives the serve ball an upward velocity. The RLBot
        // countdown also steps the arena, so hold the ball at the serve pose
        // until the kickoff phase starts.
        arena.sleep_ball();
    }
    observers.fill(PlayerObserver::default());
}

fn jump_ball_launch_tick(mode: GameMode) -> Option<u16> {
    let delay = match mode {
        GameMode::Hoops => ball::HOOPS_LAUNCH_DELAY,
        GameMode::Dropshot => dropshot::BALL_LAUNCH_DELAY,
        _ => return None,
    };
    Some((delay / TICK_TIME).ceil() as u16)
}

fn prepare_jump_ball(arena: &mut Arena, phase: flat::MatchPhase, clock: &MatchClock) {
    if phase != flat::MatchPhase::Kickoff
        || jump_ball_launch_tick(arena.game_mode()) != Some(clock.kickoff_ticks())
    {
        return;
    }
    let ball = arena.get_ball_state();
    if ball.pos.truncate().length_squared() <= 1.0
        && ball.vel.length_squared() <= 1.0
        && ball.ang_vel.length_squared() <= 0.01
    {
        // The native launcher requires exact zeroes. Remove only center-floor drift.
        arena.edit_ball_state(|state| {
            state.pos.x = 0.0;
            state.pos.y = 0.0;
            state.vel = Vec3A::ZERO;
            state.ang_vel = Vec3A::ZERO;
            state.tick_count_since_kickoff = u64::from(clock.kickoff_ticks());
        });
    }
}

/// Serve pose and velocity for `serving_team`.
///
/// The base RocketSim serve is on the Blue side. Orange mirrors the pose
/// through the arena center.
fn heatseeker_serve_state(serving_team: Team) -> (Vec3A, Vec3A) {
    let y_dir = serving_team.get_y_dir();
    let scale = Vec3A::new(y_dir, -y_dir, 1.0);
    (
        heatseeker::BALL_START_POS * scale,
        heatseeker::BALL_START_VEL * scale,
    )
}

/// Serve velocity for a Heatseeker kickoff at `y`.
///
/// The serve y position selects the serving team.
fn heatseeker_serve_velocity(y: f32) -> Vec3A {
    heatseeker_serve_state(Team::from_team_y(y)).1
}

fn prepare_heatseeker_serve(arena: &mut Arena, phase: flat::MatchPhase, clock: &MatchClock) {
    if arena.game_mode() != GameMode::Heatseeker {
        return;
    }

    match phase {
        flat::MatchPhase::Countdown => arena.sleep_ball(),
        flat::MatchPhase::Kickoff if clock.kickoff_ticks() == 0 => {
            let ball = arena.get_ball_state();
            // Do not overwrite a ball that a car already redirected.
            if ball.hs_info.y_target_dir != 0 {
                return;
            }
            let velocity = heatseeker_serve_velocity(ball.pos.y);
            arena.edit_ball_state(|state| {
                state.vel = velocity;
                state.ang_vel = Vec3A::ZERO;
            });
            arena.wake_ball();
        }
        _ => {}
    }
}

fn retained_dropshot_tiles(arena: &Arena, scored_on: Option<Team>) -> Option<TileStates> {
    (arena.game_mode() == GameMode::Dropshot).then(|| {
        let mut tiles = *arena.get_tile_states();
        if let Some(team) = scored_on {
            // Only repair the floor the ball fell through. A scoreless overtime keeps both sides.
            tiles.states[team as usize].fill(TileDamageState::Full);
        }
        tiles
    })
}

fn refresh_player(
    player: &mut flat::PlayerInfo,
    arena: &Arena,
    config: &flat::PlayerConfiguration,
    observer: &PlayerObserver,
    index: usize,
) -> Result<(), ToRlbotError> {
    let (info, state) = arena.get_car_info_and_state(index);
    let mut next = match car_to_player_info_with_observation(
        info,
        state,
        config,
        observer.conversion_history(),
        observer.car.read(),
    ) {
        // Keep the old pose marked as demolished until the new body spawns.
        Err(ToRlbotError::RespawnPhysicsUnavailable { .. }) => {
            car_to_player_info(info, state, config)?
        }
        result => result?,
    };
    let mutators = arena.mutator_config();
    // CarObserver models stock boost drain and does not count passive recharge.
    if !state.is_demoed
        && (observer.use_physics_boost
            || !mutators.boost_pads_enabled
            || mutators.recharge_boost_enabled
            || mutators.boost_used_per_second == 0.0)
    {
        next.boost = state.boost;
    }
    next.score_info = player.score_info;
    next.latest_touch = player.latest_touch.take();
    next.accolades = std::mem::take(&mut player.accolades);
    *player = next;
    Ok(())
}

pub trait GamePacketExt {
    fn step(
        &mut self,
        arena: &mut Arena,
        match_config: &flat::MatchConfiguration,
        clock: &mut MatchClock,
        observers: &mut [PlayerObserver],
    ) -> Result<bool, ToRlbotError>;

    fn refresh(
        &mut self,
        arena: &Arena,
        match_config: &flat::MatchConfiguration,
        observers: &[PlayerObserver],
    ) -> Result<(), ToRlbotError>;
}

impl GamePacketExt for flat::GamePacket {
    fn step(
        &mut self,
        arena: &mut Arena,
        match_config: &flat::MatchConfiguration,
        clock: &mut MatchClock,
        observers: &mut [PlayerObserver],
    ) -> Result<bool, ToRlbotError> {
        let regulation_ended = clock.advance(self.match_info.match_phase);
        prepare_jump_ball(arena, self.match_info.match_phase, clock);
        prepare_heatseeker_serve(arena, self.match_info.match_phase, clock);
        let ball_pos = arena.get_ball_state().pos;
        let events = arena.step_tick();

        self.match_info.frame_num += 1;
        self.match_info.seconds_elapsed = self.match_info.frame_num as f32 * TICK_TIME;

        for event in events {
            match event {
                ArenaEvent::CarHitBall(info) => {
                    // RocketSim snaps the ball's position before contact detection.
                    let center = (ball_pos * POS_SCALE + 0.5).floor() * POS_SCALE.recip();
                    if let Some(normal) = (center - info.contact_point).try_normalize() {
                        self.players[info.car_idx].latest_touch = Some(Box::new(flat::Touch {
                            ball_index: 0,
                            location: info.contact_point.into(),
                            normal: normal.into(),
                            game_seconds: self.match_info.seconds_elapsed,
                        }));
                    }

                    if self.match_info.match_phase == flat::MatchPhase::Kickoff {
                        self.match_info.match_phase = flat::MatchPhase::Active;
                    }
                }
                ArenaEvent::CarHitCar(info) if info.is_demo => {
                    println!(
                        "{} demolished {}",
                        self.players[info.bumper_car_idx].name,
                        self.players[info.victim_car_idx].name
                    );
                    self.players[info.bumper_car_idx].score_info.demolitions += 1;
                }
                _ => {}
            }
        }

        for (index, observer) in observers.iter_mut().enumerate() {
            observer.update(arena.get_car_state(index), arena.mutator_config());
        }

        if clock.advance_kickoff(self.match_info.match_phase) {
            self.match_info.match_phase = flat::MatchPhase::Active;
        }

        let scored_on = arena
            .is_ball_scored()
            .then(|| Team::from_team_y(arena.get_ball_state().pos.y));
        let goal_scored = scored_on.is_some();
        let mut score_limit_reached = false;
        if let Some(team) = scored_on {
            let score = &mut self.teams[team.opposite() as usize].score;
            *score += 1;
            score_limit_reached = mutators::max_score_for(
                arena.game_mode(),
                match_config
                    .mutators
                    .as_deref()
                    .map(|settings| settings.max_score),
            )
            .is_some_and(|limit| *score >= limit);
        }

        // Include any goal on the last tick before deciding the regulation result.
        let match_ended = score_limit_reached
            || (self.match_info.is_overtime && goal_scored)
            || (regulation_ended && self.teams[0].score != self.teams[1].score);
        let restarted_kickoff = !match_ended && (regulation_ended || goal_scored);
        if match_ended {
            self.match_info.match_phase = flat::MatchPhase::Ended;
        } else if restarted_kickoff {
            if regulation_ended {
                self.match_info.is_overtime = true;
                clock.start_overtime();
            }
            let tiles = retained_dropshot_tiles(arena, scored_on);
            reset_kickoff_for(arena, observers, scored_on);
            if let Some(tiles) = tiles {
                arena.set_tile_states(tiles);
            }
            clock.reset_kickoff();
            for player in &mut self.players {
                player.latest_touch = None;
            }
            self.match_info.match_phase = if match_config.instant_start {
                flat::MatchPhase::Kickoff
            } else {
                flat::MatchPhase::Countdown
            };
        }
        self.match_info.game_time_remaining = clock.seconds();
        self.refresh(arena, match_config, observers)?;
        Ok(restarted_kickoff)
    }

    fn refresh(
        &mut self,
        arena: &Arena,
        match_config: &flat::MatchConfiguration,
        observers: &[PlayerObserver],
    ) -> Result<(), ToRlbotError> {
        self.match_info.world_gravity_z = arena.mutator_config().gravity.z;
        self.balls[0].physics = ball_physics(arena.get_ball_state().phys);
        self.balls[0].charge_level = ball_charge_level(arena);
        self.balls[0].target_speed = ball_target_speed(arena);
        if arena.game_mode() == GameMode::Dropshot {
            let tiles = arena.get_tile_states();
            for (damage, entry) in self.tiles.iter_mut().zip(tile_layout()) {
                *damage = tile_damage_level(tiles.get_team_states(entry.team)[entry.team_index]);
            }
        }

        for (index, pad) in self.boost_pads.iter_mut().enumerate() {
            *pad = boost_pad_state(arena, index);
        }

        for (index, (player, observer)) in self.players.iter_mut().zip(observers).enumerate() {
            refresh_player(
                player,
                arena,
                &match_config.player_configurations[index],
                observer,
                index,
            )?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heatseeker_target_speed_is_exported() {
        assert_eq!(ball_target_speed_for(GameMode::Heatseeker, 2900.0), 2900.0);
        assert_eq!(ball_target_speed_for(GameMode::Soccar, 2900.0), 0.0);
        assert_eq!(ball_target_speed_for(GameMode::Snowday, 42.0), 0.0);
    }

    #[test]
    fn heatseeker_serve_state_matches_native_mirror() {
        let (blue_pos, blue_vel) = heatseeker_serve_state(Team::Blue);
        assert_eq!(blue_pos, Vec3A::new(1000.0, -2220.0, 92.75));
        assert_eq!(blue_vel, Vec3A::new(0.0, -65.0, 650.0));

        let (orange_pos, orange_vel) = heatseeker_serve_state(Team::Orange);
        assert_eq!(orange_pos, Vec3A::new(-1000.0, 2220.0, 92.75));
        assert_eq!(orange_vel, Vec3A::new(0.0, 65.0, 650.0));
    }

    #[test]
    fn heatseeker_serve_velocity_follows_the_stored_serve_side() {
        for team in Team::ALL {
            let (pos, vel) = heatseeker_serve_state(team);
            assert_eq!(heatseeker_serve_velocity(pos.y), vel);
        }
    }
}
