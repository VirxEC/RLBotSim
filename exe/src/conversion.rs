use rlbot_flat::{flat, glam::EulerRot};
use rlbot_rocketsim::{
    CarConversionHistory,
    to_rlbot::{ToRlbotError, car_to_player_info, car_to_player_info_with_observation},
};
use rocketsim::{
    Arena, ArenaEvent, CarControls, CarState, MutatorConfig, PhysState, Team, Vec3A,
    consts::{TICK_TIME, ball, goal, quantize::POS_SCALE},
    rlbot::v5::CarObserver,
};

use crate::match_clock::MatchClock;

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

fn ball_physics(state: PhysState) -> flat::Physics {
    // RLBot negates pitch and roll relative to glam's ZYX convention.
    let (yaw, pitch, roll) = state.rot_mat.to_euler(EulerRot::ZYX);
    flat::Physics {
        location: state.pos.into(),
        rotation: flat::Rotator {
            pitch: -pitch,
            yaw,
            roll: -roll,
        },
        velocity: state.vel.into(),
        angular_velocity: state.ang_vel.into(),
    }
}

pub fn ball_info(arena: &Arena) -> flat::BallInfo {
    flat::BallInfo {
        physics: ball_physics(arena.get_ball_state().phys),
        shape: flat::CollisionShape::SphereShape(Box::new(flat::SphereShape {
            diameter: 2.0 * ball::get_radius(arena.game_mode()),
        })),
        charge_level: -1,
        target_speed: 0.0,
    }
}

pub fn boost_pad_state(arena: &Arena, index: usize) -> flat::BoostPadState {
    let state = arena.get_boost_pad_state(index);
    flat::BoostPadState {
        is_active: state.is_active(),
        timer: state.cooldown,
    }
}

pub fn soccar_field_info(arena: &Arena) -> flat::FieldInfo {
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
        goals: Team::ALL
            .into_iter()
            .map(|team| flat::GoalInfo {
                team_num: team as i32,
                location: goal::get_goal_face_center(team).into(),
                direction: if team == Team::Blue {
                    Vec3A::Y
                } else {
                    Vec3A::NEG_Y
                }
                .into(),
                width: goal::SOCCAR_GOAL_HALF_WIDTH,
                height: goal::SOCCAR_GOAL_HEIGHT / 2.0,
            })
            .collect(),
        tiles: Vec::new(),
    }
}

#[derive(Clone, Copy, Default)]
pub struct PlayerObserver {
    car: CarObserver,
    double_jump_age: Option<u8>,
}

impl PlayerObserver {
    fn update(&mut self, state: &CarState, mutators: &MutatorConfig) {
        self.car.update(state, mutators);
        self.double_jump_age = if state.has_double_jumped && !state.is_demoed {
            Some(self.double_jump_age.map_or(0, |age| age.saturating_add(1)))
        } else {
            None
        };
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

pub fn reset_kickoff(arena: &mut Arena, observers: &mut [PlayerObserver]) {
    arena.reset_to_random_kickoff(None);
    observers.fill(PlayerObserver::default());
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
    ) -> Result<(), ToRlbotError>;
}

impl GamePacketExt for flat::GamePacket {
    fn step(
        &mut self,
        arena: &mut Arena,
        match_config: &flat::MatchConfiguration,
        clock: &mut MatchClock,
        observers: &mut [PlayerObserver],
    ) -> Result<(), ToRlbotError> {
        let regulation_ended = clock.advance(self.match_info.match_phase);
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

        let goal_scored = arena.is_ball_scored();
        if goal_scored {
            let team = Team::from_team_y(arena.get_ball_state().pos.y).opposite();
            self.teams[team as usize].score += 1;
        }

        // Include any goal on the last tick before deciding the regulation result.
        let match_ended = (self.match_info.is_overtime && goal_scored)
            || (regulation_ended && self.teams[0].score != self.teams[1].score);
        if match_ended {
            self.match_info.match_phase = flat::MatchPhase::Ended;
        } else if regulation_ended || goal_scored {
            if regulation_ended {
                self.match_info.is_overtime = true;
                clock.start_overtime();
            }
            reset_kickoff(arena, observers);
            self.match_info.match_phase = if match_config.instant_start {
                flat::MatchPhase::Kickoff
            } else {
                flat::MatchPhase::Countdown
            };
        }
        self.match_info.game_time_remaining = clock.seconds();

        self.balls[0].physics = ball_physics(arena.get_ball_state().phys);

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
