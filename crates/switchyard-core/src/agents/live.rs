//! Ephemeral live output. Bounded and lossy by design: publishers never wait
//! for subscribers. Each session keeps only the text of the assistant
//! message currently streaming, so a reconnecting client can catch up on
//! in-progress output; completed messages live in the durable journal.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use switchyard_agents::{LiveChunk, LiveKind as AdapterLiveKind};
use switchyard_events::redact::StreamRedactor;
use switchyard_protocol::model::{LiveKind, LiveOutput};
use tokio::sync::broadcast;
use uuid::Uuid;

/// Maximum in-progress text retained per session.
const MAX_SNAPSHOT_BYTES: usize = 64 * 1024;

#[derive(Default)]
struct Buffer {
    seq: u64,
    /// Released (redacted) text of the message streaming now.
    text: String,
    truncated: bool,
    text_stream: StreamRedactor,
    thinking_stream: StreamRedactor,
}

#[derive(Clone)]
pub(crate) struct LiveHub {
    sender: broadcast::Sender<Arc<LiveOutput>>,
    buffers: Arc<Mutex<HashMap<Uuid, Buffer>>>,
}

impl LiveHub {
    pub fn new(capacity: usize) -> Self {
        let (sender, _) = broadcast::channel(capacity.max(1));
        Self { sender, buffers: Arc::default() }
    }

    /// Publishes a chunk. Text and thinking pass through a [`StreamRedactor`] (ADR
    /// 0051): what could still be the start of a secret is held back until it is
    /// complete and redacted, and released at the end of the message.
    pub fn publish(&self, session_id: Uuid, chunk: LiveChunk) {
        let mut out: Vec<(LiveKind, String)> = Vec::new();
        let seqs = {
            let Ok(mut buffers) = self.buffers.lock() else { return };
            let buffer = buffers.entry(session_id).or_default();
            match chunk.kind {
                AdapterLiveKind::Text => out.push((LiveKind::Text, buffer.text_stream.push(&chunk.text))),
                AdapterLiveKind::Thinking => {
                    out.push((LiveKind::Thinking, buffer.thinking_stream.push(&chunk.text)));
                }
                // The held tail of the finished message is released before it ends.
                AdapterLiveKind::MessageStop => {
                    out.push((LiveKind::Thinking, buffer.thinking_stream.finish()));
                    out.push((LiveKind::Text, buffer.text_stream.finish()));
                    out.push((LiveKind::MessageStop, String::new()));
                }
                AdapterLiveKind::MessageStart => {
                    // Text of a message that never ended is in the journal; not shown here.
                    buffer.text_stream.discard();
                    buffer.thinking_stream.discard();
                    out.push((LiveKind::MessageStart, String::new()));
                }
            }
            out.retain(|(kind, text)| {
                matches!(kind, LiveKind::MessageStart | LiveKind::MessageStop) || !text.is_empty()
            });
            let mut seqs = Vec::with_capacity(out.len());
            for (kind, text) in &out {
                buffer.seq += 1;
                seqs.push(buffer.seq);
                match kind {
                    // The complete message is journaled before `message_stop`, so
                    // nothing is "streaming" between messages (e.g. while a
                    // permission request waits for a decision).
                    LiveKind::MessageStart | LiveKind::MessageStop => {
                        buffer.text.clear();
                        buffer.truncated = false;
                    }
                    LiveKind::Text if buffer.text.len() + text.len() <= MAX_SNAPSHOT_BYTES => {
                        buffer.text.push_str(text);
                    }
                    LiveKind::Text => buffer.truncated = true,
                    _ => {}
                }
            }
            seqs
        };
        // No subscribers is fine: live output is not retained.
        for ((kind, text), seq) in out.into_iter().zip(seqs) {
            let _ = self.sender.send(Arc::new(LiveOutput { session_id, seq, kind, text, missed: None }));
        }
    }

    /// In-progress assistant text for `session_id` and its live sequence.
    pub fn snapshot(&self, session_id: Uuid) -> (String, u64) {
        self.buffers
            .lock()
            .ok()
            .and_then(|b| b.get(&session_id).map(|buf| (buf.text.clone(), buf.seq)))
            .unwrap_or_default()
    }

