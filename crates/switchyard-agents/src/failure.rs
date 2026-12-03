//! Fallbacks for classifying a failed turn (ADR 0049) when the CLI gave no
//! typed error kind: an HTTP status, then the error text. Adapters prefer the
//! typed fields (see each protocol); these only fill the gaps.

use switchyard_events::{FailureKind, ProviderFailure};

use crate::event::truncate;

/// Bound for the provider's message kept with a failure.
pub const MAX_FAILURE_MESSAGE: usize = 1000;

/// The kind an HTTP status (or JSON-RPC code carrying one) stands for.
pub fn kind_from_status(status: i64) -> Option<FailureKind> {
    Some(match status {
        401 | 403 => FailureKind::Auth,
        402 => FailureKind::Billing,
        404 => FailureKind::Model,
        408 => FailureKind::Network,
        413 => FailureKind::ContextWindow,
        429 => FailureKind::RateLimit,
        500..=599 => FailureKind::Overloaded,
        _ => return None,
    })
}

/// The kind an error text most likely stands for. Order matters: a usage
/// limit is also a 429, a quota message often says "rate".
pub fn kind_from_text(text: &str) -> FailureKind {
    let t = text.to_lowercase();
    let any = |words: &[&str]| words.iter().any(|w| t.contains(w));
    if any(&[
        "usage limit",
        "hit your limit",
        "out of usage",
        "usage credits",
        "limit reached",
        "quota",
        "resource_exhausted",
        "resource exhausted",
    ]) {
        FailureKind::UsageLimit
    } else if any(&["credit balance", "billing", "spend limit", "spend cap", "payment", "out of credits"]) {
        FailureKind::Billing
    } else if any(&[
        "not logged in",
        "please log in",
        "please run /login",
        "/login",
        "invalid api key",
        "api key is missing",
        "api key not valid",
        "authentication",
        "unauthorized",
        "oauth",
        "login",
    ]) {
        FailureKind::Auth
    } else if any(&["rate limit", "rate_limit", "too many requests"]) {
        FailureKind::RateLimit
    } else if any(&[
        "overloaded",
        "internal server error",
        "server error",
        "service unavailable",
        "bad gateway",
    ]) {
        FailureKind::Overloaded
    } else if any(&["context window", "context length", "context_length", "prompt is too long"]) {
        FailureKind::ContextWindow
    } else if any(&["model not found", "model_not_found", "does not have access to model", "unknown model"]) {
        FailureKind::Model
    } else if any(&["connection", "network", "timed out", "timeout", "econnrefused", "enotfound", "dns"]) {
        FailureKind::Network
    } else {
        FailureKind::Other
    }
}

/// A wait the text asks for ("Please retry in 23.4s", `"retryDelay": "23s"`,
/// "try again in 1h2m"), in ms.
pub fn retry_after_from_text(text: &str) -> Option<u64> {
    let lower = text.to_lowercase();
    for marker in ["retry in ", "try again in ", "retrydelay\":\"", "retrydelay\": \"", "retry after "] {
        if let Some(i) = lower.find(marker)
            && let Some(ms) = parse_duration(&lower[i + marker.len()..])
        {
            return Some(ms);
        }
    }
    None
}

/// Parses a leading duration such as `23.4s`, `1h2m3s`, `90 seconds`, `500ms`.
fn parse_duration(s: &str) -> Option<u64> {
    let mut total = 0.0_f64;
    let mut rest = s.trim_start();
    let mut any = false;
    loop {
        let num_len = rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(rest.len());
        if num_len == 0 {
            break;
        }
        let Ok(n) = rest[..num_len].parse::<f64>() else { break };
        let after = rest[num_len..].trim_start();
        let (unit_ms, unit_len) = if after.starts_with("ms") {
            (1.0, 2)
        } else if after.starts_with("hour") {
            (3_600_000.0, after.find(|c: char| !c.is_alphabetic()).unwrap_or(after.len()))
        } else if after.starts_with("min") {
            (60_000.0, after.find(|c: char| !c.is_alphabetic()).unwrap_or(after.len()))
        } else if after.starts_with("sec") {
            (1_000.0, after.find(|c: char| !c.is_alphabetic()).unwrap_or(after.len()))
        } else if after.starts_with('h') {
            (3_600_000.0, 1)
        } else if after.starts_with('m') {
            (60_000.0, 1)
        } else if after.starts_with('s') {
            (1_000.0, 1)
        } else {
            break;
        };
        total += n * unit_ms;
        any = true;
        rest = after[unit_len..].trim_start();
    }
    // Saturating float-to-int conversion; durations here are minutes or hours.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ms = total.ceil() as u64;
    any.then_some(ms)
}

/// A failure from an error text alone (and a status, when known).
pub fn from_text(message: &str, status: Option<i64>) -> ProviderFailure {
    let by_text = kind_from_text(message);
    let kind = match status.and_then(kind_from_status) {
        // A 429 that says "usage limit" or "quota" is the account's limit.
        Some(FailureKind::RateLimit) if by_text == FailureKind::UsageLimit => FailureKind::UsageLimit,
        Some(k) => k,
        None => by_text,
    };
    ProviderFailure {
        kind,
        resets_at_ms: None,
        retry_after_ms: retry_after_from_text(message),
        message: truncate(message, MAX_FAILURE_MESSAGE).0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_map_to_kinds() {
        assert_eq!(
            kind_from_text("You've hit your limit · resets 3pm (Europe/Tallinn)"),
            FailureKind::UsageLimit
        );
        assert_eq!(kind_from_text("Claude AI usage limit reached|1700000000"), FailureKind::UsageLimit);
        assert_eq!(
            kind_from_text("You exceeded your current quota, please check your plan and billing details."),
            FailureKind::UsageLimit
        );
        assert_eq!(kind_from_text("Invalid API key · Please run /login"), FailureKind::Auth);
        assert_eq!(kind_from_text("Credit balance is too low"), FailureKind::Billing);
        assert_eq!(kind_from_text("API Error: 529 Overloaded"), FailureKind::Overloaded);
        assert_eq!(kind_from_text("Request rate limit exceeded"), FailureKind::RateLimit);
        assert_eq!(kind_from_text("stream disconnected: connection reset"), FailureKind::Network);
        assert_eq!(kind_from_text("something odd"), FailureKind::Other);
    }

    #[test]
    fn a_429_with_quota_words_is_a_usage_limit() {
        let f = from_text("Quota exceeded for model. Please retry in 23.4s.", Some(429));
        assert_eq!(f.kind, FailureKind::UsageLimit);
        assert_eq!(f.retry_after_ms, Some(23_400));
        assert_eq!(from_text("Too many requests", Some(429)).kind, FailureKind::RateLimit);
        assert_eq!(from_text("boom", Some(503)).kind, FailureKind::Overloaded);
    }

    #[test]
    fn retry_waits_are_parsed() {
        assert_eq!(retry_after_from_text("Please retry in 23.413524486s."), Some(23_414));
        assert_eq!(retry_after_from_text(r#"{"retryDelay":"41s"}"#), Some(41_000));
        assert_eq!(retry_after_from_text("try again in 1h2m"), Some(3_720_000));
        assert_eq!(retry_after_from_text("try again in 90 seconds"), Some(90_000));
        assert_eq!(retry_after_from_text("retry in 500ms"), Some(500));
        assert_eq!(retry_after_from_text("try again later"), None);
    }
}
