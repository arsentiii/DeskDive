//! Opt-in tracing for a single standalone brain. No raw provider payloads.
use super::{Brain, BrainEvent, BrainInput, Ctx, Input, ModelError, Output, brain::Usage};
use crate::{config::memory::contains_sensitive_memory, control::Update};
use futures::{StreamExt, future::BoxFuture, stream};
use serde_json::Value;
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

struct Trace {
    started: Instant,
    requests: AtomicU64,
    write: Box<dyn Fn(&str) + Send + Sync>,
}

// Only polls of this specific model stream can add transport details. Other
// tasks (including other roles using the same HTTP client) never inherit it.
tokio::task_local! {
    static ACTIVE: Arc<Trace>;
}

const MAX_TEXT: usize = 2048;

fn sensitive(text: &str) -> bool {
    if contains_sensitive_memory(text) {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    lower.contains(";base64,")
        || lower.contains("x-api-key")
        || lower.contains("x-goog-api-key")
        || lower.contains("?key=")
        || lower.contains("&key=")
        || text.split("://").skip(1).any(|url| {
            url.chars()
                .take_while(|c| !c.is_whitespace() && !matches!(c, '/' | '?' | '#'))
                .any(|c| c == '@')
        })
}

// Inspect strings before JSON escaping can hide quoted credential names.
fn sensitive_payload(value: &Value) -> bool {
    match value {
        Value::String(text) => sensitive(text),
        Value::Array(items) => items.iter().any(sensitive_payload),
        Value::Object(fields) => fields.values().any(sensitive_payload),
        _ => false,
    }
}

fn safe(text: &str) -> String {
    if sensitive(text) {
        return "[redacted]".into();
    }
    let mut chars = text.chars();
    let mut out: String = chars
        .by_ref()
        .take(MAX_TEXT)
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                ' '
            } else {
                c
            }
        })
        .collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

impl Trace {
    fn line(&self, label: &str, message: &str) {
        (self.write)(&format!(
            "[dev +{}ms] {label} {}",
            self.started.elapsed().as_millis(),
            safe(message)
        ));
    }

    fn command(&self, label: &str, id: &str, payload: Value) {
        let label = format!("{label} {}", safe(id));
        if sensitive_payload(&payload) {
            self.line(&label, "[redacted]");
        } else {
            self.line(&label, &payload.to_string());
        }
    }

    fn input(&self, input: &BrainInput) {
        match input {
            BrainInput::Text(text) => self.line("input", text),
            BrainInput::Observation { observation, .. } => self.line(
                "frame",
                &format!(
                    "{} {}x{}",
                    observation.observation_id,
                    observation.frame.width(),
                    observation.frame.height()
                ),
            ),
            BrainInput::ToolResult { command_id, result } => {
                self.command("result", command_id, result.wire_payload())
            }
            _ => {}
        }
    }

    fn event(&self, event: &Result<BrainEvent, ModelError>) {
        match event {
            Ok(BrainEvent::Update { envelope, update }) => {
                if let Ok(action) = serde_json::to_value(update) {
                    self.command("action", &envelope.command_id, action);
                }
            }
            Ok(BrainEvent::FrameDelivery { delivery, .. }) => {
                self.line("delivery", &format!("{delivery:?}"))
            }
            Ok(BrainEvent::ToolWithdrawn { command_id, .. }) => self.line("withdrawn", command_id),
            Ok(BrainEvent::Finished) => self.line("turn", "finished"),
            Ok(BrainEvent::Interrupted) => self.line("turn", "interrupted"),
            Err(err) => self.line("error", &err.to_string()),
            _ => {}
        }
    }
}

pub(super) fn request(model: Option<&str>, image: bool, retry: bool) {
    let _ = ACTIVE.try_with(|trace| {
        let n = trace.requests.fetch_add(1, Ordering::Relaxed) + 1;
        let model = model.unwrap_or("default");
        trace.line(
            "request",
            &format!(
                "#{n} model={model} images={} retry={retry}",
                u8::from(image)
            ),
        );
    });
}

