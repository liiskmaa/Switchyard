//! A turn that failed for a reason outside the work (ADR 0049): the
//! provider's usage limit, an overload, a refused login. Core reads it from
//! the journal (`agent.turn_completed`'s `failure`, classified by the adapter
//! from the CLI's typed fields) and hands it to the workflow and team
//! decisions, which wait for the limit to reset instead of retrying into it,
//! and tell the user what only they can fix.

use serde::{Deserialize, Serialize};

/// How many times in a row a step (or a team's lead) is run again by itself
/// after waiting for a provider. Past that, the user decides.
pub const MAX_AUTO_RETRIES: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Setback {
    /// The provider, as the user knows it ("Claude Code").
    pub provider: String,
    /// What happened, completing "<provider> …" ("reached its usage limit").
    pub what: String,
    /// The provider's own words, bounded.
    pub message: String,
    /// When trying again can work. `None` when only the user can fix it.
    pub retry_at_ms: Option<i64>,
    /// `retry_at_ms` is the provider's reset time, not Core's default wait.
    pub reset_known: bool,
    /// What the user can do when only they can fix it.
    pub remedy: Option<String>,
}

impl Setback {
    /// One sentence for the user, as of `now_ms`.
    pub fn describe(&self, now_ms: i64) -> String {
        let when = match self.retry_at_ms {
            Some(at) if self.reset_known => format!(" (it resets {})", within(at - now_ms)),
            Some(at) => format!(" (it gave no reset time; Switchyard tries again {})", within(at - now_ms)),
            None => String::new(),
        };
        let message = self.message.trim();
        let said = if message.is_empty() {
            String::new()
        } else {
            let short: String = message.chars().take(300).collect();
            format!(": \u{201c}{short}\u{201d}")
        };
        format!("{} {}{when}{said}", self.provider, self.what)
    }
}

/// "in about 2 h 5 min", "in about 12 min", "in under a minute", "now".
pub fn within(ms: i64) -> String {
    if ms <= 0 {
        return "now".into();
    }
    if ms < 60_000 {
        return "in under a minute".into();
    }
    let min = (ms + 59_999) / 60_000;
    match (min / 60, min % 60) {
        (0, m) => format!("in about {m} min"),
        (h, 0) => format!("in about {h} h"),
        (h, m) => format!("in about {h} h {m} min"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(at: Option<i64>, known: bool) -> Setback {
        Setback {
            provider: "Claude Code".into(),
            what: "reached its usage limit".into(),
            message: "You've hit your limit".into(),
            retry_at_ms: at,
            reset_known: known,
            remedy: None,
        }
    }

    #[test]
    fn descriptions_say_when() {
        assert_eq!(
            s(Some(125 * 60_000), true).describe(0),
            "Claude Code reached its usage limit (it resets in about 2 h 5 min): \u{201c}You've hit your limit\u{201d}"
        );
        assert!(
            s(Some(60 * 60_000), false)
                .describe(0)
                .contains("gave no reset time; Switchyard tries again in about 1 h")
        );
        assert!(!s(None, false).describe(0).contains('('));
        assert_eq!(within(30_000), "in under a minute");
        assert_eq!(within(12 * 60_000), "in about 12 min");
        assert_eq!(within(-5), "now");
    }
}
