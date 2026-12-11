use rlbot_flat::flat::MatchPhase;
use rocketsim_vis::proto::CustomActionDef;

const SPEEDS: [f32; 5] = [0.25, 0.5, 1.0, 2.0, 4.0];
const MIN_SCRIPT_SPEED: f32 = 0.05;
const MAX_SCRIPT_SPEED: f32 = 4.0;
const HUMAN_MAX_SPEED: f32 = 1.0;
const SLOWER: &str = "rlbotsim.slower";
const FASTER: &str = "rlbotsim.faster";
const REAL_TIME: &str = "rlbotsim.real_time";
const MAX_SPEED: &str = "rlbotsim.max_speed";
const TOGGLE_PAUSE: &str = "rlbotsim.toggle_pause";

/// The playback features that a match permits.
///
/// `custom_bots` is true when at least one custom bot plays in the match.
/// `human_present` is true when a human player plays in the match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaybackCapability {
    custom_bots: bool,
    human_present: bool,
}

impl PlaybackCapability {
    /// Create a capability from the match players.
    pub const fn new(custom_bots: bool, human_present: bool) -> Self {
        Self {
            custom_bots,
            human_present,
        }
    }

    /// Return true when the match has a human player.
    pub const fn human_present(self) -> bool {
        self.human_present
    }

    /// Return true when uncapped speed is permitted.
    ///
    /// Uncapped speed needs custom bots to supply input without a timer. It is
    /// not permitted when a human plays.
    pub const fn allows_uncapped(self) -> bool {
        self.custom_bots && !self.human_present
    }