pub(super) fn account_backoff(attempt: usize, seconds: u64) {
    let _ = ACTIVE.try_with(|trace| {
        trace.line(
            "retry",
            &format!("HTTP 401 (InvalidAccountStatus) in {seconds}s ({attempt}/3)"),
        );
    });
}

pub(super) fn http_status(status: u16, elapsed: Duration) {
    let _ = ACTIVE.try_with(|trace| {
        trace.line(
            "HTTP",
            &format!("{status} headers in {}ms", elapsed.as_millis()),
        );
    });
}

pub(super) fn public_summary(summary: &Value) {
    let _ = ACTIVE.try_with(|trace| {
        for part in summary.as_array().into_iter().flatten() {
            if part["type"] == "summary_text"
                && let Some(text) = part["text"].as_str()
            {
                trace.line("summary", text);
            }
        }
    });
}

struct Traced {
    inner: Arc<dyn Brain>,
    trace: Arc<Trace>,
}

/// Trace model inputs, normalized tool calls and results in memory. The caller
/// chooses a sink. User text and public model replies may contain private data.
pub fn trace(
    inner: Arc<dyn Brain>,
    write: impl Fn(&str) + Send + Sync + 'static,
) -> Arc<dyn Brain> {
    Arc::new(Traced {
        inner,
        trace: Arc::new(Trace {
            started: Instant::now(),
            requests: AtomicU64::new(0),
            write: Box::new(write),
        }),
    })
}

impl Brain for Traced {
    fn retire_session<'a>(&'a self, id: &'a str) -> BoxFuture<'a, ()> {
        self.inner.retire_session(id)
    }

    fn usage(&self) -> Usage {
        self.inner.usage()
    }

    fn open(&self, ctx: Ctx, input: Input<BrainInput>) -> Output<BrainEvent> {
        let trace = self.trace.clone();
        let input = input.inspect(move |item| trace.input(item)).boxed();
        let mut events = self.inner.open(ctx, input);
        let trace = self.trace.clone();
        let mut text = String::new();
        let mut remaining = MAX_TEXT + 1;
        stream::poll_fn(move |cx| {
            let next = ACTIVE.sync_scope(trace.clone(), || events.poll_next_unpin(cx));
            if let std::task::Poll::Ready(event) = &next {
                // Partial arguments are private and do not end a reply.
                if let Some(Ok(BrainEvent::Update {
                    update: Update::Begin(_) | Update::Delta(_),
                    ..
                })) = event
                {
                    return next;
                }
                if let Some(Ok(BrainEvent::TextDelta(delta))) = event {
                    // Redact after joining fragments, even when a token spans chunks.
                    for c in delta.chars().take(remaining) {
                        text.push(c);
                        remaining -= 1;
                    }
                } else {
                    if !text.is_empty()
                        && !matches!(
                            event,
                            Some(Ok(BrainEvent::EpochStarted { .. }
                                | BrainEvent::FrameDelivery { .. }
                                | BrainEvent::BarrierReady(_)
                                | BrainEvent::Audio(_)))
                        )
                    {
                        trace.line("reply", &text);
                        text.clear();
                        remaining = MAX_TEXT + 1;
                    }
                    if let Some(event) = event {
                        trace.event(event);
                    }
                }
            }
            next
        })
        .boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_limit_unicode_and_strip_terminal_controls_and_known_secrets() {
        assert_eq!(safe("a\n\x1b[2J\u{202e}b"), "a  [2J b");
        assert_eq!(
            safe(&"潮".repeat(MAX_TEXT + 1)),
            format!("{}…", "潮".repeat(MAX_TEXT))
        );
        assert_eq!(safe("a\x1b]0;title\x07b"), "a ]0;title b");
        assert_eq!(
            safe("https://example.org/?monkey=1"),
            "https://example.org/?monkey=1"
        );
        for text in [
            "X-Api-Key: example",
            r#"{"x-goog-api-key":"example"}"#,
            "https://example.org/?key=example",
            "https://example.org/?a=1&KEY=example",
            "https://user:pass@example.org/path",
            "password=example",
            "Bearer abc",
            r#"{"text":"sk-test"}"#,
            "data:image/jpeg;base64,abcd",
        ] {
            assert_eq!(safe(text), "[redacted]", "{text}");
        }
    }
}
