//! Compatibility warnings for match settings.
//!
//! [`warn`] reports non-default settings that the simulator ignores and prints
//! the effective fallback for each one. Startup errors are not warnings.

use std::fmt::Write as _;

use rlbot_flat::flat;

/// One setting that the simulator does not apply.
struct Unsupported {
    /// The setting name, for example `mutators.ball_type`.
    setting: &'static str,
    /// The value from the match configuration, formatted for display.
    requested: String,
    /// The value or behavior that the simulator uses instead.
    fallback: String,
}

/// Report unsupported non-default settings from `config` in one message.
///
/// Call this function once, after the arena is valid. The function writes to
/// standard error. It prints nothing when every setting is supported or has
/// the default value.
pub fn warn(config: &flat::MatchConfiguration) {
    let settings = unsupported_settings(config);
    if settings.is_empty() {
        return;
    }

    eprintln!("{}", diagnostic(&settings));
}

/// Collect all unsupported non-default settings in a stable order.
fn unsupported_settings(config: &flat::MatchConfiguration) -> Vec<Unsupported> {
    let mut settings = Vec::new();

    add_match_settings(&mut settings, config);
    if let Some(mutators) = config.mutators.as_deref() {
        add_mutator_settings(&mut settings, config.game_mode, mutators);
    }

    settings
}

fn add_match_settings(settings: &mut Vec<Unsupported>, config: &flat::MatchConfiguration) {
    if let Some((map, arena)) = map_override(config) {
        add(
            settings,
            "game_map_upk",
            format!("\"{map}\""),
            format!("the built-in {} arena ({})", arena.label, arena.default_map),
        );
    }

    if config.existing_match_behavior != flat::ExistingMatchBehavior::Restart {
        add(
            settings,
            "existing_match_behavior",
            format!("{:?}", config.existing_match_behavior),
            "a new match",
        );
    }

    // The simulator path always waits for agents. Zero agents are ready at
    // once, so a missing wait changes nothing.
    if !config.wait_for_agents && has_agents(config) {
        add(
            settings,
            "wait_for_agents",
            "false",
            "Core always waits for all agents",
        );
    }

    if config.auto_save_replay {
        add(settings, "auto_save_replay", "true", "no saved replay");
    }

    if config.freeplay {
        add(settings, "freeplay", "true", "a normal match");
    }

    // `NeverShow` matches the simulator, which has no performance monitor.
    if config.performance_monitor == flat::PerformanceMonitor::AlwaysShow {
        add(
            settings,
            "performance_monitor",
            format!("{:?}", config.performance_monitor),
            "no performance monitor",
        );
    }
}

/// Return true when the config has custom bots or scripts.
fn has_agents(config: &flat::MatchConfiguration) -> bool {
    !config.script_configurations.is_empty()
        || config
            .player_configurations
            .iter()
            .any(|player| matches!(&player.variety, flat::PlayerClass::CustomBot(_)))
}

