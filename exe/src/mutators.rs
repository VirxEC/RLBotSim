//! Map RLBot mutator settings to a RocketSim `MutatorConfig` for a game mode.
//!
//! The values follow the Rocket League game files. Low gravity is 0.5x,
//! high gravity is 1.75x, and super high gravity is 5x. Ball max speed
//! scales are 0.25x, 1.5x, and 2.5x. Ball size scales are 0.75x, 1.3x,
//! 1.5x, and 2.25x. Boost recharge is 6.66 boost/s after a 2 s delay, or
//! 16.66 boost/s after a 2 s delay.
//!
//! Each result starts from the mode's RocketSim defaults. Settings with no
//! RocketSim equivalent keep those defaults: ball type (shape), ball weight
//! (car-ball bounciness), ball bounciness (restitution), and the
//! on-ball-contact demolition rules.
//!
//! Sources: <https://rl.source.gs/mutators/> and
//! <https://wiki.rlbot.org/v5/botmaking/useful-game-values/>.

use rlbot_flat::flat::{
    self, BallMaxSpeedMutator, BallSizeMutator, BoostAmountMutator, BoostStrengthMutator,
    DemolishMutator, GameSpeedMutator, GravityMutator, MaxScoreMutator, RespawnTimeMutator,
};
use rocketsim::{
    DemoMode, GameMode, MutatorConfig,
    consts::{self, GRAVITY_Z},
};

/// Slo-Mo game speed from the game files.
const SLOW_MOTION_SPEED: f32 = 0.65;
/// Time Warp is a local ball effect, not a constant multiplier.
const TIME_WARP_SPEED: f32 = 1.0;

/// Ball max speed is a scale of the mode's default speed limit.
const BALL_SPEED_SLOW: f32 = 0.25;
const BALL_SPEED_FAST: f32 = 1.5;
const BALL_SPEED_SUPER_FAST: f32 = 2.5;

/// Ball size is a scale of the mode's default ball radius.
const BALL_SIZE_SMALL: f32 = 0.75;
const BALL_SIZE_MEDIUM: f32 = 1.3;
const BALL_SIZE_LARGE: f32 = 1.5;
const BALL_SIZE_GIGANTIC: f32 = 2.25;

/// Gravity is a scale of the normal 650 uu/s² downward gravity.
const GRAVITY_LOW: f32 = 0.5;
const GRAVITY_HIGH: f32 = 1.75;
const GRAVITY_SUPER_HIGH: f32 = 5.0;

/// Boost recharge uses a tank fraction per second in the game files.
/// A full tank is 100 boost, so these are 6.66 boost/s and 16.66 boost/s.
const BOOST_RECHARGE_DELAY: f32 = 2.0;
const BOOST_RECHARGE_SLOW: f32 = 0.0666 * 100.0;
const BOOST_RECHARGE_FAST: f32 = 0.1666 * 100.0;

/// The Heatseeker game mode default. RLBot sends no score option for
/// `Unlimited`, so the game uses this mode default.
const HEATSEEKER_MAX_SCORE: u32 = 7;