    /// Clears the in-progress text (turn finished or process exited).
    pub fn clear(&self, session_id: Uuid) {
        if let Ok(mut buffers) = self.buffers.lock()
            && let Some(buffer) = buffers.get_mut(&session_id)
        {
            buffer.text.clear();
            buffer.text_stream.discard();
            buffer.thinking_stream.discard();
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<LiveOutput>> {
        self.sender.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(kind: AdapterLiveKind, text: &str) -> LiveChunk {
        LiveChunk { kind, text: text.into() }
    }

    #[tokio::test]
    async fn snapshot_tracks_released_text_and_lagging_is_detected() {
        let hub = LiveHub::new(2);
        let s = Uuid::now_v7();
        let mut rx = hub.subscribe();
        hub.publish(s, chunk(AdapterLiveKind::MessageStart, ""));
        // The last three words are held back until more text follows.
        hub.publish(s, chunk(AdapterLiveKind::Text, "one two three four five "));
        hub.publish(s, chunk(AdapterLiveKind::Text, "six "));
        assert_eq!(hub.snapshot(s), ("one two three ".to_owned(), 3));
        // Capacity 2: the first chunk was overwritten for this slow receiver.
        assert!(matches!(rx.recv().await, Err(broadcast::error::RecvError::Lagged(1))));
        hub.publish(s, chunk(AdapterLiveKind::MessageStart, ""));
        assert_eq!(hub.snapshot(s).0, "");
    }

    #[test]
    fn snapshot_is_empty_after_message_stop() {
        let hub = LiveHub::new(8);
        let s = Uuid::now_v7();
        hub.publish(s, chunk(AdapterLiveKind::MessageStart, ""));
        hub.publish(s, chunk(AdapterLiveKind::Text, "I'll edit the file."));
        hub.publish(s, chunk(AdapterLiveKind::MessageStop, ""));
        // A permission request now waits; the finished message is in the journal.
        assert_eq!(hub.snapshot(s).0, "");
    }

    /// Everything sent so far: (text stream, thinking stream).
    fn drain(rx: &mut broadcast::Receiver<Arc<LiveOutput>>) -> (String, String) {
        let (mut text, mut thinking) = (String::new(), String::new());
        while let Ok(o) = rx.try_recv() {
            match o.kind {
                LiveKind::Thinking => thinking.push_str(&o.text),
                _ => text.push_str(&o.text),
            }
        }
        (text, thinking)
    }

    #[tokio::test]
    async fn live_text_and_snapshots_never_show_a_secret_even_split_across_chunks() {
        let secret = "ghp_Q7r8S9t0U1v2W3x4Y5z6A7b8C9d0E1f2G3h4";
        let line = format!("the token is {secret} in the env file");
        for cut in [3, 13, 17, 20, 40, line.len() - 2] {
            let hub = LiveHub::new(64);
            let s = Uuid::now_v7();
            let mut rx = hub.subscribe();
            hub.publish(s, chunk(AdapterLiveKind::MessageStart, ""));
            hub.publish(s, chunk(AdapterLiveKind::Text, &line[..cut]));
            hub.publish(s, chunk(AdapterLiveKind::Text, &line[cut..]));
            let mid = hub.snapshot(s).0;
            assert!(!mid.contains("ghp_Q7") && !mid.contains("G3h4"), "cut {cut}: snapshot {mid:?}");
            hub.publish(s, chunk(AdapterLiveKind::Thinking, &format!("maybe {}", &secret[..12])));
            hub.publish(s, chunk(AdapterLiveKind::Thinking, &format!("{} is it", &secret[12..])));
            hub.publish(s, chunk(AdapterLiveKind::MessageStop, ""));
            let (text, thinking) = drain(&mut rx);
            for shown in [&text, &thinking] {
                assert!(!shown.contains("ghp_Q7") && !shown.contains("G3h4"), "cut {cut}: {shown:?}");
            }
            assert_eq!(text, "the token is [redacted] in the env file", "cut {cut}");
            assert_eq!(thinking, "maybe [redacted] is it", "cut {cut}");
        }
    }
}