fn add_mutator_settings(
    settings: &mut Vec<Unsupported>,
    game_mode: flat::GameMode,
    mutators: &flat::MutatorSettings,
) {
    add_if_not(
        settings,
        "mutators.multi_ball",
        mutators.multi_ball,
        flat::MultiBallMutator::One,
        "one ball",
    );
    add_if_not(
        settings,
        "mutators.overtime",
        mutators.overtime,
        flat::OvertimeMutator::Unlimited,
        "unlimited overtime (next goal wins)",
    );
    add_if_not(
        settings,
        "mutators.series_length",
        mutators.series_length,
        flat::SeriesLengthMutator::Unlimited,
        "a single match",
    );

    // SloMo is applied. TimeWarp depends on ball distance and is not applied.
    if mutators.game_speed == flat::GameSpeedMutator::TimeWarp {
        add(
            settings,
            "mutators.game_speed",
            format!("{:?}", mutators.game_speed),
            "normal game speed (1x)",
        );
    }

    // A game mode can use a special ball by default, such as Snowday's puck.
    if mutators.ball_type != flat::BallTypeMutator::Default
        && mutators.ball_type != default_ball_type(game_mode)
    {
        add(
            settings,
            "mutators.ball_type",
            format!("{:?}", mutators.ball_type),
            "the default ball shape",
        );
    }
    add_if_not(
        settings,
        "mutators.ball_weight",
        mutators.ball_weight,
        flat::BallWeightMutator::Default,
        "the default ball weight",
    );
    add_if_not(
        settings,
        "mutators.ball_bounciness",
        mutators.ball_bounciness,
        flat::BallBouncinessMutator::Default,
        "the default ball bounciness",
    );
    add_if_not(
        settings,
        "mutators.ball_gravity",
        mutators.ball_gravity,
        flat::BallGravityMutator::Default,
        "world gravity",
    );
    // Rumble mode turns rumble items on by default. Other modes keep them off.
    if mutators.rumble != default_rumble(game_mode) {
        add(
            settings,
            "mutators.rumble",
            format!("{:?}", mutators.rumble),
            "no rumble items",
        );
    }

    // Car-car demos work. RocketSim has no ball-contact demo rule.
    if matches!(
        mutators.demolish,
        flat::DemolishMutator::OnBallContact
            | flat::DemolishMutator::OnBallContactFf
            | flat::DemolishMutator::OnBallContactSilent
            | flat::DemolishMutator::OnBallContactFfSilent
    ) {
        add(
            settings,
            "mutators.demolish",
            format!("{:?}", mutators.demolish),
            "standard car-car demolition",
        );
    }

    // Demo respawn times work. The goal reset delay is not applied.
    if mutators.respawn_time == flat::RespawnTimeMutator::DisableGoalReset {
        add(
            settings,
            "mutators.respawn_time",
            "DisableGoalReset",
            "the normal goal reset",
        );
    }

    add_if_not(
        settings,
        "mutators.max_time",
        mutators.max_time,
        flat::MaxTimeMutator::Unlimited,
        "no real-time limit",
    );
    add_if_not(
        settings,
        "mutators.game_event",
        mutators.game_event,
        flat::GameEventMutator::Default,
        "no game event rules",
    );
    add_if_not(
        settings,
        "mutators.audio",
        mutators.audio,
        flat::AudioMutator::Default,
        "the default audio",
    );
    add_if_not(
        settings,
        "mutators.territory",
        mutators.territory,
        flat::TerritoryMutator::Off,
        "no territory rules",
    );
    add_if_not(
        settings,
        "mutators.stale_ball",
        mutators.stale_ball,
        flat::StaleBallMutator::Unlimited,
        "no stale-ball limit",
    );
    add_if_not(
        settings,
        "mutators.jump",
        mutators.jump,
        flat::JumpMutator::Default,
        "the default jump count",
    );
    add_if_not(
        settings,
        "mutators.dodge_timer",
        mutators.dodge_timer,
        flat::DodgeTimerMutator::OnePointTwentyFiveSeconds,
        "the default dodge timer (1.25 s)",
    );
    add_if_not(
        settings,
        "mutators.possession_score",
        mutators.possession_score,
        flat::PossessionScoreMutator::Off,
        "no possession score",
    );
    add_if_not(
        settings,
        "mutators.demolish_score",
        mutators.demolish_score,
        flat::DemolishScoreMutator::Zero,
        "no demolition score",
    );
    add_if_not(
        settings,
        "mutators.normal_goal_score",
        mutators.normal_goal_score,
        flat::NormalGoalScoreMutator::One,
        "one point per goal",
    );
    add_if_not(
        settings,
        "mutators.aerial_goal_score",
        mutators.aerial_goal_score,
        flat::AerialGoalScoreMutator::One,
        "one point per goal",
    );
    add_if_not(
        settings,
        "mutators.assist_goal_score",
        mutators.assist_goal_score,
        flat::AssistGoalScoreMutator::Zero,
        "no assist score",
    );
    add_if_not(
        settings,
        "mutators.input_restriction",
        mutators.input_restriction,
        flat::InputRestrictionMutator::Default,
        "no input restriction",
    );
    add_if_not(
        settings,
        "mutators.scoring_rule",
        mutators.scoring_rule,
        flat::ScoringRuleMutator::Default,
        "goal scoring enabled",
    );
    add_if_not(
        settings,
        "mutators.tri_tip_mode",
        mutators.tri_tip_mode,
        flat::TriTipModeMutator::Off,
        "normal car mode",
    );
    add_if_not(
        settings,
        "mutators.locked_damage_phase",
        mutators.locked_damage_phase,
        flat::LockedDamagePhaseMutator::Default,
        "the default damage phase",
    );
    add_if_not(
        settings,
        "mutators.spawn_demoball",
        mutators.spawn_demoball,
        flat::SpawnDemoballMutator::Off,
        "no demolition ball",
    );
    add_if_not(
        settings,
        "mutators.boost_restriction",
        mutators.boost_restriction,
        flat::BoostRestritionMutator::Default,
        "boost from any direction",
    );
    add_if_not(
        settings,
        "mutators.keep_up_rules",
        mutators.keep_up_rules,
        flat::KeepUpRulesMutator::Off,
        "no keep-up rules",
    );
    add_if_not(
        settings,
        "mutators.match_admin",
        mutators.match_admin,
        flat::MatchAdminMutator::Off,
        "match admin off",
    );
}

