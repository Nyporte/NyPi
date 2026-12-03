//! Incremental Server-Sent Events parser, for streams nobody here controls: one event is held to
//! `MAX_EVENT` bytes (decision D134), so a server that never ends a line, or never ends an event,
//! fails its stream instead of filling memory.

/// The most one event may hold: its data lines together, the line still arriving included. The
/// largest real ones are whole replies with encrypted reasoning or an image, far below this.
pub const MAX_EVENT: usize = 32 << 20;

/// One dispatched SSE event.
#[derive(Clone, Debug, PartialEq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

/// An event grew past the limit: the stream it came on is not worth reading further.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventTooLong {
    pub limit: usize,
}

impl std::fmt::Display for EventTooLong {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the server sent an event longer than {} MB", self.limit >> 20)
    }
}

impl std::error::Error for EventTooLong {}

/// Feed raw bytes with `push`; complete events come back as they finish.
pub struct SseParser {
    limit: usize,
    /// The line still arriving.
    buffer: Vec<u8>,
    event: Option<String>,
    /// The event's data lines so far, joined as they come; None before the first.
    data: Option<String>,
    last_id: Option<String>,
    retry_ms: Option<u64>,
}

impl Default for SseParser {
    fn default() -> Self {
        SseParser::with_limit(MAX_EVENT)
    }
}

impl SseParser {
    /// A parser whose events hold at most `limit` bytes.
    pub fn with_limit(limit: usize) -> SseParser {
        SseParser { limit, buffer: Vec::new(), event: None, data: None, last_id: None, retry_ms: None }
    }

    /// Take in `chunk`. The limit is checked before anything is added to what is held; past it
    /// the unfinished event is dropped, and the caller ends the stream. `last_event_id` still
    /// says where a new one may go on.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<SseEvent>, EventTooLong> {
        let mut out = Vec::new();
        let mut rest = chunk;
        while !rest.is_empty() {
            let newline = rest.iter().position(|b| *b == b'\n');
            let (piece, after) = match newline {
                Some(at) => (&rest[..at], &rest[at + 1..]),
                None => (rest, &rest[rest.len()..]),
            };
            rest = after;
            let held = self.event.as_ref().map_or(0, String::len) + self.data.as_ref().map_or(0, String::len);
            if held + self.buffer.len() + piece.len() > self.limit {
                (self.buffer, self.data, self.event) = (Vec::new(), None, None);
                return Err(EventTooLong { limit: self.limit });
            }
            self.buffer.extend_from_slice(piece);
            if newline.is_some() {
                let line = std::mem::take(&mut self.buffer);
                let line = line.strip_suffix(b"\r").unwrap_or(&line);
                out.extend(self.line(&String::from_utf8_lossy(line)));
            }
        }
        Ok(out)
    }

    /// The latest `id` field seen, which persists across events: what a reconnect sends as
    /// `Last-Event-ID` to resume the stream.
    pub fn last_event_id(&self) -> Option<&str> {
        self.last_id.as_deref()
    }

    /// The server's latest `retry` field: how long to wait before reconnecting.
    pub fn retry_ms(&self) -> Option<u64> {
        self.retry_ms
    }

    /// Flush a final event that was not followed by a blank line.
    pub fn finish(&mut self) -> Option<SseEvent> {
        if !self.buffer.is_empty() {
            let rest = String::from_utf8_lossy(&std::mem::take(&mut self.buffer)).into_owned();
            if let Some(event) = self.line(rest.trim_end_matches('\r')) {
                return Some(event);
            }
        }
        self.dispatch()
    }

    fn line(&mut self, line: &str) -> Option<SseEvent> {
        if line.is_empty() {
            return self.dispatch();
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "event" => self.event = Some(value.to_string()),
            "data" => match &mut self.data {
                Some(data) => {
                    data.push('\n');
                    data.push_str(value);
                }
                None => self.data = Some(value.to_string()),
            },
            "id" if !value.contains('\0') => self.last_id = Some(value.to_string()),
            "retry" => {
                if let Ok(ms) = value.parse() {
                    self.retry_ms = Some(ms);
                }
            }
            _ => {}
        }
        None
    }

    fn dispatch(&mut self) -> Option<SseEvent> {
        let (event, data) = (self.event.take(), self.data.take());
        (event.is_some() || data.is_some()).then(|| SseEvent { event, data: data.unwrap_or_default() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_events_split_across_chunks() {
        let mut parser = SseParser::default();
        assert!(parser.push(b"event: ping\r\nda").unwrap().is_empty());
        let events = parser.push(b"ta: {\"a\":1}\r\n\r\ndata: x\n: comment\ndata: y\n\n").unwrap();
        assert_eq!(
            events,
            vec![
                SseEvent { event: Some("ping".into()), data: "{\"a\":1}".into() },
                SseEvent { event: None, data: "x\ny".into() },
            ]
        );
        assert!(parser.push(b"id: 7\nretry: 1500\ndata: z\n\nid: 8\n\n").unwrap().len() == 1);
        assert_eq!(
            (parser.last_event_id(), parser.retry_ms()),
            (Some("8"), Some(1500)),
            "an id-only event still counts"
        );
        assert!(parser.push(b"data: [DONE]").unwrap().is_empty());
        assert_eq!(parser.finish(), Some(SseEvent { event: None, data: "[DONE]".into() }));
    }

    /// A stream without newlines, and one whose event never ends, fail at the limit; the events
    /// before it are whole, and a parser used again starts clean.
    #[test]
    fn an_event_is_held_to_its_limit() {
        let mut parser = SseParser::with_limit(64);
        assert_eq!(parser.push(b"id: 3\ndata: ok\n\n").unwrap().len(), 1);
        assert!(parser.push(&[b'x'; 64]).unwrap().is_empty());
        assert_eq!(parser.push(b"x"), Err(EventTooLong { limit: 64 }));
        assert!(parser.buffer.capacity() == 0);

        let mut lines = 0;
        while parser.push(b"data:\n").is_ok() {
            lines += 1;
            assert!(lines <= 64, "empty data lines count");
        }
        assert_eq!(parser.push(b"data: again\n\n").unwrap()[0].data, "again");
        assert_eq!(parser.last_event_id(), Some("3"));
        // Many events in one chunk are each held to the limit, not the chunk.
        assert_eq!(parser.push("data: small\n\n".repeat(50).as_bytes()).unwrap().len(), 50);
    }
}
