//! A reply of chat's streamed into a Telegram message as it is written (decision D101). The
//! first words are sent with a cursor (`▍`), the message is edited at most once a second while
//! more comes, a reply longer than a message is finished there and goes on in the next, and the
//! end is one last edit without the cursor, so the reply is never sent twice. Every piece is
//! scrubbed as it streams: a secret split between two pieces is never shown in part. A reply
//! set aside for the user's own message is taken away.

use std::time::{Duration, Instant};

use nypi_vault::secrets::{SecretScrubber, StreamScrub};

use super::api::{EditOutcome, MAX_MESSAGE_CHARS, TelegramApi};

/// Shown at the end of a message while the reply is still being written.
const CURSOR: &str = " ▍";
/// How often a message is edited, at most.
pub(crate) const EDIT_EVERY: Duration = Duration::from_millis(1000);
/// The longest wait for Telegram's leave before the last edit is given up.
const LAST_WAIT: Duration = Duration::from_secs(10);

pub(crate) struct LiveReply {
    chat: i64,
    /// The message being edited, and what it shows now (cursor included).
    message: Option<(i64, String)>,
    /// The reply so far, scrubbed; its first `done` bytes are in finished messages.
    text: String,
    done: usize,
    stream: StreamScrub,
    last_edit: Option<Instant>,
    /// Telegram asked to wait until then.
    hold_until: Option<Instant>,
    /// The longest a message may be; Telegram's limit outside tests.
    max: usize,
}

impl LiveReply {
    pub(crate) fn new(chat: i64) -> LiveReply {
        LiveReply::with_limit(chat, MAX_MESSAGE_CHARS)
    }

    pub(crate) fn with_limit(chat: i64, max: usize) -> LiveReply {
        LiveReply {
            chat,
            message: None,
            text: String::new(),
            done: 0,
            stream: StreamScrub::default(),
            last_edit: None,
            hold_until: None,
            max,
        }
    }

    pub(crate) fn chat(&self) -> i64 {
        self.chat
    }

    /// Take in a piece of the reply.
    pub(crate) fn push(&mut self, scrubber: &SecretScrubber, piece: &str) {
        let safe = self.stream.push(scrubber, piece);
        self.text.push_str(&safe);
    }

    /// Whether there is something new to show and it is time to show it.
    pub(crate) fn due(&self, now: Instant) -> bool {
        let shown = self.message.as_ref().map_or("", |(_, shown)| shown.trim_end_matches(CURSOR));
        let pending =
            self.text[self.done..].trim_end() != shown.trim_end() && !self.text[self.done..].trim().is_empty();
        pending
            && self.last_edit.is_none_or(|at| now.duration_since(at) >= EDIT_EVERY)
            && self.hold_until.is_none_or(|until| now >= until)
    }

    /// Show what came so far, with the cursor.
    pub(crate) async fn show(&mut self, api: &TelegramApi) {
        self.flush(api, false).await;
    }

    /// The reply is complete: show it all without the cursor. Returns whether anything of it
    /// reached the chat (nothing does when it was empty).
    pub(crate) async fn finish(&mut self, api: &TelegramApi, scrubber: &SecretScrubber) -> bool {
        let rest = self.stream.finish(scrubber);
        self.text.push_str(&rest);
        self.flush(api, true).await;
        self.done > 0 || self.message.is_some()
    }

    /// The reply was set aside: take away what was shown of it.
    pub(crate) async fn cancel(&mut self, api: &TelegramApi) {
        if let Some((id, _)) = self.message.take()
            && !api.delete_message(self.chat, id).await
        {
            let _ = api.edit_text(self.chat, id, "(set aside to answer you first)").await;
        }
    }

