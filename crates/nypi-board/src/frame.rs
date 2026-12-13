//! Server-sent events as the live streams send them: one event, scrubbed whole and written as its
//! `event:`/`data:` frame (decision D86), and the frames every stream shares (the home screen, the
//! traces that changed, a flight's pieces), each made once for all the streams that send it
//! rather than once for each of them.
//!
//! Secrets stay current (decision D87): a shared frame is kept with the `Arc<SecretScrubber>` it
//! was scrubbed with, and is reused only while `LiveScrubber::current` still hands out that very
//! scrubber (`Arc::ptr_eq`). Holding the `Arc` keeps its address from being reused by a later
//! scrubber, so a frame can never be taken for current by an address that came back. A secret
//! added to the store makes a new scrubber, and the next stream to send the frame scrubs it anew
//! with that one: a frame made before the secret was known is never sent after.

use std::sync::{Arc, Mutex};

use bytes::Bytes;
use nypi_board_proto::LiveEvent;
use nypi_vault::secrets::SecretScrubber;

/// The name of `event`'s `event:` line, as the page listens for it.
fn name(event: &LiveEvent) -> &'static str {
    match event {
        LiveEvent::Now { .. } => "now",
        LiveEvent::Task { .. } => "task",
        LiveEvent::Chat { .. } => "chat",
        LiveEvent::ChatTurns { .. } => "chatTurns",
        LiveEvent::Activation { .. } => "activation",
        LiveEvent::Plane { .. } => "plane",
        LiveEvent::PlaneDelta { .. } => "planeDelta",
        LiveEvent::PlaneTool { .. } => "planeTool",
        LiveEvent::PlaneEnd { .. } => "planeEnd",
        LiveEvent::Traces { .. } => "traces",
    }
}

/// `data` (JSON text) as the frame of `event`. JSON text holds no raw newline (one in a string is
/// written `\n`), so it is one `data:` line.
fn framed(event: &LiveEvent, data: &str) -> Bytes {
    Bytes::from(format!("event: {}\ndata: {data}\n\n", name(event)))
}

/// One event scrubbed whole by `scrubber` (its strings, before it is serialized: `scrub_json`),
/// as its frame; None when it cannot be written as JSON, so a broken event is left out rather
/// than sent empty.
pub fn render(scrubber: &SecretScrubber, event: &LiveEvent) -> Option<Bytes> {
    let data = scrubber.scrub_json(event).ok()?;
    Some(framed(event, &data))
}

/// A frame as it was made, with the scrubber that made it.
struct Rendered {
    by: Arc<SecretScrubber>,
    frame: Option<Bytes>,
}

/// An event every stream may send, with its frame made once per scrubber (module doc).
pub struct Shared {
    event: LiveEvent,
    /// The scrubber everything the event carries from outside was scrubbed with as it was made,
    /// when that is all of it (`Shared::scrubbed`): its frame is then written as it is while that
    /// scrubber is current.
    scrubbed_by: Option<Arc<SecretScrubber>>,
    /// The frame, made by the first stream to send it. Held while a frame is made, so the streams
    /// that ask at the same moment wait for it instead of each making their own.
    rendered: Mutex<Option<Rendered>>,
}

impl Shared {
    /// An event whose frame is scrubbed whole when it is first sent.
    pub fn new(event: LiveEvent) -> Arc<Shared> {
        Arc::new(Shared { event, scrubbed_by: None, rendered: Mutex::new(None) })
    }

    /// An event whose every string from outside was scrubbed by `by` already, as it was made: a
    /// flight's piece, which the hub scrubs as it streams (`hub::Flying`, decision D101), across
    /// the pieces, where scrubbing one piece alone could not find a secret split between two.
    /// What else it carries is the board's own (its plane, the flight's id, its sequence number).
    /// Its frame is written without scrubbing it again while `by` is current; after the secrets
    /// changed it is scrubbed whole like any other (fail closed).
    pub fn scrubbed(event: LiveEvent, by: Arc<SecretScrubber>) -> Arc<Shared> {
        Arc::new(Shared { event, scrubbed_by: Some(by), rendered: Mutex::new(None) })
    }

