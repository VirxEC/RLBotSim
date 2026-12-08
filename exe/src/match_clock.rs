use rlbot_flat::flat::{MatchLengthMutator, MatchPhase};
use rocketsim::consts::TICK_RATE;

pub const TICKS_PER_SECOND: u8 = TICK_RATE as u8;

#[derive(Default)]
pub struct MatchClock {
    remaining_ticks: Option<u32>,
    count_up_ticks: u32,
}

impl MatchClock {
    pub fn new(length: MatchLengthMutator) -> Self {
        let minutes = match length {
            MatchLengthMutator::FiveMinutes => Some(5),
            MatchLengthMutator::TenMinutes => Some(10),
            MatchLengthMutator::TwentyMinutes => Some(20),
            MatchLengthMutator::Unlimited => None,
        };
        Self {
            remaining_ticks: minutes.map(|minutes| minutes * 60 * u32::from(TICKS_PER_SECOND)),
            count_up_ticks: 0,
        }
    }

    /// Return true on the tick when regulation expires.
    pub fn advance(&mut self, phase: MatchPhase) -> bool {
        if phase != MatchPhase::Active {
            return false;
        }

        if let Some(remaining) = &mut self.remaining_ticks {
            if *remaining > 0 {
                *remaining -= 1;
                return *remaining == 0;
            }
        } else {
            self.count_up_ticks += 1;
        }
        false
    }

    pub fn start_overtime(&mut self) {
        self.remaining_ticks = None;
        self.count_up_ticks = 0;
    }

    pub fn seconds(&self) -> f32 {
        self.remaining_ticks.unwrap_or(self.count_up_ticks) as f32 / TICK_RATE
    }

    pub fn display_seconds(&self) -> u32 {
        let ticks_per_second = u32::from(TICKS_PER_SECOND);
        match self.remaining_ticks {
            Some(remaining) => remaining.div_ceil(ticks_per_second),
            None => self.count_up_ticks / ticks_per_second,
        }
    }
}