fn add(
    settings: &mut Vec<Unsupported>,
    setting: &'static str,
    requested: impl Into<String>,
    fallback: impl Into<String>,
) {
    settings.push(Unsupported {
        setting,
        requested: requested.into(),
        fallback: fallback.into(),
    });
}

fn add_if_not<T: PartialEq + std::fmt::Debug>(
    settings: &mut Vec<Unsupported>,
    setting: &'static str,
    value: T,
    default: T,
    fallback: impl Into<String>,
) {
    if value != default {
        add(settings, setting, format!("{value:?}"), fallback);
    }
}

/// The built-in arena for a supported game mode.
#[derive(Clone, Copy)]
struct Arena {
    /// The map that RLBot uses by default for the game mode.
    default_map: &'static str,
    /// The short mode name for the diagnostic.
    label: &'static str,
}

/// Return the built-in arena for a game mode.
///
/// Soccar, Heatseeker, and Snowday use the Soccar meshes. Hoops and Dropshot
/// use their own meshes. Other game modes cannot start, so they have no arena.
const fn default_arena(mode: flat::GameMode) -> Option<Arena> {
    Some(match mode {
        flat::GameMode::Soccar => Arena {
            default_map: "Stadium_P",
            label: "Soccar",
        },
        flat::GameMode::Heatseeker => Arena {
            default_map: "Stadium_P",
            label: "Soccar",
        },
        flat::GameMode::Hoops => Arena {
            default_map: "HoopsStadium_P",
            label: "Hoops",
        },
        flat::GameMode::Dropshot => Arena {
            default_map: "ShatterShot_P",
            label: "Dropshot",
        },
        flat::GameMode::Snowday => Arena {
            default_map: "Stadium_Winter_P",
            label: "Snowday",
        },
        _ => return None,
    })
}

/// Return the ball type that a game mode uses when the config sets none.
const fn default_ball_type(mode: flat::GameMode) -> flat::BallTypeMutator {
    match mode {
        flat::GameMode::Hoops => flat::BallTypeMutator::Basketball,
        flat::GameMode::Dropshot => flat::BallTypeMutator::Dropshot,
        flat::GameMode::Snowday => flat::BallTypeMutator::Puck,
        _ => flat::BallTypeMutator::Default,
    }
}

/// Return the rumble setting that a game mode uses when the config sets none.
const fn default_rumble(mode: flat::GameMode) -> flat::RumbleMutator {
    match mode {
        flat::GameMode::Rumble => flat::RumbleMutator::DefaultRumble,
        _ => flat::RumbleMutator::Off,
    }
}

/// The map that Core and the Python client use when the config sets none.
const DEFAULT_MAP: &str = "Stadium_P";

/// Return the requested map and its arena when the map is not a default.
fn map_override(config: &flat::MatchConfiguration) -> Option<(&str, Arena)> {
    let map = config.game_map_upk.as_str();
    if map.is_empty() {
        return None;
    }

    let arena = default_arena(config.game_mode)?;
    let is_default =
        map.eq_ignore_ascii_case(DEFAULT_MAP) || map.eq_ignore_ascii_case(arena.default_map);
    (!is_default).then_some((map, arena))
}

