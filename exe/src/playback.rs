use rlbot_flat::flat::MatchPhase;
use rocketsim_vis::proto::CustomActionDef;

const SPEEDS: [f32; 5] = [0.25, 0.5, 1.0, 2.0, 4.0];
const MIN_SCRIPT_SPEED: f32 = 0.05;
const MAX_SCRIPT_SPEED: f32 = 4.0;
const SLOWER: &str = "rlbotsim.slower";
const FASTER: &str = "rlbotsim.faster";
const REAL_TIME: &str = "rlbotsim.real_time";
const MAX_SPEED: &str = "rlbotsim.max_speed";
const TOGGLE_PAUSE: &str = "rlbotsim.toggle_pause";

#[derive(Clone, Copy, PartialEq)]
pub struct Playback {
    speed: Option<f32>,
    resume_phase: Option<MatchPhase>,
    human_present: bool,
}

impl Playback {
    pub fn new(lockstep: bool, human_present: bool) -> Self {
        Self {
            speed: (!lockstep || human_present).then_some(1.0),
            resume_phase: None,
            human_present,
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
        .filter(|&(name, _)| name != MAX_SPEED || !self.human_present)
        .map(|(name, label)| CustomActionDef::new(name).with_button(label))
        .collect()
    }

    pub fn speed(self) -> Option<f32> {
        self.speed
    }

    pub fn set_game_speed(&mut self, speed: f32) {
        if speed.is_finite() && speed > 0.0 {
            let max_speed = if self.human_present {
                1.0
            } else {
                MAX_SCRIPT_SPEED
            };
            self.speed = Some(speed.clamp(MIN_SCRIPT_SPEED, max_speed));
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
                let faster = SPEEDS.into_iter().find(|&preset| preset > speed);
                if !self.human_present || faster.is_some_and(|preset| preset <= 1.0) {
                    self.speed = faster;
                }
            }
            REAL_TIME => self.speed = Some(1.0),
            MAX_SPEED if !self.human_present => self.speed = None,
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
