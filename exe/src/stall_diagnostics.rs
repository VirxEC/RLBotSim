//! Report a long wait for custom bot input.
//!
//! The caller owns the timer. It passes the current time to [`StallDiagnostics::poll`]
//! on each poll interval. This module does not start a task or read a clock.
//! The caller supplies the waiting state and the mask of missing players.
//! The caller supplies the match configuration so a report can name each missing
//! player.

use std::{
    fmt,
    time::{Duration, Instant},
};

use rlbot_flat::flat;

/// Time from the start of a wait to the first notice.
pub const FIRST_NOTICE: Duration = Duration::from_secs(2);
/// Time between notices after the first notice.
pub const REPEAT_NOTICE: Duration = Duration::from_secs(5);

/// One player that did not send input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingPlayer {
    /// The zero-based car index.
    pub index: u32,
    /// The team index. `None` when the match has no such player.
    pub team: Option<u32>,
    /// The player name or a fallback label.
    pub name: String,
}

impl fmt::Display for MissingPlayer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let team = match self.team {
            Some(0) => "blue".to_owned(),
            Some(1) => "orange".to_owned(),
            Some(team) => format!("team {team}"),
            None => "unknown team".to_owned(),
        };
        write!(formatter, "{team} #{} ({})", self.index, self.name)
    }
}

/// A notice that the simulation still waits for bot input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StallReport {
    /// Time spent waiting when the notice was made.
    pub waiting: Duration,
    /// The players that did not send input.
    pub missing: Vec<MissingPlayer>,
}

impl fmt::Display for StallReport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Waiting for bot input for {:.1} s. Missing: ",
            self.waiting.as_secs_f64()
        )?;
        for (position, player) in self.missing.iter().enumerate() {
            if position > 0 {
                write!(formatter, ", ")?;
            }
            write!(formatter, "{player}")?;
        }
        Ok(())
    }
}

/// Track a wait for bot input with controlled time.
///
/// The first notice occurs after 2 seconds. Later notices repeat every 5
/// seconds. A notice reports the players that are still missing. The state
/// resets when the caller stops waiting or when no player is missing.
pub struct StallDiagnostics {
    waiting_since: Option<Instant>,
    last_notice: Option<Instant>,
    first_notice: Duration,
    repeat_notice: Duration,
}

impl Default for StallDiagnostics {
    fn default() -> Self {
        Self::new()
    }
}

impl StallDiagnostics {
    /// Create diagnostics with the default notice times.
    pub const fn new() -> Self {
        Self::with_intervals(FIRST_NOTICE, REPEAT_NOTICE)
    }

    /// Create diagnostics with explicit notice times.
    ///
    /// Use this in tests to avoid a real clock.
    pub const fn with_intervals(first_notice: Duration, repeat_notice: Duration) -> Self {
        Self {
            waiting_since: None,
            last_notice: None,
            first_notice,
            repeat_notice,
        }
    }

    /// Clear the wait state and the notice history.
    pub fn reset(&mut self) {
        self.waiting_since = None;
        self.last_notice = None;
    }

    /// Check the wait state and return a notice when one is due.
    ///
    /// The caller sets `waiting` when the simulation waits for bot input.
    /// Bit `n` of `missing` is set when player index `n` did not send input.
    /// Labels come from the match configuration.
    pub fn poll(
        &mut self,
        now: Instant,
        waiting: bool,
        missing: u64,
        config: &flat::MatchConfiguration,
    ) -> Option<StallReport> {
        if !waiting || missing == 0 {
            self.reset();
            return None;
        }

        let waiting_since = *self.waiting_since.get_or_insert(now);
        let due = match self.last_notice {
            None => now.saturating_duration_since(waiting_since) >= self.first_notice,
            Some(last) => now.saturating_duration_since(last) >= self.repeat_notice,
        };
        if !due {
            return None;
        }

        self.last_notice = Some(now);
        Some(StallReport {
            waiting: now.saturating_duration_since(waiting_since),
            missing: missing_players(missing, &config.player_configurations),
        })
    }
}

