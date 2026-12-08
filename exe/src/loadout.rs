//! Basic hitbox-only support for the RLBot `SetLoadout` message.
//!
//! RLBot sends `PlayerLoadout.car_id` as a Rocket League product ID. It is not
//! a hitbox index. [`rlbot_rocketsim::body::car_body_config_for_product_id`]
//! maps the product ID to a RocketSim hitbox family. A `car_id` of zero means
//! Octane (product ID [`OCTANE_PRODUCT_ID`]).
//!
//! RocketSim 0.4.1 has no public setter for a car body. [`apply`] therefore
//! rebuilds the cars from the target index to the end of the roster. The
//! rebuild keeps the car count and the car order, so player and input indices
//! do not move. It restores every car state and keeps the arena and the viewer
//! attached.
//!
//! Limitations:
//!
//! - The rebuild does not restore physics contact history for the rebuilt
//!   cars. The first tick after the change can differ from a continuation
//!   without a body change.
//! - The rebuild does not restore boost-pad sweep history for the rebuilt
//!   cars. A moving car can miss one pad pickup on the first tick.
//! - The viewer reads the car body config from every frame. It needs no
//!   re-attach and no new car-name declaration because the car count and the
//!   car indices do not change.

use rlbot_flat::flat;
use rlbot_rocketsim::body::car_body_config_for_product_id;
use rocketsim::{Arena, CarBodyConfig, CarState, Team};
use thiserror::Error;

/// Product ID that RLBot uses for the Octane body.
pub const OCTANE_PRODUCT_ID: u32 = 23;

/// Result of a successful [`apply`] call.
///
/// The car index is stable. Later cars keep their old indices, so
/// `PlayerObserver` slots stay aligned. This function does not reset any
/// observer history.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AppliedLoadout {
    /// Car and player index that received the new body.
    pub car_index: usize,
    /// Product ID after the Octane default is applied.
    pub product_id: u32,
    /// Body config loaded into the arena.
    pub body: CarBodyConfig,
    /// True when the arena body changed. False when the body was already
    /// current and only the match configuration changed.
    pub body_changed: bool,
}

/// Why a loadout cannot be applied.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum LoadoutError {
    /// The message names a car index that the arena does not have.
    #[error("car index {index} is out of range for {num_cars} cars")]
    CarIndexOutOfRange { index: usize, num_cars: usize },
    /// The match configuration has no player at this car index.
    #[error("car index {index} has no player configuration")]
    MissingPlayerConfiguration { index: usize },
    /// A human player has no loadout slot.
    #[error("car index {index} belongs to a human player")]
    HumanPlayer { index: usize },
    /// The product ID has no known RocketSim hitbox family.
    #[error("unknown car product ID {product_id}")]
    UnknownCarProductId { product_id: u32 },
}

/// Resolve a wire `car_id` to a product ID and a RocketSim body.
///
/// A `car_id` of zero means Octane ([`OCTANE_PRODUCT_ID`]). Use this helper in
/// the initial match setup so the arena and the match configuration use the
/// same normalized product ID.
pub fn resolve_body(car_id: u32) -> Result<(u32, CarBodyConfig), LoadoutError> {
    let product_id = if car_id == 0 {
        OCTANE_PRODUCT_ID
    } else {
        car_id
    };
    let body = car_body_config_for_product_id(product_id)
        .ok_or(LoadoutError::UnknownCarProductId { product_id })?;
    Ok((product_id, body))
}

/// Apply the hitbox from a `SetLoadout` message to one car.
///
/// The function updates `config.player_configurations[index].variety` so that
/// `rlbot-rocketsim` adapter validation accepts the new arena body. It keeps
/// the current team, pose, boost, controls, and jump state.
///
/// The arena car count and indices do not change. The viewer stays attached
/// and car-name indices stay valid. Call this function between simulation
/// ticks.
pub fn apply(
    arena: &mut Arena,
    config: &mut flat::MatchConfiguration,
    loadout: &flat::SetLoadout,
) -> Result<AppliedLoadout, LoadoutError> {
    let index = loadout.index as usize;
    let num_cars = arena.num_cars();
    if index >= num_cars {
        return Err(LoadoutError::CarIndexOutOfRange { index, num_cars });
    }

    let (product_id, body) = resolve_body(loadout.loadout.car_id)?;

    // Validate and update the match configuration before the arena changes.
    // Adapter validation compares the configured product ID with the arena
    // body on every conversion.
    update_config(config, index, product_id)?;

    let body_changed = arena.get_car_info_and_state(index).0.config != body;
    if body_changed {
        let snapshots = (0..num_cars)
            .map(|car_index| {
                let (info, state) = arena.get_car_info_and_state(car_index);
                CarSnapshot {
                    team: info.team,
                    body: info.config,
                    state: *state,
                }
            })
            .collect::<Vec<_>>();
        rebuild_suffix(arena, index, body, &snapshots);
    }

    Ok(AppliedLoadout {
        car_index: index,
        product_id,
        body,
        body_changed,
    })
}

#[derive(Clone, Copy)]
struct CarSnapshot {
    team: Team,
    body: CarBodyConfig,
    state: CarState,
}

/// Replace the body at `index` without moving the cars before it.
///
/// RocketSim removes indices and appends new cars, so the function removes the
/// suffix in reverse order and adds it back in the same order. Every state is
/// then seeded again. This restores bump and demolition references that
/// `Arena::remove_car` rewrites on the cars before the target.
fn rebuild_suffix(arena: &mut Arena, index: usize, body: CarBodyConfig, snapshots: &[CarSnapshot]) {
    let num_cars = snapshots.len();

    // `Arena::add_car` picks a random spawn location and advances the arena
    // random generator. The states overwrite the spawn poses, so keep the
    // generator unchanged.
    let rng = arena.rng.clone();

    for car_index in (index..num_cars).rev() {
        arena.remove_car(car_index);
    }

    // Add the target car first so it keeps its index.
    let added = arena.add_car(snapshots[index].team, body);
    debug_assert_eq!(added, index);
    for (offset, snapshot) in snapshots[index + 1..].iter().enumerate() {
        let added = arena.add_car(snapshot.team, snapshot.body);
        debug_assert_eq!(added, index + 1 + offset);
    }

    arena.rng = rng;

    // Seed every car. Cars before the target were not removed, but
    // `Arena::remove_car` can rewrite their bump and demolition references.
    for (car_index, snapshot) in snapshots.iter().enumerate() {
        arena.seed_car_state(car_index, snapshot.state);
    }
    for car_index in 0..num_cars {
        arena.refresh_car_contacts(car_index);
    }
}

fn update_config(
    config: &mut flat::MatchConfiguration,
    index: usize,
    product_id: u32,
) -> Result<(), LoadoutError> {
    let player = config
        .player_configurations
        .get_mut(index)
        .ok_or(LoadoutError::MissingPlayerConfiguration { index })?;
    let slot = match &mut player.variety {
        flat::PlayerClass::CustomBot(bot) => &mut bot.loadout,
        flat::PlayerClass::PsyonixBot(bot) => &mut bot.loadout,
        flat::PlayerClass::Human(_) => return Err(LoadoutError::HumanPlayer { index }),
    };

    match slot {
        // Keep the existing cosmetic loadout. Only the hitbox product ID is
        // relevant to RocketSim.
        Some(current) => current.car_id = product_id,
        None => {
            *slot = Some(Box::new(flat::PlayerLoadout {
                car_id: product_id,
                ..flat::PlayerLoadout::default()
            }));
        }
    }
    Ok(())
}