    /// Return the maximum speed for a Core game-speed request.
    ///
    /// A human match stays at `1x` or slower. Other matches allow `4x`.
    pub const fn max_script_speed(self) -> f32 {
        if self.human_present {
            HUMAN_MAX_SPEED
        } else {
            MAX_SCRIPT_SPEED
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct Playback {
    speed: Option<f32>,
    resume_phase: Option<MatchPhase>,
    capability: PlaybackCapability,
}

impl Playback {
    /// Create playback for a match with an explicit capability.
    ///
    /// `start_uncapped` requests uncapped startup. The capability must permit
    /// it, so a human match and a match without custom bots start at `1x`.
    pub const fn new(capability: PlaybackCapability, start_uncapped: bool) -> Self {
        let speed = if start_uncapped && capability.allows_uncapped() {
            None
        } else {
            Some(HUMAN_MAX_SPEED)
        };
        Self {
            speed,
            resume_phase: None,
            capability,
        }
    }

    pub fn actions(self) -> Vec<CustomActionDef> {
        [
            (SLOWER, "Slower"),
            (FASTER, "Faster"),
            (TOGGLE_PAUSE, "Pause / Resume"),
            (REAL_TIME, "Real-time (1x)"),
            (MAX_SPEED, "Max (uncapped)"),
        ]
        .into_iter()
        .filter(|&(name, _)| name != MAX_SPEED || self.capability.allows_uncapped())
        .map(|(name, label)| CustomActionDef::new(name).with_button(label))
        .collect()
    }

    pub fn speed(self) -> Option<f32> {
        self.speed
    }

    pub fn set_game_speed(&mut self, speed: f32) {
        if speed.is_finite() && speed > 0.0 {
            self.speed = Some(speed.clamp(MIN_SCRIPT_SPEED, self.capability.max_script_speed()));
        }
    }

    pub fn is_paused(self) -> bool {
        self.resume_phase.is_some()
    }

    pub fn clear_pause(&mut self) {
        self.resume_phase = None;
    }

    pub fn apply(&mut self, action: &str, phase: &mut MatchPhase) {
        match action {
            SLOWER => {
                let speed = self.speed.unwrap_or(f32::INFINITY);
                if let Some(slower) = SPEEDS.into_iter().rev().find(|&preset| preset < speed) {
                    self.speed = Some(slower);
                }
            }
            FASTER => {
                let speed = self.speed.unwrap_or(f32::INFINITY);
                match SPEEDS.into_iter().find(|&preset| preset > speed) {
                    Some(faster) => {
                        if !self.capability.human_present() || faster <= HUMAN_MAX_SPEED {
                            self.speed = Some(faster);
                        }
                    }
                    None if self.capability.allows_uncapped() => self.speed = None,
                    None => {}
                }
            }
            REAL_TIME => self.speed = Some(HUMAN_MAX_SPEED),
            MAX_SPEED if self.capability.allows_uncapped() => self.speed = None,
            TOGGLE_PAUSE => {
                if let Some(previous) = self.resume_phase.take() {
                    *phase = previous;
                } else if matches!(
                    phase,
                    MatchPhase::Countdown | MatchPhase::Kickoff | MatchPhase::Active
                ) {
                    self.resume_phase = Some(*phase);
                    *phase = MatchPhase::Paused;
                }
            }
            _ => {}
        }
    }

    pub fn label(self) -> String {
        let speed = self
            .speed()
            .map_or_else(|| "Uncapped".into(), |speed| format!("{speed}x"));
        if self.is_paused() {
            format!("Paused | {speed}")
        } else {
            speed
        }
    }
}

#[cfg(test)]
mod tests {
    use rlbot_flat::flat::MatchPhase;

    use super::*;

    fn capability(custom_bots: bool, human_present: bool) -> PlaybackCapability {
        PlaybackCapability::new(custom_bots, human_present)
    }

    fn apply(playback: &mut Playback, action: &str) {
        let mut phase = MatchPhase::Active;
        playback.apply(action, &mut phase);
        assert_eq!(phase, MatchPhase::Active);
    }

    fn has_action(actions: &[CustomActionDef], name: &str) -> bool {
        actions.iter().any(|action| action.name == name)
    }

    #[test]
    fn uncapped_requires_custom_bots_and_no_human() {
        assert!(capability(true, false).allows_uncapped());
        assert!(!capability(true, true).allows_uncapped());
        assert!(!capability(false, false).allows_uncapped());
        assert!(!capability(false, true).allows_uncapped());
    }

    #[test]
    fn startup_respects_the_capability() {
        assert_eq!(Playback::new(capability(true, false), true).speed(), None);
        assert_eq!(
            Playback::new(capability(true, false), false).speed(),
            Some(1.0)
        );
        assert_eq!(
            Playback::new(capability(false, false), true).speed(),
            Some(1.0)
        );
        assert_eq!(
            Playback::new(capability(true, true), true).speed(),
            Some(1.0)
        );
        assert_eq!(
            Playback::new(capability(false, true), false).speed(),
            Some(1.0)
        );
    }

    #[test]
    fn max_action_follows_the_capability() {
        let bot_actions = Playback::new(capability(true, false), false).actions();
        assert!(has_action(&bot_actions, MAX_SPEED));

        let human_actions = Playback::new(capability(true, true), false).actions();
        assert!(!has_action(&human_actions, MAX_SPEED));

        let no_bot_actions = Playback::new(capability(false, false), false).actions();
        assert!(!has_action(&no_bot_actions, MAX_SPEED));
    }

    #[test]
    fn actions_step_through_the_presets() {
        let mut playback = Playback::new(capability(true, false), false);

        apply(&mut playback, FASTER);
        assert_eq!(playback.speed(), Some(2.0));
        apply(&mut playback, FASTER);
        assert_eq!(playback.speed(), Some(4.0));
        apply(&mut playback, FASTER);
        assert_eq!(playback.speed(), None);

        apply(&mut playback, SLOWER);
        assert_eq!(playback.speed(), Some(4.0));
        apply(&mut playback, SLOWER);
        assert_eq!(playback.speed(), Some(2.0));
        apply(&mut playback, SLOWER);
        assert_eq!(playback.speed(), Some(1.0));
        apply(&mut playback, SLOWER);
        assert_eq!(playback.speed(), Some(0.5));
        apply(&mut playback, SLOWER);
        assert_eq!(playback.speed(), Some(0.25));
        apply(&mut playback, SLOWER);
        assert_eq!(playback.speed(), Some(0.25));
    }

    #[test]
    fn no_custom_bots_cannot_uncap() {
        let mut playback = Playback::new(capability(false, false), false);

        apply(&mut playback, FASTER);
        assert_eq!(playback.speed(), Some(2.0));
        apply(&mut playback, FASTER);
        assert_eq!(playback.speed(), Some(4.0));
        apply(&mut playback, FASTER);
        assert_eq!(playback.speed(), Some(4.0));
        apply(&mut playback, MAX_SPEED);
        assert_eq!(playback.speed(), Some(4.0));
    }

    #[test]
    fn human_speed_stays_at_or_below_one_x() {
        let mut playback = Playback::new(capability(true, true), false);

        apply(&mut playback, FASTER);
        assert_eq!(playback.speed(), Some(1.0));
        apply(&mut playback, SLOWER);
        assert_eq!(playback.speed(), Some(0.5));
        apply(&mut playback, FASTER);
        assert_eq!(playback.speed(), Some(1.0));
        apply(&mut playback, MAX_SPEED);
        assert_eq!(playback.speed(), Some(1.0));

        playback.set_game_speed(4.0);
        assert_eq!(playback.speed(), Some(1.0));
        playback.set_game_speed(0.75);
        assert_eq!(playback.speed(), Some(0.75));
        playback.set_game_speed(0.001);
        assert_eq!(playback.speed(), Some(MIN_SCRIPT_SPEED));
        playback.set_game_speed(f32::NAN);
        assert_eq!(playback.speed(), Some(MIN_SCRIPT_SPEED));
        playback.set_game_speed(-1.0);
        assert_eq!(playback.speed(), Some(MIN_SCRIPT_SPEED));
    }

    #[test]
    fn script_speed_stays_in_bounds() {
        let mut playback = Playback::new(capability(true, false), false);

        playback.set_game_speed(4.0);
        assert_eq!(playback.speed(), Some(4.0));
        playback.set_game_speed(100.0);
        assert_eq!(playback.speed(), Some(MAX_SCRIPT_SPEED));
        playback.set_game_speed(0.001);
        assert_eq!(playback.speed(), Some(MIN_SCRIPT_SPEED));
    }

    #[test]
    fn real_time_and_pause_transitions() {
        let mut playback = Playback::new(capability(true, false), true);
        assert_eq!(playback.speed(), None);

        apply(&mut playback, REAL_TIME);
        assert_eq!(playback.speed(), Some(1.0));

        let mut phase = MatchPhase::Active;
        playback.apply(TOGGLE_PAUSE, &mut phase);
        assert_eq!(phase, MatchPhase::Paused);
        assert!(playback.is_paused());
        playback.apply(TOGGLE_PAUSE, &mut phase);
        assert_eq!(phase, MatchPhase::Active);
        assert!(!playback.is_paused());

        let mut phase = MatchPhase::Ended;
        playback.apply(TOGGLE_PAUSE, &mut phase);
        assert_eq!(phase, MatchPhase::Ended);
        assert!(!playback.is_paused());

        let mut phase = MatchPhase::Kickoff;
        playback.apply(TOGGLE_PAUSE, &mut phase);
        assert_eq!(phase, MatchPhase::Paused);
        assert!(playback.is_paused());
        playback.clear_pause();
        assert!(!playback.is_paused());
        assert_eq!(phase, MatchPhase::Paused);
    }

    #[test]
    fn label_reports_speed_and_pause() {
        let mut playback = Playback::new(capability(true, false), false);
        assert_eq!(playback.label(), "1x");

        playback.set_game_speed(2.0);
        assert_eq!(playback.label(), "2x");

        apply(&mut playback, MAX_SPEED);
        assert_eq!(playback.label(), "Uncapped");

        let mut phase = MatchPhase::Active;
        playback.apply(TOGGLE_PAUSE, &mut phase);
        assert_eq!(playback.label(), "Paused | Uncapped");
    }
}