/// Build the consolidated diagnostic for a set of unsupported settings.
fn diagnostic(settings: &[Unsupported]) -> String {
    let plural = if settings.len() == 1 { "" } else { "s" };
    let mut message = format!(
        "RLBotSim cannot apply {} match setting{plural}. The match uses other values:",
        settings.len()
    );

    for setting in settings {
        // `write!` to a `String` cannot fail.
        let _ = write!(
            message,
            "\n  - {} = {}: {}",
            setting.setting, setting.requested, setting.fallback
        );
    }

    message
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_config() -> flat::MatchConfiguration {
        flat::MatchConfiguration::default()
    }

    fn config_with(mutators: flat::MutatorSettings) -> flat::MatchConfiguration {
        flat::MatchConfiguration {
            mutators: Some(Box::new(mutators)),
            ..flat::MatchConfiguration::default()
        }
    }

    fn reported(config: &flat::MatchConfiguration) -> Vec<&'static str> {
        unsupported_settings(config)
            .iter()
            .map(|item| item.setting)
            .collect()
    }

    #[test]
    fn default_config_is_silent() {
        assert!(unsupported_settings(&default_config()).is_empty());
        assert!(unsupported_settings(&config_with(flat::MutatorSettings::default())).is_empty());
    }

    #[test]
    fn supported_non_default_settings_are_silent() {
        let mutators = flat::MutatorSettings {
            match_length: flat::MatchLengthMutator::TenMinutes,
            max_score: flat::MaxScoreMutator::SevenGoals,
            game_speed: flat::GameSpeedMutator::SloMo,
            ball_max_speed: flat::BallMaxSpeedMutator::SuperFast,
            ball_size: flat::BallSizeMutator::Gigantic,
            boost_amount: flat::BoostAmountMutator::NoBoost,
            boost_strength: flat::BoostStrengthMutator::Ten,
            gravity: flat::GravityMutator::Reverse,
            demolish: flat::DemolishMutator::OnContactFf,
            respawn_time: flat::RespawnTimeMutator::OneSecond,
            ..flat::MutatorSettings::default()
        };

        assert!(unsupported_settings(&config_with(mutators)).is_empty());
    }

    #[test]
    fn unsupported_mutators_are_reported() {
        let mutators = flat::MutatorSettings {
            multi_ball: flat::MultiBallMutator::Two,
            overtime: flat::OvertimeMutator::FiveMaxFirstScore,
            series_length: flat::SeriesLengthMutator::ThreeGames,
            game_speed: flat::GameSpeedMutator::TimeWarp,
            ball_type: flat::BallTypeMutator::Basketball,
            ball_weight: flat::BallWeightMutator::Heavy,
            ball_bounciness: flat::BallBouncinessMutator::High,
            ball_gravity: flat::BallGravityMutator::Low,
            rumble: flat::RumbleMutator::DefaultRumble,
            demolish: flat::DemolishMutator::OnBallContact,
            respawn_time: flat::RespawnTimeMutator::DisableGoalReset,
            max_time: flat::MaxTimeMutator::FiveMinutes,
            game_event: flat::GameEventMutator::Rugby,
            audio: flat::AudioMutator::Haunted,
            territory: flat::TerritoryMutator::Territory,
            stale_ball: flat::StaleBallMutator::ThirtySeconds,
            jump: flat::JumpMutator::Two,
            dodge_timer: flat::DodgeTimerMutator::TwoSeconds,
            possession_score: flat::PossessionScoreMutator::OneSecond,
            demolish_score: flat::DemolishScoreMutator::One,
            normal_goal_score: flat::NormalGoalScoreMutator::Two,
            aerial_goal_score: flat::AerialGoalScoreMutator::Zero,
            assist_goal_score: flat::AssistGoalScoreMutator::One,
            input_restriction: flat::InputRestrictionMutator::Backwards,
            scoring_rule: flat::ScoringRuleMutator::Disabled,
            tri_tip_mode: flat::TriTipModeMutator::Tritip,
            locked_damage_phase: flat::LockedDamagePhaseMutator::High,
            spawn_demoball: flat::SpawnDemoballMutator::On,
            boost_restriction: flat::BoostRestritionMutator::AerialOnly,
            keep_up_rules: flat::KeepUpRulesMutator::Enabled,
            match_admin: flat::MatchAdminMutator::On,
            ..flat::MutatorSettings::default()
        };

        assert_eq!(
            reported(&config_with(mutators)),
            [
                "mutators.multi_ball",
                "mutators.overtime",
                "mutators.series_length",
                "mutators.game_speed",
                "mutators.ball_type",
                "mutators.ball_weight",
                "mutators.ball_bounciness",
                "mutators.ball_gravity",
                "mutators.rumble",
                "mutators.demolish",
                "mutators.respawn_time",
                "mutators.max_time",
                "mutators.game_event",
                "mutators.audio",
                "mutators.territory",
                "mutators.stale_ball",
                "mutators.jump",
                "mutators.dodge_timer",
                "mutators.possession_score",
                "mutators.demolish_score",
                "mutators.normal_goal_score",
                "mutators.aerial_goal_score",
                "mutators.assist_goal_score",
                "mutators.input_restriction",
                "mutators.scoring_rule",
                "mutators.tri_tip_mode",
                "mutators.locked_damage_phase",
                "mutators.spawn_demoball",
                "mutators.boost_restriction",
                "mutators.keep_up_rules",
                "mutators.match_admin",
            ]
        );
    }

    #[test]
    fn default_maps_are_silent() {
        for (mode, map) in [
            (flat::GameMode::Soccar, "Stadium_P"),
            (flat::GameMode::Heatseeker, "Stadium_P"),
            (flat::GameMode::Hoops, "Stadium_P"),
            (flat::GameMode::Hoops, "HoopsStadium_P"),
            (flat::GameMode::Dropshot, "Stadium_P"),
            (flat::GameMode::Dropshot, "ShatterShot_P"),
            (flat::GameMode::Snowday, "Stadium_P"),
            (flat::GameMode::Snowday, "Stadium_Winter_P"),
        ] {
            let config = flat::MatchConfiguration {
                game_mode: mode,
                game_map_upk: map.to_owned(),
                ..flat::MatchConfiguration::default()
            };
            assert!(unsupported_settings(&config).is_empty(), "{mode:?}");
        }
    }

    #[test]
    fn map_names_are_case_insensitive_and_empty_is_default() {
        let config = flat::MatchConfiguration {
            game_map_upk: "stadium_p".to_owned(),
            ..flat::MatchConfiguration::default()
        };
        assert!(unsupported_settings(&config).is_empty());

        assert!(unsupported_settings(&default_config()).is_empty());
    }

    #[test]
    fn non_default_map_is_reported() {
        let config = flat::MatchConfiguration {
            game_mode: flat::GameMode::Hoops,
            game_map_upk: "Park_P".to_owned(),
            ..flat::MatchConfiguration::default()
        };

        let settings = unsupported_settings(&config);
        assert_eq!(settings.len(), 1);
        assert_eq!(settings[0].setting, "game_map_upk");
        assert!(settings[0].requested.contains("Park_P"));
        assert!(settings[0].fallback.contains("Hoops"));
        assert!(settings[0].fallback.contains("HoopsStadium_P"));
    }

    #[test]
    fn mode_specific_ball_types_are_silent() {
        for (mode, ball_type) in [
            (flat::GameMode::Soccar, flat::BallTypeMutator::Default),
            (flat::GameMode::Heatseeker, flat::BallTypeMutator::Default),
            (flat::GameMode::Hoops, flat::BallTypeMutator::Basketball),
            (flat::GameMode::Dropshot, flat::BallTypeMutator::Dropshot),
            (flat::GameMode::Snowday, flat::BallTypeMutator::Puck),
        ] {
            let mutators = flat::MutatorSettings {
                ball_type,
                ..flat::MutatorSettings::default()
            };
            let config = flat::MatchConfiguration {
                game_mode: mode,
                mutators: Some(Box::new(mutators)),
                ..flat::MatchConfiguration::default()
            };
            assert!(
                unsupported_settings(&config).is_empty(),
                "{mode:?} {ball_type:?}"
            );
        }
    }

    #[test]
    fn ball_type_from_another_mode_is_reported() {
        let mutators = flat::MutatorSettings {
            ball_type: flat::BallTypeMutator::Basketball,
            ..flat::MutatorSettings::default()
        };
        let config = flat::MatchConfiguration {
            game_mode: flat::GameMode::Snowday,
            mutators: Some(Box::new(mutators)),
            ..flat::MatchConfiguration::default()
        };

        assert_eq!(reported(&config), ["mutators.ball_type"]);
    }

    #[test]
    fn rumble_defaults_follow_the_game_mode() {
        assert_eq!(
            default_rumble(flat::GameMode::Soccar),
            flat::RumbleMutator::Off
        );
        assert_eq!(
            default_rumble(flat::GameMode::Rumble),
            flat::RumbleMutator::DefaultRumble
        );
    }

    #[test]
    fn match_level_settings_are_reported() {
        let config = flat::MatchConfiguration {
            existing_match_behavior: flat::ExistingMatchBehavior::ContinueAndSpawn,
            auto_save_replay: true,
            freeplay: true,
            performance_monitor: flat::PerformanceMonitor::AlwaysShow,
            ..flat::MatchConfiguration::default()
        };

        assert_eq!(
            reported(&config),
            [
                "existing_match_behavior",
                "auto_save_replay",
                "freeplay",
                "performance_monitor",
            ]
        );
    }

    #[test]
    fn wait_for_agents_false_with_agents_is_reported() {
        for config in [
            flat::MatchConfiguration {
                wait_for_agents: false,
                script_configurations: vec![flat::ScriptConfiguration::default()],
                ..flat::MatchConfiguration::default()
            },
            flat::MatchConfiguration {
                wait_for_agents: false,
                player_configurations: vec![flat::PlayerConfiguration {
                    variety: flat::PlayerClass::CustomBot(Box::default()),
                    team: 0,
                    player_id: 0,
                }],
                ..flat::MatchConfiguration::default()
            },
        ] {
            assert_eq!(reported(&config), ["wait_for_agents"]);
        }
    }

    #[test]
    fn wait_for_agents_false_without_agents_is_silent() {
        let human_only = flat::MatchConfiguration {
            wait_for_agents: false,
            player_configurations: vec![flat::PlayerConfiguration {
                variety: flat::PlayerClass::Human(Box::default()),
                team: 0,
                player_id: 0,
            }],
            ..flat::MatchConfiguration::default()
        };
        assert!(unsupported_settings(&human_only).is_empty());

        let empty = flat::MatchConfiguration {
            wait_for_agents: false,
            ..flat::MatchConfiguration::default()
        };
        assert!(unsupported_settings(&empty).is_empty());
    }

    #[test]
    fn performance_monitor_warns_only_for_always_show() {
        let with_mode = |mode| flat::MatchConfiguration {
            performance_monitor: mode,
            ..flat::MatchConfiguration::default()
        };

        assert!(
            unsupported_settings(&with_mode(flat::PerformanceMonitor::ShowWhenSuboptimal))
                .is_empty()
        );
        assert!(unsupported_settings(&with_mode(flat::PerformanceMonitor::NeverShow)).is_empty());
        assert_eq!(
            reported(&with_mode(flat::PerformanceMonitor::AlwaysShow)),
            ["performance_monitor"]
        );
    }

    #[test]
    fn skip_replays_is_silent() {
        for skip_replays in [false, true] {
            let config = flat::MatchConfiguration {
                skip_replays,
                ..flat::MatchConfiguration::default()
            };
            assert!(unsupported_settings(&config).is_empty(), "{skip_replays}");
        }
    }

    #[test]
    fn generated_defaults_match_the_schema() {
        let config = flat::MatchConfiguration::default();
        assert!(config.wait_for_agents);
        assert_eq!(
            config.performance_monitor,
            flat::PerformanceMonitor::ShowWhenSuboptimal
        );
        assert!(!config.skip_replays);
    }

    #[test]
    fn diagnostic_consolidates_the_settings() {
        let config = flat::MatchConfiguration {
            auto_save_replay: true,
            freeplay: true,
            ..flat::MatchConfiguration::default()
        };
        let settings = unsupported_settings(&config);
        let message = diagnostic(&settings);

        assert!(message.starts_with("RLBotSim cannot apply 2 match settings."));
        assert_eq!(message.lines().count(), 3);
        for setting in &settings {
            assert!(message.contains(setting.setting));
            assert!(message.contains(&setting.fallback));
        }
    }

    #[test]
    fn diagnostic_uses_the_singular_form() {
        let message = diagnostic(&[Unsupported {
            setting: "freeplay",
            requested: "true".to_owned(),
            fallback: "a normal match".to_owned(),
        }]);

        assert!(message.starts_with("RLBotSim cannot apply 1 match setting."));
    }
}
