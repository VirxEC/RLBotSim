//! Apply an RLBot `DesiredGameState` to a RocketSim arena.
//!
//! The update is partial. A missing value keeps the current arena value.
//! RocketSim has one ball, so only the first ball state is used.
//! Game speed belongs to playback and is not handled here.

use rlbot_flat::flat;
use rocketsim::{Arena, PhysState, Vec3A};

use crate::conversion::{rotation_from_rlbot, rotation_to_rlbot};

/// A position change at least this large is a far teleport.
/// Far teleports drop stale collision manifolds.
const FAR_TELEPORT_DISTANCE_SQUARED: f32 = 500.0 * 500.0;

pub fn apply(
    arena: &mut Arena,
    desired: &flat::DesiredGameState,
    match_gravity_z: f32,
    mut on_boost_set: impl FnMut(usize),
) {
    let mut far_teleport = false;
    if let Some(ball) = desired.ball_states.first() {
        let before = arena.get_ball_state().phys;
        if let Some(physics) = updated_physics(before, &ball.physics) {
            far_teleport |= is_far_teleport(before.pos, physics.pos);
            arena.edit_ball_state(|ball| {
                ball.phys = physics;
                ball.wake();
            });
        }
    }

    for (index, car) in desired.car_states.iter().take(arena.num_cars()).enumerate() {
        if let Some(boost) = finite(car.boost_amount.as_ref()) {
            let capacity = arena.mutator_config().car_max_boost_amount;
            arena.set_car_boost(index, boost.min(capacity));
            on_boost_set(index);
        }
        let before = arena.get_car_state(index).phys;
        if let Some(physics) = car
            .physics
            .as_deref()
            .and_then(|desired| updated_physics(before, desired))
        {
            arena.edit_car_state(index, |car| car.phys = physics);
            if physics.pos != before.pos || physics.rot_mat != before.rot_mat {
                arena.reset_car_transient_contacts(index);
            }
            far_teleport |= is_far_teleport(before.pos, physics.pos);
        }
    }

    if far_teleport {
        arena.clear_persistent_manifolds();
    }
    if let Some(match_info) = desired.match_info.as_deref() {
        apply_gravity(arena, match_info, match_gravity_z);
    }
}

fn is_far_teleport(from: Vec3A, to: Vec3A) -> bool {
    from.distance_squared(to) >= FAR_TELEPORT_DISTANCE_SQUARED
}

fn updated_physics(before: PhysState, desired: &flat::DesiredPhysics) -> Option<PhysState> {
    let mut after = before;
    apply_partial_vec3(&mut after.pos, desired.location.as_deref());
    apply_partial_vec3(&mut after.vel, desired.velocity.as_deref());
    apply_partial_vec3(&mut after.ang_vel, desired.angular_velocity.as_deref());
    if let Some(rotation) = desired.rotation.as_deref() {
        let pitch = finite(rotation.pitch.as_ref());
        let yaw = finite(rotation.yaw.as_ref());
        let roll = finite(rotation.roll.as_ref());
        if pitch.is_some() || yaw.is_some() || roll.is_some() {
            let current = rotation_to_rlbot(before.rot_mat);
            after.rot_mat = rotation_from_rlbot(flat::Rotator {
                pitch: pitch.unwrap_or(current.pitch),
                yaw: yaw.unwrap_or(current.yaw),
                roll: roll.unwrap_or(current.roll),
            });
        }
    }
    (after != before).then_some(after)
}

fn apply_gravity(arena: &mut Arena, desired: &flat::DesiredMatchInfo, match_gravity_z: f32) {
    let Some(value) = finite(desired.world_gravity_z.as_ref()) else {
        return;
    };

    // Zero restores the gravity from the match configuration.
    let gravity_z = if value == 0.0 { match_gravity_z } else { value };
    let mut mutators = *arena.mutator_config();
    if mutators.gravity.z == gravity_z {
        return;
    }

    mutators.gravity.z = gravity_z;
    arena.set_mutator_config(mutators);
}

fn apply_partial_vec3(target: &mut Vec3A, partial: Option<&flat::Vector3Partial>) {
    if let Some(partial) = partial {
        target.x = finite(partial.x.as_ref()).unwrap_or(target.x);
        target.y = finite(partial.y.as_ref()).unwrap_or(target.y);
        target.z = finite(partial.z.as_ref()).unwrap_or(target.z);
    }
}

fn finite(value: Option<&flat::Float>) -> Option<f32> {
    value
        .map(|value| value.val)
        .filter(|value| value.is_finite())
}
