//! Bounded incremental decoders for streamed model responses: Server-Sent
//! Events (OpenAI-compatible and Anthropic) and newline-delimited JSON
//! (Ollama). Both accept arbitrary chunk boundaries and reject any single
//! event or line longer than their limit.

/// One Server-Sent Event.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SseEvent {
    /// The `event:` field, if present.
    pub event: Option<String>,
    /// The `data:` lines joined with `\n`.
    pub data: String,
}

/// An event or line exceeded the decoder's byte limit, or was not UTF-8.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeError;

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stream event too large or not UTF-8")
    }
}

impl std::error::Error for DecodeError {}

/// Incremental line splitter shared by both decoders.
#[derive(Debug)]
struct Lines {
    buffer: Vec<u8>,
    limit: usize,
}

impl Lines {
    fn push(
        &mut self,
        chunk: &[u8],
        mut line: impl FnMut(&str) -> Result<(), DecodeError>,
    ) -> Result<(), DecodeError> {
        for &byte in chunk {
            if byte == b'\n' {
                let mut bytes = std::mem::take(&mut self.buffer);
                if bytes.last() == Some(&b'\r') {
                    bytes.pop();
                }
                let text = String::from_utf8(bytes).map_err(|_| DecodeError)?;
                line(&text)?;
            } else {
                if self.buffer.len() >= self.limit {
                    return Err(DecodeError);
                }
                self.buffer.push(byte);
            }
        }
        Ok(())
    }
}

/// Incremental Server-Sent Events decoder.
#[derive(Debug)]
pub struct SseDecoder {
    lines: Lines,
    current: SseEvent,
    has_data: bool,
    event_bytes: usize,
}

impl SseDecoder {
    /// A decoder rejecting events whose data exceeds `limit` bytes.
    pub fn new(limit: usize) -> Self {
        Self {
            lines: Lines {
                buffer: Vec::new(),
                limit,
            },
            current: SseEvent::default(),
            has_data: false,
            event_bytes: 0,
        }
    }

    /// Feed a chunk and return the events it completed.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<SseEvent>, DecodeError> {
        let mut events = Vec::new();
        let limit = self.lines.limit;
        let current = &mut self.current;
        let has_data = &mut self.has_data;
        let event_bytes = &mut self.event_bytes;
        self.lines.push(chunk, |line| {
            if line.is_empty() {
                if *has_data {
                    events.push(std::mem::take(current));
                } else {
                    *current = SseEvent::default();
                }
                *has_data = false;
                *event_bytes = 0;
                return Ok(());
            }
            if line.starts_with(':') {
                return Ok(());
            }
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "data" => {
                    *event_bytes += value.len() + 1;
                    if *event_bytes > limit {
                        return Err(DecodeError);
                    }
                    if *has_data {
                        current.data.push('\n');
                    }
                    current.data.push_str(value);
                    *has_data = true;
                }
                "event" => current.event = Some(value.to_owned()),
                _ => {}
            }
            Ok(())
        })?;
        Ok(events)
    }
}

/// Incremental newline-delimited decoder (NDJSON); empty lines are skipped.
#[derive(Debug)]
pub struct LineDecoder {
    lines: Lines,
}

impl LineDecoder {
    /// A decoder rejecting lines longer than `limit` bytes.
    pub fn new(limit: usize) -> Self {
        Self {
            lines: Lines {
                buffer: Vec::new(),
                limit,
            },
        }
    }

    /// Feed a chunk and return the complete non-empty lines.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<String>, DecodeError> {
        let mut out = Vec::new();
        self.lines.push(chunk, |line| {
            if !line.trim().is_empty() {
                out.push(line.to_owned());
            }
            Ok(())
        })?;
        Ok(out)
    }

    /// Return a final line that had no trailing newline, if any.
    pub fn finish(&mut self) -> Result<Option<String>, DecodeError> {
        let rest = std::mem::take(&mut self.lines.buffer);
        let text = String::from_utf8(rest).map_err(|_| DecodeError)?;
        Ok((!text.trim().is_empty()).then_some(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_handles_split_chunks_comments_and_multiline() {
        let mut decoder = SseDecoder::new(1024);
        let mut events = decoder.push(b": ping\r\nevent: a\r\ndata: one\r").unwrap();
        assert!(events.is_empty());
        events.extend(decoder.push(b"\ndata: two\n\ndata:[DONE]\n\n").unwrap());
        assert_eq!(
            events,
            vec![
                SseEvent {
                    event: Some("a".into()),
                    data: "one\ntwo".into()
                },
                SseEvent {
                    event: None,
                    data: "[DONE]".into()
                },
            ]
        );
    }

    #[test]
    fn oversized_events_and_lines_fail() {
        assert!(SseDecoder::new(8).push(b"data: 0123456789\n").is_err());
        let mut decoder = SseDecoder::new(8);
        assert!(decoder.push(b"data: 01234\ndata: 56789\n").is_err());
        assert!(LineDecoder::new(4).push(b"123456").is_err());
    }

    #[test]
    fn ndjson_lines() {
        let mut decoder = LineDecoder::new(64);
        assert_eq!(
            decoder.push(b"{\"a\":1}\n\n{\"b\"").unwrap(),
            vec!["{\"a\":1}"]
        );
        assert_eq!(decoder.push(b":2}").unwrap(), Vec::<String>::new());
        assert_eq!(decoder.finish().unwrap().as_deref(), Some("{\"b\":2}"));
    }
}
