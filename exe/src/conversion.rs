use rlbot_flat::{flat, glam::EulerRot};
use rlbot_rocketsim::{
    CarConversionHistory,
    to_rlbot::{ToRlbotError, car_to_player_info, car_to_player_info_with_observation},
};
use rocketsim::{
    Arena, ArenaEvent, CarControls, PhysState, Team, Vec3A,
    consts::{TICK_TIME, ball, goal},
    rlbot::v5::CarObserver,
};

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

pub fn reset_kickoff(arena: &mut Arena, observers: &mut [CarObserver]) {
    arena.reset_to_random_kickoff(None);
    observers.fill(CarObserver::new());
}

fn refresh_player(
    player: &mut flat::PlayerInfo,
    arena: &Arena,
    config: &flat::PlayerConfiguration,
    observer: &CarObserver,
    index: usize,
) -> Result<(), ToRlbotError> {
    let (info, state) = arena.get_car_info_and_state(index);
    let mut next = match car_to_player_info_with_observation(
        info,
        state,
        config,
        CarConversionHistory::default(),
        observer.read(),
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
        match_length: u32,
        observers: &mut [CarObserver],
    ) -> Result<(), ToRlbotError>;
}

impl GamePacketExt for flat::GamePacket {
    fn step(
        &mut self,
        arena: &mut Arena,
        match_config: &flat::MatchConfiguration,
        match_length: u32,
        observers: &mut [CarObserver],
    ) -> Result<(), ToRlbotError> {
        let events = arena.step_tick();

        self.match_info.frame_num += 1;
        self.match_info.seconds_elapsed = self.match_info.frame_num as f32 * TICK_TIME;

        for event in events {
            match event {
                ArenaEvent::CarHitBall(info) => {
                    let player = &mut self.players[info.car_idx];
                    player.latest_touch = Some(Box::new(flat::Touch {
                        ball_index: 0,
                        location: info.contact_point.into(),
                        normal: info.extra_hit_vel.into(),
                        game_seconds: self.match_info.seconds_elapsed,
                    }));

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

        if match_length == 0 {
            // unlimited length match, count up
            self.match_info.game_time_remaining = self.match_info.seconds_elapsed;
        } else if match_length > self.match_info.frame_num {
            // count down to the end
            self.match_info.game_time_remaining =
                (match_length - self.match_info.frame_num) as f32 * TICK_TIME;
        } else if match_length == self.match_info.frame_num {
            self.match_info.game_time_remaining = 0.0;

            if self.teams[0].score == self.teams[1].score {
                // if the score is tied, go into overtime instead of ending the match
                println!("Overtime!");
                self.match_info.is_overtime = true;
                reset_kickoff(arena, observers);
                self.match_info.match_phase = if match_config.instant_start {
                    flat::MatchPhase::Kickoff
                } else {
                    flat::MatchPhase::Countdown
                };
            } else {
                // otherwise, end the match
                let winning_team = if self.teams[0].score > self.teams[1].score {
                    Team::Blue
                } else {
                    Team::Orange
                };
                println!("The match is over! {winning_team:?} won!");
                self.match_info.match_phase = flat::MatchPhase::Ended;
            }
        } else {
            // we're in overtime, count up
            self.match_info.is_overtime = true;
            self.match_info.game_time_remaining =
                (self.match_info.frame_num - match_length) as f32 * TICK_TIME;
        }

        if arena.is_ball_scored() {
            let team_scored = usize::from(arena.get_ball_state().pos.y.is_sign_negative());
            self.teams[team_scored].score += 1;

            let minutes_remaining = (self.match_info.game_time_remaining / 60.0) as u32;
            let seconds_remaining = (self.match_info.game_time_remaining % 60.0) as u32;

            println!(
                "{:?} team scored @ {minutes_remaining}:{seconds_remaining:02}! It is now {}:{}",
                Team::ALL[team_scored],
                self.teams[0].score,
                self.teams[1].score
            );

            if self.match_info.is_overtime {
                // end the match immediately if we're in overtime
                println!("That was overtime, and the game is over!");
                self.match_info.match_phase = flat::MatchPhase::Ended;
            } else {
                reset_kickoff(arena, observers);
                self.match_info.match_phase = if match_config.instant_start {
                    flat::MatchPhase::Kickoff
                } else {
                    flat::MatchPhase::Countdown
                };
            }
        }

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
