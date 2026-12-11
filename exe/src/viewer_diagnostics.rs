//! Report viewer connection changes and new sender errors without repeats.
//!
//! The caller polls the published `rocketsim_vis` 0.4.3 diagnostics. The caller
//! must not poll in headless mode. The caller resets this state when it removes
//! the viewer or starts a new match.

use std::fmt;

use rocketsim_vis::{SenderDiagnostics, SenderError, SenderErrorKind};

/// The current viewer connection state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ViewerStatus {
    /// The viewer is not connected yet.
    #[default]
    Starting,
    /// The viewer is connected.
    Connected,
    /// The viewer was connected and is now disconnected.
    Disconnected,
}

/// One viewer state change or new sender error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewerEvent {
    /// The first poll did not find a connection.
    Starting,
    /// The first connection is ready.
    Connected,
    /// An existing connection stopped.
    Disconnected,
    /// A disconnected viewer connected again.
    Recovered,
    /// The sender reported an error that was not reported before.
    Error(SenderError),
}

impl ViewerEvent {
    /// Return a human-neutral message for logs.
    pub fn message(&self) -> String {
        match self {
            Self::Starting => "Waiting for the viewer connection.".to_owned(),
            Self::Connected => "The viewer is connected.".to_owned(),
            Self::Disconnected => "The viewer disconnected. The match continues.".to_owned(),
            Self::Recovered => "The viewer reconnected.".to_owned(),
            Self::Error(error) => match error.kind {
                SenderErrorKind::Connection => {
                    format!("The viewer connection failed: {}", error.message)
                }
                SenderErrorKind::Encode => {
                    format!("The viewer could not encode a message: {}", error.message)
                }
            },
        }
    }
}

impl fmt::Display for ViewerEvent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

/// Track viewer connection changes and new sender errors.
///
/// A connection change produces one event. A sender error produces one event
/// for each new `last_error` value. A repeat of the same value produces no
/// event. Coalesced frames are normal sampling and produce no event.
pub struct ViewerDiagnostics {
    status: ViewerStatus,
    has_connected: bool,
    announced_start: bool,
    observed_error: Option<SenderError>,
}

impl Default for ViewerDiagnostics {
    fn default() -> Self {
        Self::new()
    }
}

impl ViewerDiagnostics {
    /// Create diagnostics in the starting state.
    pub const fn new() -> Self {
        Self {
            status: ViewerStatus::Starting,
            has_connected: false,
            announced_start: false,
            observed_error: None,
        }
    }

    /// Return to the starting state and forget reported events.
    ///
    /// Call this when the caller removes the viewer or starts a new match.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Return the current connection state.
    pub const fn status(&self) -> ViewerStatus {
        self.status
    }