/// Build a `MutatorConfig` for `mode` from RLBot mutator settings.
///
/// The result starts from `MutatorConfig::new(mode)`, so mode defaults stay
/// in place: Snowday puck mass and radius, Heatseeker infinite boost,
/// Dropshot ball radius and boost recharge, and the per-mode spawn boost
/// amount. This function sets only the fields that have a direct RocketSim
/// equivalent.
#[must_use]
pub fn for_mode(mode: GameMode, settings: &flat::MutatorSettings) -> MutatorConfig {
    let mut config = MutatorConfig::new(mode);

    config.gravity.z = gravity_z(settings.gravity);

    config.ball_max_speed = match settings.ball_max_speed {
        BallMaxSpeedMutator::Default => config.ball_max_speed,
        BallMaxSpeedMutator::Slow => config.ball_max_speed * BALL_SPEED_SLOW,
        BallMaxSpeedMutator::Fast => config.ball_max_speed * BALL_SPEED_FAST,
        BallMaxSpeedMutator::SuperFast => config.ball_max_speed * BALL_SPEED_SUPER_FAST,
    };

    config.ball_radius = consts::ball::get_radius(mode)
        * match settings.ball_size {
            BallSizeMutator::Default => 1.0,
            BallSizeMutator::Small => BALL_SIZE_SMALL,
            BallSizeMutator::Medium => BALL_SIZE_MEDIUM,
            BallSizeMutator::Large => BALL_SIZE_LARGE,
            BallSizeMutator::Gigantic => BALL_SIZE_GIGANTIC,
        };

    apply_boost_amount(&mut config, settings.boost_amount);

    let boost_strength = match settings.boost_strength {
        BoostStrengthMutator::One => 1.0,
        BoostStrengthMutator::OneAndAHalf => 1.5,
        BoostStrengthMutator::Two => 2.0,
        BoostStrengthMutator::Five => 5.0,
        BoostStrengthMutator::Ten => 10.0,
    };
    config.boost_accel_ground *= boost_strength;
    config.boost_accel_air *= boost_strength;

    config.respawn_delay = match settings.respawn_time {
        RespawnTimeMutator::ThreeSeconds => 3.0,
        RespawnTimeMutator::TwoSeconds => 2.0,
        RespawnTimeMutator::OneSecond => 1.0,
        // This option controls the goal reset delay, not the demo respawn.
        RespawnTimeMutator::DisableGoalReset => config.respawn_delay,
    };

    match settings.demolish {
        DemolishMutator::Default => {}
        DemolishMutator::Disabled => config.demo_mode = DemoMode::Disabled,
        DemolishMutator::FriendlyFire => config.enable_team_demos = true,
        DemolishMutator::OnContact => config.demo_mode = DemoMode::OnContact,
        DemolishMutator::OnContactFf => {
            config.demo_mode = DemoMode::OnContact;
            config.enable_team_demos = true;
        }
        // RocketSim has no ball-contact demolition rule.
        DemolishMutator::OnBallContact
        | DemolishMutator::OnBallContactFf
        | DemolishMutator::OnBallContactSilent
        | DemolishMutator::OnBallContactFfSilent => {}
    }

    config
}

pub fn gravity_z(setting: GravityMutator) -> f32 {
    match setting {
        GravityMutator::Default => GRAVITY_Z,
        GravityMutator::Low => GRAVITY_Z * GRAVITY_LOW,
        GravityMutator::High => GRAVITY_Z * GRAVITY_HIGH,
        GravityMutator::SuperHigh => GRAVITY_Z * GRAVITY_SUPER_HIGH,
        // Reverse is not in the current game files. Invert the default.
        GravityMutator::Reverse => -GRAVITY_Z,
    }
}

/// Return the score limit for a game mode when the mutator setting is
/// `Unlimited` or absent.
///
/// Heatseeker is first to seven goals. All other supported modes have no
/// mode default.
const fn default_max_score(game_mode: GameMode) -> Option<u32> {
    match game_mode {
        GameMode::Heatseeker => Some(HEATSEEKER_MAX_SCORE),
        _ => None,
    }
}

/// Return the score limit for `game_mode` and the optional mutator setting.
///
/// `None` and `MaxScoreMutator::Unlimited` use the mode default. RLBot maps
/// `Unlimited` to no game option, so Heatseeker keeps its seven-goal default.
#[must_use]
pub const fn max_score_for(game_mode: GameMode, setting: Option<MaxScoreMutator>) -> Option<u32> {
    match setting {
        Some(MaxScoreMutator::Unlimited) | None => default_max_score(game_mode),
        Some(setting) => max_score(setting),
    }
}