    pub fn event(&self) -> &LiveEvent {
        &self.event
    }

    /// The frame as `current` (the store's scrubber now) has it: the one made already when it was
    /// made with `current`, else made now and kept for the streams after.
    pub fn frame(&self, current: &Arc<SecretScrubber>) -> Option<Bytes> {
        let mut rendered = self.rendered.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(kept) = rendered.as_ref()
            && Arc::ptr_eq(&kept.by, current)
        {
            return kept.frame.clone();
        }
        let frame = match &self.scrubbed_by {
            Some(by) if Arc::ptr_eq(by, current) => {
                serde_json::to_string(&self.event).ok().map(|data| framed(&self.event, &data))
            }
            _ => render(current, &self.event),
        };
        *rendered = Some(Rendered { by: current.clone(), frame: frame.clone() });
        frame
    }

    /// The scrubber the kept frame was made with, for the tests.
    #[cfg(test)]
    pub fn made_with(&self) -> Option<Arc<SecretScrubber>> {
        self.rendered.lock().unwrap().as_ref().map(|kept| kept.by.clone())
    }
}

#[cfg(test)]
mod tests {
    use nypi_board_proto::Plane;
    use nypi_vault::secrets::{Handle, Secret};

    use super::*;

    fn with(secret: &str) -> Arc<SecretScrubber> {
        Arc::new(SecretScrubber::new([(Handle::parse("cred://api/main").unwrap(), Secret::new(secret))]))
    }

    fn delta(text: &str) -> LiveEvent {
        LiveEvent::PlaneDelta { plane: Plane::Chat, id: "c-1".into(), seq: 1, thinking: false, text: text.into() }
    }

    /// A shared frame is made once for every stream while the secrets stay as they are, and made
    /// again, scrubbed with the new ones, as soon as they change: a secret added after the frame
    /// was made is still taken out.
    #[test]
    fn a_shared_frame_is_made_once_per_scrubber_and_again_when_secrets_change() {
        let before = Arc::new(SecretScrubber::default());
        let shared = Shared::new(delta("the key is tok-added-later"));
        let first = shared.frame(&before).unwrap();
        let again = shared.frame(&before).unwrap();
        assert!(first.as_ptr() == again.as_ptr(), "the second stream shares the first's bytes");
        assert!(String::from_utf8_lossy(&first).starts_with("event: planeDelta\ndata: {"));
        assert!(String::from_utf8_lossy(&first).contains("tok-added-later"), "nothing to take out yet");

        // The store gained the secret: a new scrubber, never the frame made before it.
        let after = with("tok-added-later");
        let fresh = String::from_utf8_lossy(&shared.frame(&after).unwrap()).into_owned();
        assert!(!fresh.contains("tok-added-later") && fresh.contains("[REDACTED:cred://api/main]"), "{fresh}");
        assert!(Arc::ptr_eq(&shared.made_with().unwrap(), &after));
        // An equal scrubber that is another one is not taken for the same.
        let other = with("tok-added-later");
        assert!(!String::from_utf8_lossy(&shared.frame(&other).unwrap()).contains("tok-added-later"));
    }

    /// A flight's piece scrubbed as it streamed is written as it is while its scrubber is current,
    /// and scrubbed whole once the secrets changed after it was made (fail closed).
    #[test]
    fn a_piece_scrubbed_as_it_streamed_is_scrubbed_again_only_after_the_secrets_changed() {
        let streamed = with("tok-old");
        // As the hub hands it on: scrubbed with `streamed`, so its text no longer holds that one.
        let shared = Shared::scrubbed(delta("[REDACTED:cred://api/main] then tok-new-one"), streamed.clone());
        let same = String::from_utf8_lossy(&shared.frame(&streamed).unwrap()).into_owned();
        assert!(same.contains("tok-new-one"), "not a secret of the store it was scrubbed by: {same}");
        let rotated = with("tok-new-one");
        let fresh = String::from_utf8_lossy(&shared.frame(&rotated).unwrap()).into_owned();
        assert!(!fresh.contains("tok-new-one"), "{fresh}");
    }
}
