//! Alerts (principle A3): what the user must hear about promptly, delivered to the front end
//! as they are raised, and the newest few kept for reading back (decision D114), so chat's
//! status and `inspect_system` can say what went wrong lately without a tool of their own.

use std::collections::VecDeque;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertLevel {
    /// Something the user asked to be told (a reminder, a scheduled result), not a problem.
    Notice,
    Warning,
    Error,
}

/// Something the user must hear about promptly (principle A3).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Alert {
    pub level: AlertLevel,
    pub message: String,
    /// Empty on a record written without it, so a reader still shows the alert rather than
    /// dropping it for want of a time.
    #[serde(default)]
    pub at: String,
}

impl Alert {
    pub fn new(level: AlertLevel, message: impl Into<String>) -> Self {
        Alert { level, message: message.into(), at: chrono::Utc::now().to_rfc3339() }
    }
}

/// Alerts an Inspector keeps for reading back.
const RECENT_ALERTS: usize = 20;

/// Where an Inspector's alerts go, and the newest of them, oldest first.
pub(super) struct AlertRing {
    sender: mpsc::UnboundedSender<Alert>,
    recent: Mutex<VecDeque<Alert>>,
}

impl AlertRing {
    pub(super) fn new(sender: mpsc::UnboundedSender<Alert>) -> AlertRing {
        AlertRing { sender, recent: Mutex::new(VecDeque::new()) }
    }

    /// Keep `alert` among the newest, then deliver it.
    pub(super) fn raise(&self, alert: Alert) {
        {
            let mut recent = self.recent.lock().unwrap();
            recent.push_back(alert.clone());
            while recent.len() > RECENT_ALERTS {
                recent.pop_front();
            }
        }
        let _ = self.sender.send(alert);
    }

    /// Deliver `alert` without keeping it: what the Inspector says of itself (a rule that did
    /// not parse, the audit log that could not be written), which no record holds either.
    pub(super) fn deliver(&self, alert: Alert) {
        let _ = self.sender.send(alert);
    }

    /// Up to `limit` of the newest alerts, newest first.
    pub(super) fn recent(&self, limit: usize) -> Vec<Alert> {
        self.recent.lock().unwrap().iter().rev().take(limit).cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ring_keeps_the_newest_and_delivers_every_one() {
        let (sender, mut delivered) = mpsc::unbounded_channel();
        let ring = AlertRing::new(sender);
        for n in 0..25 {
            ring.raise(Alert::new(AlertLevel::Warning, format!("a{n}")));
        }
        ring.deliver(Alert::new(AlertLevel::Error, "not kept"));
        let recent: Vec<String> = ring.recent(100).into_iter().map(|alert| alert.message).collect();
        assert_eq!(recent.len(), RECENT_ALERTS);
        assert_eq!((recent[0].as_str(), recent[19].as_str()), ("a24", "a5"), "newest first, oldest gone");
        assert_eq!(ring.recent(2).len(), 2);
        let mut count = 0;
        while delivered.try_recv().is_ok() {
            count += 1;
        }
        assert_eq!(count, 26, "every alert reaches the front end");
    }

    #[test]
    fn an_alert_without_a_time_still_reads() {
        let alert: Alert =
            serde_json::from_value(serde_json::json!({ "level": "error", "message": "no chat" })).unwrap();
        assert_eq!((alert.level, alert.message.as_str(), alert.at.as_str()), (AlertLevel::Error, "no chat", ""));
    }
}
