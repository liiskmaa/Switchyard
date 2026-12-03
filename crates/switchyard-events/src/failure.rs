//! Why an agent's turn failed, in provider-neutral terms (ADR 0049).
//!
//! Adapters classify a failed turn from the CLI's typed error fields (Claude's
//! `rate_limit_event`, assistant `error` and result `api_error_status`, Codex's
//! `codexErrorInfo`, a JSON-RPC error code from Gemini) and only fall back to
//! the error text. Core records the result on `agent.turn_completed`; the
//! workflow and team decisions use it to wait for a limit's reset instead of
//! retrying into it, and to tell the user what only they can fix.

use serde::{Deserialize, Serialize};

/// The class of a failed turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// The account's usage limit (a subscription window, a quota, credits that
    /// renew): nothing works until it resets.
    UsageLimit,
    /// Too many requests in a short time (an API key's per-minute limit).
    RateLimit,
    /// The provider is overloaded or returned a server error.
    Overloaded,
    /// The provider could not be reached.
    Network,
    /// Not signed in, an expired or refused login, a missing API key.
    Auth,
    /// Billing: no credits, a spend cap, a plan that does not include the model.
    Billing,
    /// The model does not exist or the account cannot use it.
    Model,
    /// The conversation no longer fits the model's context window.
    ContextWindow,
    /// Any other error.
    Other,
}

impl FailureKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UsageLimit => "usage_limit",
            Self::RateLimit => "rate_limit",
            Self::Overloaded => "overloaded",
            Self::Network => "network",
            Self::Auth => "auth",
            Self::Billing => "billing",
            Self::Model => "model",
            Self::ContextWindow => "context_window",
            Self::Other => "other",
        }
    }

    /// Words for the user, completing "the provider …".
    pub fn describe(self) -> &'static str {
        match self {
            Self::UsageLimit => "reached its usage limit",
            Self::RateLimit => "is rate limiting requests",
            Self::Overloaded => "is overloaded or failing",
            Self::Network => "could not be reached",
            Self::Auth => "is not signed in (or its login was refused)",
            Self::Billing => "refused the request for billing reasons (credits, a spend cap, the plan)",
            Self::Model => "cannot use the selected model",
            Self::ContextWindow => "ran out of context window",
            Self::Other => "returned an error",
        }
    }

    /// The failure clears with time: the same turn can work later without
    /// anyone doing anything.
    pub fn clears_with_time(self) -> bool {
        matches!(self, Self::UsageLimit | Self::RateLimit | Self::Overloaded | Self::Network)
    }

    /// Only the user can fix it (sign in, billing, another model); a retry
    /// before that fails the same way.
    pub fn needs_user(self) -> bool {
        matches!(self, Self::Auth | Self::Billing | Self::Model)
    }

    /// How long Core waits before trying again when the provider gave no time.
    pub fn default_wait_ms(self) -> Option<i64> {
        match self {
            Self::UsageLimit => Some(60 * 60_000),
            Self::Overloaded => Some(5 * 60_000),
            Self::RateLimit | Self::Network => Some(2 * 60_000),
            _ => None,
        }
    }
}

/// What the adapter learned about a failed turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderFailure {
    pub kind: FailureKind,
    /// When the provider says the limit resets (Unix ms), if it said.
    pub resets_at_ms: Option<i64>,
    /// How long the provider asks to wait, if it said so relative to now.
    pub retry_after_ms: Option<u64>,
    /// The provider's own words, bounded.
    pub message: String,
}

/// A failed turn as journaled on `agent.turn_completed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnFailure {
    pub kind: FailureKind,
    /// When trying again can work (Unix ms): the provider's reset time, or
    /// Core's default wait for the kind. Absent when only the user can fix it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at_ms: Option<i64>,
    /// `retry_at_ms` is the provider's own time, not Core's default.
    #[serde(default)]
    pub reset_known: bool,
    pub message: String,
}

impl TurnFailure {
    /// Normalizes what the adapter reported at `now_ms`.
    pub fn from_provider(f: ProviderFailure, now_ms: i64) -> Self {
        let known = f.resets_at_ms.or_else(|| {
            f.retry_after_ms.map(|ms| now_ms.saturating_add(i64::try_from(ms).unwrap_or(i64::MAX)))
        });
        let retry_at_ms = if f.kind.needs_user() {
            None
        } else {
            // A reset time in the past (clock skew, a stale event) means "now".
            known.map(|t| t.max(now_ms)).or_else(|| f.kind.default_wait_ms().map(|w| now_ms + w))
        };
        Self {
            kind: f.kind,
            retry_at_ms,
            reset_known: known.is_some() && retry_at_ms.is_some(),
            message: f.message,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pf(kind: FailureKind, resets: Option<i64>, after: Option<u64>) -> ProviderFailure {
        ProviderFailure { kind, resets_at_ms: resets, retry_after_ms: after, message: "m".into() }
    }

    #[test]
    fn a_known_reset_wins_over_the_default() {
        let f = TurnFailure::from_provider(pf(FailureKind::UsageLimit, Some(5_000), None), 1_000);
        assert_eq!((f.retry_at_ms, f.reset_known), (Some(5_000), true));
        let f = TurnFailure::from_provider(pf(FailureKind::RateLimit, None, Some(30_000)), 1_000);
        assert_eq!((f.retry_at_ms, f.reset_known), (Some(31_000), true));
        let f = TurnFailure::from_provider(pf(FailureKind::UsageLimit, None, None), 1_000);
        assert_eq!((f.retry_at_ms, f.reset_known), (Some(1_000 + 3_600_000), false));
        // A reset already passed: try now.
        let f = TurnFailure::from_provider(pf(FailureKind::UsageLimit, Some(10), None), 1_000);
        assert_eq!(f.retry_at_ms, Some(1_000));
    }

    #[test]
    fn what_only_the_user_can_fix_has_no_retry_time() {
        let f = TurnFailure::from_provider(pf(FailureKind::Auth, Some(5_000), None), 1_000);
        assert_eq!((f.retry_at_ms, f.reset_known), (None, false));
        let f = TurnFailure::from_provider(pf(FailureKind::Other, None, None), 1_000);
        assert_eq!(f.retry_at_ms, None);
    }

    #[test]
    fn the_wire_form_is_snake_case() {
        let f = TurnFailure {
            kind: FailureKind::UsageLimit,
            retry_at_ms: Some(1),
            reset_known: true,
            message: "x".into(),
        };
        let v = serde_json::to_value(&f).unwrap();
        assert_eq!(v["kind"], "usage_limit");
        assert_eq!(serde_json::from_value::<TurnFailure>(v).unwrap(), f);
    }
}