fn missing_players(mask: u64, players: &[flat::PlayerConfiguration]) -> Vec<MissingPlayer> {
    let mut remaining = mask;
    let mut missing = Vec::with_capacity(mask.count_ones() as usize);
    while remaining != 0 {
        let index = remaining.trailing_zeros();
        remaining &= remaining - 1;
        let player = players.get(index as usize);
        missing.push(MissingPlayer {
            index,
            team: player.map(|player| player.team),
            name: player.map_or_else(|| format!("player {index}"), player_name),
        });
    }
    missing
}

fn player_name(player: &flat::PlayerConfiguration) -> String {
    match &player.variety {
        flat::PlayerClass::CustomBot(bot) if !bot.name.is_empty() => bot.name.clone(),
        flat::PlayerClass::CustomBot(_) => format!("custom bot {}", player.player_id),
        flat::PlayerClass::PsyonixBot(bot) if !bot.name.is_empty() => bot.name.clone(),
        flat::PlayerClass::PsyonixBot(_) => format!("psyonix bot {}", player.player_id),
        flat::PlayerClass::Human(_) => format!("human {}", player.player_id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bot(team: u32, name: &str) -> flat::PlayerConfiguration {
        flat::PlayerConfiguration {
            team,
            player_id: 100 + team as i32,
            variety: flat::PlayerClass::CustomBot(Box::new(flat::CustomBot {
                name: name.to_owned(),
                ..flat::CustomBot::default()
            })),
        }
    }

    fn config(players: Vec<flat::PlayerConfiguration>) -> flat::MatchConfiguration {
        flat::MatchConfiguration {
            player_configurations: players,
            ..flat::MatchConfiguration::default()
        }
    }

    #[test]
    fn first_notice_arrives_after_two_seconds() {
        let mut diagnostics = StallDiagnostics::new();
        let start = Instant::now();
        let config = config(vec![bot(0, "BlueBot")]);

        assert!(diagnostics.poll(start, true, 1, &config).is_none());
        assert!(
            diagnostics
                .poll(
                    start + FIRST_NOTICE - Duration::from_millis(1),
                    true,
                    1,
                    &config,
                )
                .is_none()
        );

        let report = diagnostics
            .poll(start + FIRST_NOTICE, true, 1, &config)
            .expect("expected the first notice");
        assert_eq!(report.waiting, FIRST_NOTICE);
        assert_eq!(
            report.missing,
            vec![MissingPlayer {
                index: 0,
                team: Some(0),
                name: "BlueBot".to_owned(),
            }]
        );
        assert!(report.to_string().contains("blue #0"));
        assert!(report.to_string().contains("BlueBot"));
    }

    #[test]
    fn notices_repeat_every_five_seconds() {
        let mut diagnostics = StallDiagnostics::new();
        let start = Instant::now();
        let config = config(vec![bot(0, "BlueBot")]);

        assert!(diagnostics.poll(start, true, 1, &config).is_none());
        assert!(
            diagnostics
                .poll(start + FIRST_NOTICE, true, 1, &config)
                .is_some()
        );
        assert!(
            diagnostics
                .poll(
                    start + FIRST_NOTICE + REPEAT_NOTICE - Duration::from_millis(1),
                    true,
                    1,
                    &config,
                )
                .is_none()
        );

        let report = diagnostics
            .poll(start + FIRST_NOTICE + REPEAT_NOTICE, true, 1, &config)
            .expect("expected a repeat notice");
        assert_eq!(report.waiting, FIRST_NOTICE + REPEAT_NOTICE);
    }

    #[test]
    fn reset_restarts_the_notice_delay() {
        let mut diagnostics = StallDiagnostics::new();
        let start = Instant::now();
        let config = config(Vec::new());

        assert!(diagnostics.poll(start, true, 1, &config).is_none());
        assert!(
            diagnostics
                .poll(start + FIRST_NOTICE, true, 1, &config)
                .is_some()
        );

        diagnostics.reset();
        assert!(diagnostics.waiting_since.is_none());

        let resumed = start + FIRST_NOTICE + REPEAT_NOTICE;
        assert!(diagnostics.poll(resumed, true, 1, &config).is_none());
        assert!(
            diagnostics
                .poll(resumed + FIRST_NOTICE, true, 1, &config)
                .is_some()
        );
    }

    #[test]
    fn a_zero_mask_or_no_wait_clears_the_timer() {
        let mut diagnostics = StallDiagnostics::new();
        let start = Instant::now();
        let config = config(Vec::new());

        assert!(diagnostics.poll(start, true, 1, &config).is_none());
        assert!(diagnostics.waiting_since.is_some());
        assert!(
            diagnostics
                .poll(start + Duration::from_millis(500), true, 0, &config)
                .is_none()
        );
        assert!(diagnostics.waiting_since.is_none());

        let resumed = start + Duration::from_secs(1);
        assert!(diagnostics.poll(resumed, true, 1, &config).is_none());
        assert!(
            diagnostics
                .poll(
                    resumed + FIRST_NOTICE - Duration::from_millis(1),
                    true,
                    1,
                    &config
                )
                .is_none()
        );
        assert!(
            diagnostics
                .poll(resumed + FIRST_NOTICE, true, 1, &config)
                .is_some()
        );

        assert!(
            diagnostics
                .poll(
                    resumed + FIRST_NOTICE + Duration::from_millis(1),
                    false,
                    1,
                    &config,
                )
                .is_none()
        );
        assert!(diagnostics.waiting_since.is_none());
    }

    #[test]
    fn a_report_labels_each_missing_player() {
        let mut diagnostics = StallDiagnostics::new();
        let start = Instant::now();
        let config = config(vec![bot(0, "BlueBot"), bot(1, "OrangeBot")]);

        assert!(diagnostics.poll(start, true, 0b11, &config).is_none());
        let report = diagnostics
            .poll(start + FIRST_NOTICE, true, 0b11, &config)
            .expect("expected a notice");
        assert_eq!(report.missing.len(), 2);
        assert_eq!(report.missing[0].team, Some(0));
        assert_eq!(report.missing[0].name, "BlueBot");
        assert_eq!(report.missing[1].team, Some(1));
        assert_eq!(report.missing[1].name, "OrangeBot");
        assert!(report.to_string().contains("orange #1"));
    }

    #[test]
    fn unknown_players_get_fallback_labels() {
        let mut diagnostics = StallDiagnostics::new();
        let start = Instant::now();
        let config = config(Vec::new());
        let mask = 1_u64 << 63;

        assert!(diagnostics.poll(start, true, mask, &config).is_none());
        let report = diagnostics
            .poll(start + FIRST_NOTICE, true, mask, &config)
            .expect("expected a notice");
        assert_eq!(report.missing[0].index, 63);
        assert_eq!(report.missing[0].team, None);
        assert_eq!(report.missing[0].name, "player 63");
        assert!(report.to_string().contains("unknown team #63"));
    }

    #[test]
    fn custom_intervals_control_notices() {
        let mut diagnostics = StallDiagnostics::with_intervals(
            Duration::from_millis(100),
            Duration::from_millis(200),
        );
        let start = Instant::now();
        let config = config(Vec::new());

        assert!(diagnostics.poll(start, true, 1, &config).is_none());
        assert!(
            diagnostics
                .poll(start + Duration::from_millis(100), true, 1, &config)
                .is_some()
        );
        assert!(
            diagnostics
                .poll(start + Duration::from_millis(299), true, 1, &config)
                .is_none()
        );
        assert!(
            diagnostics
                .poll(start + Duration::from_millis(300), true, 1, &config)
                .is_some()
        );
    }
}