    async fn flush(&mut self, api: &TelegramApi, last: bool) {
        // Too long for one message: finish this one where a line ends, and go on in the next.
        while self.text[self.done..].chars().count() > self.max.saturating_sub(CURSOR.chars().count()) {
            let rest = &self.text[self.done..];
            let limit = rest
                .char_indices()
                .nth(self.max.saturating_sub(CURSOR.chars().count()))
                .map_or(rest.len(), |(at, _)| at);
            let cut = rest[..limit].rfind('\n').filter(|at| *at > limit / 2).map_or(limit, |at| at + 1);
            let part = rest[..cut].to_string();
            if !self.put(api, &part, true).await {
                return;
            }
            self.message = None;
            self.done += cut;
        }
        let rest = self.text[self.done..].to_string();
        if !rest.trim().is_empty() {
            self.put(api, &rest, last).await;
        }
    }

    /// Have the current message show `text` (finished, or with the cursor). False when
    /// Telegram did not take it.
    async fn put(&mut self, api: &TelegramApi, text: &str, finished: bool) -> bool {
        let shown = if finished { text.trim_end().to_string() } else { format!("{}{CURSOR}", text.trim_end()) };
        self.last_edit = Some(Instant::now());
        let Some((id, before)) = self.message.clone() else {
            return match api.send_text_returning_id(self.chat, &shown).await {
                Ok(id) => {
                    self.message = Some((id, shown));
                    true
                }
                Err(error) => {
                    eprintln!("telegram: sendMessage failed: {error:#}");
                    false
                }
            };
        };
        if before == shown {
            return true;
        }
        let mut waited = false;
        loop {
            match api.edit_text(self.chat, id, &shown).await {
                Ok(EditOutcome::Edited | EditOutcome::Unchanged) => {
                    self.message = Some((id, shown));
                    return true;
                }
                // Asked to wait: a draft waits for the next round; the last edit waits once.
                Ok(EditOutcome::Wait(wait)) if finished && !waited => {
                    waited = true;
                    tokio::time::sleep(wait.min(LAST_WAIT)).await;
                }
                Ok(EditOutcome::Wait(wait)) => {
                    self.hold_until = Some(Instant::now() + wait);
                    return false;
                }
                // The user deleted it: the reply goes on in a new message.
                Ok(EditOutcome::Gone) => {
                    self.message = None;
                    return Box::pin(self.put(api, text, finished)).await;
                }
                Err(error) => {
                    eprintln!("telegram: {error:#}");
                    return false;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use nypi_vault::secrets::{Handle, Secret};
    use serde_json::Value;

    use super::super::api::tests::mock_bot_api_with;
    use super::*;

    type Calls = Arc<Mutex<Vec<(String, Value)>>>;

    fn texts(calls: &Calls, method: &str) -> Vec<String> {
        let calls = calls.lock().unwrap();
        calls
            .iter()
            .filter(|(called, _)| called == method)
            .map(|(_, body)| body["text"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    async fn api(limits: Vec<(&'static str, u64)>) -> (TelegramApi, Calls, Arc<Mutex<Vec<(i64, String)>>>) {
        let (sent, calls) = (Arc::default(), Calls::default());
        let base = mock_bot_api_with(vec![], Arc::clone(&sent), calls.clone(), Arc::new(Mutex::new(limits))).await;
        (TelegramApi::new(&base, "t"), calls, sent)
    }

    /// Pieces arriving faster than once a second are shown together; the end is one edit
    /// without the cursor, and the reply is sent once.
    #[tokio::test]
    async fn pieces_are_coalesced_and_the_end_is_one_edit_never_a_second_send() {
        let (api, calls, sent) = api(vec![]).await;
        let scrubber = SecretScrubber::default();
        let mut reply = LiveReply::new(7);
        let start = Instant::now();
        reply.push(&scrubber, "The backup ");
        assert!(reply.due(start));
        reply.show(&api).await;
        reply.push(&scrubber, "ran at ");
        reply.push(&scrubber, "02:00");
        assert!(!reply.due(Instant::now()), "within the second, pieces wait");
        assert!(reply.due(Instant::now() + EDIT_EVERY));
        reply.last_edit = Some(Instant::now() - EDIT_EVERY);
        reply.show(&api).await;
        assert!(reply.finish(&api, &scrubber).await);
        assert_eq!(texts(&calls, "sendMessage"), ["The backup ▍"]);
        assert_eq!(texts(&calls, "editMessageText"), ["The backup ran at 02:00 ▍", "The backup ran at 02:00"]);
        assert_eq!(sent.lock().unwrap().len(), 1, "sent once");

        // A reply that never had a draft is sent as it is, once.
        let mut short = LiveReply::new(7);
        short.push(&scrubber, "Yes.");
        assert!(short.finish(&api, &scrubber).await);
        assert_eq!(texts(&calls, "sendMessage").last().unwrap(), "Yes.");
        assert!(!LiveReply::new(7).finish(&api, &scrubber).await, "nothing written, nothing sent");
    }

    /// A reply longer than one message is finished there and goes on in the next.
    #[tokio::test]
    async fn a_long_reply_rolls_over_into_a_new_message() {
        let (api, calls, _) = api(vec![]).await;
        let scrubber = SecretScrubber::default();
        let mut reply = LiveReply::with_limit(7, 40);
        reply.push(&scrubber, "First line of the reply.\n");
        reply.show(&api).await;
        reply.push(&scrubber, "Second line, long enough to roll over.");
        assert!(reply.finish(&api, &scrubber).await);
        let sends = texts(&calls, "sendMessage");
        assert_eq!(sends.len(), 2, "{sends:?}");
        assert_eq!(
            texts(&calls, "editMessageText"),
            ["First line of the reply."],
            "the first finished without the cursor"
        );
        assert_eq!(sends[1], "Second line, long enough to roll over.");
        assert!(sends.iter().chain(&texts(&calls, "editMessageText")).all(|text| text.chars().count() <= 40));
    }

    /// Asked to wait, a draft waits for its next round and the last edit waits and lands.
    #[tokio::test]
    async fn telegrams_retry_after_is_honoured() {
        let (api, calls, _) = api(vec![("editMessageText", 1), ("editMessageText", 1)]).await;
        let scrubber = SecretScrubber::default();
        let mut reply = LiveReply::new(7);
        reply.push(&scrubber, "Working");
        reply.show(&api).await;
        reply.push(&scrubber, " on it");
        reply.last_edit = None;
        reply.show(&api).await;
        assert!(reply.hold_until.is_some());
        assert!(!reply.due(Instant::now()), "held while Telegram asked to wait");
        let started = Instant::now();
        assert!(reply.finish(&api, &scrubber).await);
        assert!(started.elapsed() >= Duration::from_millis(900), "the last edit waited");
        let edits = texts(&calls, "editMessageText");
        assert_eq!(edits.last().unwrap(), "Working on it");
    }

    /// A secret split between pieces never reaches the chat, and a reply set aside is taken away.
    #[tokio::test]
    async fn pieces_are_scrubbed_and_a_reply_set_aside_is_deleted() {
        let (api, calls, _) = api(vec![]).await;
        let handle = Handle::parse("cred://api/main").unwrap();
        let scrubber = SecretScrubber::new([(handle, Secret::new("tok-4f9a-very-secret"))]);
        let mut reply = LiveReply::new(7);
        reply.push(&scrubber, "Key: tok-4f9a-ve");
        reply.show(&api).await;
        reply.push(&scrubber, "ry-secret, done");
        assert!(reply.finish(&api, &scrubber).await);
        let everything: Vec<String> =
            texts(&calls, "sendMessage").into_iter().chain(texts(&calls, "editMessageText")).collect();
        assert!(everything.iter().all(|text| !text.contains("tok-4f9a")), "{everything:?}");
        assert_eq!(everything.last().unwrap(), "Key: [REDACTED:cred://api/main], done");

        let mut aside = LiveReply::new(7);
        aside.push(&scrubber, "Meanwhile");
        aside.show(&api).await;
        aside.cancel(&api).await;
        assert!(calls.lock().unwrap().iter().any(|(method, _)| method == "deleteMessage"));
    }
}