pub const fn max_score(setting: MaxScoreMutator) -> Option<u32> {
    Some(match setting {
        MaxScoreMutator::Unlimited => return None,
        MaxScoreMutator::OneGoal => 1,
        MaxScoreMutator::ThreeGoals => 3,
        MaxScoreMutator::FiveGoals => 5,
        MaxScoreMutator::SevenGoals => 7,
        MaxScoreMutator::TenGoals => 10,
        MaxScoreMutator::TwentyGoals => 20,
        MaxScoreMutator::ThirtyGoals => 30,
        MaxScoreMutator::FortyGoals => 40,
        MaxScoreMutator::FiftyGoals => 50,
        MaxScoreMutator::SixtyGoals => 60,
        MaxScoreMutator::SeventyGoals => 70,
        MaxScoreMutator::EightyGoals => 80,
        MaxScoreMutator::NinetyGoals => 90,
        MaxScoreMutator::HundredGoals => 100,
        MaxScoreMutator::OneHundredFiftyOneGoals => 151,
    })
}

/// Return the constant game speed multiplier for a game speed mutator.
///
/// `SloMo` is 0.65x and `Default` is 1.0. `TimeWarp` is not a constant
/// multiplier: the game applies 0.5x dilation within 400 uu of the ball
/// for 0.5 s, with a 2 s cooldown. This function returns 1.0 for
/// `TimeWarp`, so the caller must handle that effect separately.
#[must_use]
pub fn game_speed(setting: GameSpeedMutator) -> f32 {
    match setting {
        GameSpeedMutator::Default => 1.0,
        GameSpeedMutator::SloMo => SLOW_MOTION_SPEED,
        GameSpeedMutator::TimeWarp => TIME_WARP_SPEED,
    }
}

fn apply_boost_amount(config: &mut MutatorConfig, setting: BoostAmountMutator) {
    match setting {
        // Keep the mode defaults. Dropshot recharges boost by default, and
        // Dropshot also spawns with a full tank.
        BoostAmountMutator::NormalBoost => {}
        BoostAmountMutator::UnlimitedBoost => {
            // A full tank and no drain gives unlimited boost. Disable the
            // Dropshot recharge so the result does not depend on mode defaults.
            config.boost_used_per_second = 0.0;
            config.car_spawn_boost_amount = config.car_max_boost_amount;
            config.recharge_boost_enabled = false;
        }
        BoostAmountMutator::SlowRecharge => {
            // These values override the Dropshot default recharge.
            config.recharge_boost_enabled = true;
            config.recharge_boost_delay = BOOST_RECHARGE_DELAY;
            config.recharge_boost_per_second = BOOST_RECHARGE_SLOW;
        }
        BoostAmountMutator::RapidRecharge => {
            config.recharge_boost_enabled = true;
            config.recharge_boost_delay = BOOST_RECHARGE_DELAY;
            config.recharge_boost_per_second = BOOST_RECHARGE_FAST;
        }
        BoostAmountMutator::NoBoost => {
            // Remove the tank, the spawn amount, both pad sources, and the
            // Dropshot recharge.
            config.car_max_boost_amount = 0.0;
            config.car_spawn_boost_amount = 0.0;
            config.boost_pad_amount_small = 0.0;
            config.boost_pad_amount_big = 0.0;
            config.boost_pads_enabled = false;
            config.recharge_boost_enabled = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heatseeker_unlimited_uses_mode_default() {
        assert_eq!(max_score_for(GameMode::Heatseeker, None), Some(7));
        assert_eq!(
            max_score_for(GameMode::Heatseeker, Some(MaxScoreMutator::Unlimited)),
            Some(7)
        );
        assert_eq!(
            max_score_for(GameMode::Heatseeker, Some(MaxScoreMutator::FiveGoals)),
            Some(5)
        );
    }

    #[test]
    fn other_modes_have_no_default_score_limit() {
        assert_eq!(max_score_for(GameMode::Soccar, None), None);
        assert_eq!(
            max_score_for(GameMode::Soccar, Some(MaxScoreMutator::Unlimited)),
            None
        );
        assert_eq!(
            max_score_for(GameMode::Dropshot, Some(MaxScoreMutator::SevenGoals)),
            Some(7)
        );
    }
}