    /// Consume one diagnostics snapshot and return new events.
    ///
    /// Return no events for `None`. The caller must not poll in headless mode.
    /// Return `Starting` once when no connection is ready. Return `Connected`
    /// for the first connection. Return `Disconnected` once for each lost
    /// connection. Return `Recovered` after a lost connection returns. Report
    /// each new `last_error` value once.
    pub fn poll(&mut self, diagnostics: Option<SenderDiagnostics>) -> Vec<ViewerEvent> {
        let Some(diagnostics) = diagnostics else {
            return Vec::new();
        };

        let mut events = Vec::new();
        if diagnostics.connected {
            if self.status() != ViewerStatus::Connected {
                if self.has_connected {
                    events.push(ViewerEvent::Recovered);
                } else {
                    events.push(ViewerEvent::Connected);
                }
                self.has_connected = true;
                self.status = ViewerStatus::Connected;
            }
        } else if self.status() == ViewerStatus::Connected {
            events.push(ViewerEvent::Disconnected);
            self.status = ViewerStatus::Disconnected;
        } else if !self.has_connected && !self.announced_start {
            events.push(ViewerEvent::Starting);
            self.announced_start = true;
        }

        if diagnostics.last_error != self.observed_error {
            self.observed_error = diagnostics.last_error.clone();
            if let Some(error) = diagnostics.last_error {
                events.push(ViewerEvent::Error(error));
            }
        }

        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(connected: bool) -> SenderDiagnostics {
        SenderDiagnostics {
            connected,
            ..SenderDiagnostics::default()
        }
    }

    fn error(kind: SenderErrorKind, message: &str) -> SenderError {
        SenderError {
            kind,
            message: message.to_owned(),
        }
    }

    #[test]
    fn reports_starting_once_then_connects() {
        let mut diagnostics = ViewerDiagnostics::new();
        assert_eq!(diagnostics.status(), ViewerStatus::Starting);

        assert_eq!(
            diagnostics.poll(Some(snapshot(false))),
            vec![ViewerEvent::Starting]
        );
        assert!(diagnostics.poll(Some(snapshot(false))).is_empty());

        assert_eq!(
            diagnostics.poll(Some(snapshot(true))),
            vec![ViewerEvent::Connected]
        );
        assert_eq!(diagnostics.status(), ViewerStatus::Connected);
        assert!(diagnostics.poll(Some(snapshot(true))).is_empty());
    }

    #[test]
    fn a_direct_connection_reports_connected() {
        let mut diagnostics = ViewerDiagnostics::new();
        assert_eq!(
            diagnostics.poll(Some(snapshot(true))),
            vec![ViewerEvent::Connected]
        );
    }

    #[test]
    fn reports_disconnect_and_recovery_once() {
        let mut diagnostics = ViewerDiagnostics::new();

        assert_eq!(
            diagnostics.poll(Some(snapshot(true))),
            vec![ViewerEvent::Connected]
        );
        assert_eq!(
            diagnostics.poll(Some(snapshot(false))),
            vec![ViewerEvent::Disconnected]
        );
        assert_eq!(diagnostics.status(), ViewerStatus::Disconnected);
        assert!(diagnostics.poll(Some(snapshot(false))).is_empty());

        assert_eq!(
            diagnostics.poll(Some(snapshot(true))),
            vec![ViewerEvent::Recovered]
        );
        assert_eq!(diagnostics.status(), ViewerStatus::Connected);
        assert!(diagnostics.poll(Some(snapshot(true))).is_empty());

        assert_eq!(
            diagnostics.poll(Some(snapshot(false))),
            vec![ViewerEvent::Disconnected]
        );
        assert_eq!(
            diagnostics.poll(Some(snapshot(true))),
            vec![ViewerEvent::Recovered]
        );
    }

    #[test]
    fn a_disconnect_does_not_repeat_starting() {
        let mut diagnostics = ViewerDiagnostics::new();

        assert_eq!(
            diagnostics.poll(Some(snapshot(true))),
            vec![ViewerEvent::Connected]
        );
        assert_eq!(
            diagnostics.poll(Some(snapshot(false))),
            vec![ViewerEvent::Disconnected]
        );
        assert!(diagnostics.poll(Some(snapshot(false))).is_empty());
    }

    #[test]
    fn reports_each_new_error_once() {
        let mut diagnostics = ViewerDiagnostics::new();
        let first = error(SenderErrorKind::Connection, "connection closed");
        let mut snapshot = snapshot(true);
        snapshot.last_error = Some(first.clone());

        assert_eq!(
            diagnostics.poll(Some(snapshot.clone())),
            vec![ViewerEvent::Connected, ViewerEvent::Error(first)]
        );
        assert!(diagnostics.poll(Some(snapshot.clone())).is_empty());

        let second = error(SenderErrorKind::Encode, "bad frame");
        snapshot.last_error = Some(second.clone());
        assert_eq!(
            diagnostics.poll(Some(snapshot.clone())),
            vec![ViewerEvent::Error(second.clone())]
        );

        snapshot.last_error = None;
        assert!(diagnostics.poll(Some(snapshot.clone())).is_empty());

        snapshot.last_error = Some(second.clone());
        assert_eq!(
            diagnostics.poll(Some(snapshot)),
            vec![ViewerEvent::Error(second)]
        );
    }

    #[test]
    fn coalesced_frames_do_not_create_events() {
        let mut diagnostics = ViewerDiagnostics::new();
        assert_eq!(
            diagnostics.poll(Some(snapshot(true))),
            vec![ViewerEvent::Connected]
        );

        let snapshot = SenderDiagnostics {
            connected: true,
            frames_published: 100,
            frames_sent: 10,
            frames_coalesced: 50,
            frames_dropped: 5,
            connect_failures: 2,
            last_error: None,
        };
        let events = diagnostics.poll(Some(snapshot));
        assert!(events.is_empty());
        assert!(
            events
                .iter()
                .all(|event| !event.message().contains("coalesc"))
        );
    }

    #[test]
    fn none_and_reset_are_safe() {
        let mut diagnostics = ViewerDiagnostics::new();
        assert!(diagnostics.poll(None).is_empty());
        assert_eq!(diagnostics.status(), ViewerStatus::Starting);

        assert_eq!(
            diagnostics.poll(Some(snapshot(true))),
            vec![ViewerEvent::Connected]
        );
        diagnostics.reset();
        assert_eq!(diagnostics.status(), ViewerStatus::Starting);
        assert_eq!(
            diagnostics.poll(Some(snapshot(false))),
            vec![ViewerEvent::Starting]
        );
    }

    #[test]
    fn messages_are_human_neutral() {
        let events = [
            ViewerEvent::Starting,
            ViewerEvent::Connected,
            ViewerEvent::Disconnected,
            ViewerEvent::Recovered,
            ViewerEvent::Error(error(SenderErrorKind::Connection, "refused")),
            ViewerEvent::Error(error(SenderErrorKind::Encode, "bad frame")),
        ];

        for event in events {
            let message = event.message();
            assert!(!message.is_empty());
            assert!(!message.to_lowercase().contains("human"));
            assert!(!message.to_lowercase().contains("coalesc"));
        }
    }
}
