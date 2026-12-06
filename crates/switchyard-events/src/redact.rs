//! Redaction of secrets in text that Switchyard stores or shows (ADR 0051).
//!
//! One pure boundary, applied in three places:
//!
//! * before persistence: every journal event (`switchyard_storage::events::append`);
//! * before retrieval: every journal event read back (`RawEvent::into_envelope`), so
//!   history written before this boundary existed is never served unredacted;
//! * before display: every IPC result and live chunk Core sends to a client.
//!
//! What it finds:
//!
//! * well-known credential shapes (provider API keys, GitHub/GitLab/Slack tokens,
//!   AWS access key ids, JWTs, PEM private keys);
//! * credentials in URLs (`scheme://user:secret@host`);
//! * `Bearer`/`Basic` authorization values;
//! * assignments, flags and JSON fields whose name says "secret", for example
//!   `GITHUB_TOKEN=…`, `--password …`, `"api_key": "…"`. The value must also look
//!   like a secret, so that code such as `token: Option<String>` stays readable;
//! * exact values registered with [`register_secret`]: Core registers its own
//!   secret-named environment variables and the keys it passes to agents.
//!
//! This is best-effort pattern matching, **not a guarantee**: a secret in an
//! unknown shape under an innocent name passes through. Never describe it as
//! more than that.

use std::borrow::Cow;
use std::sync::{LazyLock, RwLock};

use regex::{Captures, Regex};
use serde_json::Value;

/// What replaces a secret. Contains no quote, so it is safe inside JSON and
/// inside the fenced report/directive blocks Core parses.
pub const MARK: &str = "[redacted]";

/// Registered literal values shorter than this are ignored: they would match
/// ordinary text.
const MIN_LITERAL: usize = 8;

static LITERALS: RwLock<Vec<String>> = RwLock::new(Vec::new());

/// Name of a field, variable or flag whose value is a secret.
const SECRET_NAME: &str = r"[A-Za-z0-9_.\-]*(?i:secret|token|passwd|password|passphrase|api[_\-]?key|apikey|access[_\-]?key|private[_\-]?key|secret[_\-]?key|credentials?)";

struct Rules {
    pem: Regex,
    shapes: Regex,
    url_credentials: Regex,
    authorization: Regex,
    assignment: Regex,
    flag: Regex,
    name: Regex,
}

fn rules() -> Option<Rules> {
    Some(Rules {
        pem: Regex::new(r"-----BEGIN[A-Z ]*PRIVATE KEY-----[\s\S]*?(?:-----END[A-Z ]*PRIVATE KEY-----|\z)")
            .ok()?,
        shapes: Regex::new(concat!(
            r"\b(?:",
            r"sk-ant-[A-Za-z0-9_\-]{16,}",
            r"|sk-(?:proj-|svcacct-)?[A-Za-z0-9_\-]{20,}",
            r"|gh[pousr]_[A-Za-z0-9]{30,}",
            r"|github_pat_[A-Za-z0-9_]{30,}",
            r"|glpat-[A-Za-z0-9_\-]{20,}",
            r"|xox[abeprs]-[A-Za-z0-9\-]{10,}",
            r"|(?:AKIA|ASIA)[0-9A-Z]{16}",
            r"|AIza[0-9A-Za-z_\-]{35}",
            r"|[rs]k_(?:live|test)_[A-Za-z0-9]{16,}",
            r"|npm_[A-Za-z0-9]{36}",
            r"|eyJ[A-Za-z0-9_\-]{8,}\.eyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}",
            r")"
        ))
        .ok()?,
        url_credentials: Regex::new(r"([A-Za-z][A-Za-z0-9+.\-]*://[^\s:/@]+):([^\s@/]+)@").ok()?,
        authorization: Regex::new(r"(?i)\b(bearer|basic)(\s+)([A-Za-z0-9._~+/\-]{8,}=*)").ok()?,
        assignment: Regex::new(&format!(r#"\b({SECRET_NAME})(["']?\s*[:=]\s*["']?)([^\s"'`,;&|)]+)"#))
            .ok()?,
        // One separator (`=` or a run of spaces/tabs): a match spans at most two
        // whitespace-separated tokens, which `StreamRedactor` relies on.
        flag: Regex::new(&format!(r#"(--?{SECRET_NAME})(=|[ \t]+)([^\s"'`]+)"#)).ok()?,
        name: Regex::new(&format!(r"^{SECRET_NAME}$")).ok()?,
    })
}

static RULES: LazyLock<Option<Rules>> = LazyLock::new(rules);

/// Registers an exact value to redact wherever it appears (an API key passed to
/// an agent, a secret in Core's own environment). Values shorter than 8 bytes are
/// ignored.
pub fn register_secret(value: &str) {
    let value = value.trim();
    if value.len() < MIN_LITERAL {
        return;
    }
    let mut lits = LITERALS.write().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !lits.iter().any(|l| l == value) {
        lits.push(value.to_owned());
        // Longest first, so a value containing a shorter one is replaced whole.
        lits.sort_by_key(|l| std::cmp::Reverse(l.len()));
    }
}

/// Registers the values of every variable whose name says it is a secret
/// (`*_TOKEN`, `*_API_KEY`, `*PASSWORD*`, …). Core calls it with its own
/// environment at startup.
pub fn register_secret_env<I, K, V>(vars: I)
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    for (k, v) in vars {
        if is_secret_name(k.as_ref()) {
            register_secret(v.as_ref());
        }
    }
}

/// Whether a field, variable or flag name says its value is a secret.
pub fn is_secret_name(name: &str) -> bool {
    RULES.as_ref().is_some_and(|r| r.name.is_match(name.trim_start_matches('-')))
}

/// Whether a value standing next to a secret name is plausibly the secret, and
/// not code (`Option<String>`, `settings.token`, `get_token()`) or a placeholder
/// (`$TOKEN`, `<your key>`, `***`).
fn looks_secret(v: &str) -> bool {
    let v = v.trim_matches(|c| c == '"' || c == '\'');
    if v.len() < MIN_LITERAL || v.contains(MARK) {
        return false;
    }
    if v.starts_with(['$', '<', '{', '%', '[', '/', '~', '.', '*']) || v.contains(['(', ')', '<', '>']) {
        return false;
    }
    let first = v.chars().next().unwrap_or('x');
    if v.chars().all(|c| c == first) {
        return false;
    }
    let has_digit = v.chars().any(|c| c.is_ascii_digit());
    let has_alpha = v.chars().any(|c| c.is_ascii_alphabetic());
    let identifier = v.chars().all(|c| c.is_ascii_alphabetic() || c == '_' || c == '.' || c == '-');
    (has_digit && has_alpha) || (v.len() >= 16 && !identifier)
}

/// `text` with every secret found replaced by [`MARK`]. Borrows when nothing
/// was found.
pub fn redact_str(text: &str) -> Cow<'_, str> {
    let Some(r) = RULES.as_ref() else {
        // The rules are constants checked by tests; if they ever failed to
        // compile, fail closed.
        return if text.is_empty() { Cow::Borrowed(text) } else { Cow::Owned(MARK.to_owned()) };
    };
    let mut out: Cow<'_, str> = Cow::Borrowed(text);
    {
        let lits = LITERALS.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        for lit in lits.iter() {
            if out.contains(lit.as_str()) {
                out = Cow::Owned(out.replace(lit.as_str(), MARK));
            }
        }
    }
    out = apply(out, &r.pem, &|_| "[redacted private key]".to_owned());
    out = apply(out, &r.shapes, &|_| MARK.to_owned());
    out = apply(out, &r.url_credentials, &|c| format!("{}:{MARK}@", &c[1]));
    out = apply(out, &r.authorization, &|c| {
        if looks_secret(&c[3]) { format!("{}{}{MARK}", &c[1], &c[2]) } else { c[0].to_owned() }
    });
    out = apply(out, &r.flag, &|c| {
        if looks_secret(&c[3]) { format!("{}{}{MARK}", &c[1], &c[2]) } else { c[0].to_owned() }
    });
    out = apply(out, &r.assignment, &|c| {
        if looks_secret(&c[3]) { format!("{}{}{MARK}", &c[1], &c[2]) } else { c[0].to_owned() }
    });
    out
}

fn apply<'a>(out: Cow<'a, str>, re: &Regex, f: &dyn Fn(&Captures<'_>) -> String) -> Cow<'a, str> {
    let replaced = match re.replace_all(&out, |c: &Captures<'_>| f(c)) {
        Cow::Borrowed(_) => None,
        Cow::Owned(s) => Some(s),
    };
    match replaced {
        Some(s) => Cow::Owned(s),
        None => out,
    }
}

/// Which kinds of secret `text` holds (for reports that must not show the secret
/// itself): `registered`, `private_key`, `token_shape`, `url_credentials`,
/// `authorization`, `flag`, `assignment`.
pub fn kinds(text: &str) -> Vec<&'static str> {
    let Some(r) = RULES.as_ref() else { return vec!["rules_unavailable"] };
    let mut out = Vec::new();
    {
        let lits = LITERALS.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        if lits.iter().any(|l| text.contains(l.as_str())) {
            out.push("registered");
        }
    }
    if r.pem.is_match(text) {
        out.push("private_key");
    }
    if r.shapes.is_match(text) {
        out.push("token_shape");
    }
    if r.url_credentials.is_match(text) {
        out.push("url_credentials");
    }
    if r.authorization.captures_iter(text).any(|c| looks_secret(&c[3])) {
        out.push("authorization");
    }
    if r.flag.captures_iter(text).any(|c| looks_secret(&c[3])) {
        out.push("flag");
    }
    if r.assignment.captures_iter(text).any(|c| looks_secret(&c[3])) {
        out.push("assignment");
    }
    out
}

/// Owned convenience form of [`redact_str`].
pub fn redact_string(text: String) -> String {
    match redact_str(&text) {
        Cow::Borrowed(_) => text,
        Cow::Owned(s) => s,
    }
}

/// Redacts every string in `value` in place, and replaces the value of any
/// object field whose name says it is a secret. Returns whether anything changed.
pub fn redact_json(value: &mut Value) -> bool {
    match value {
        Value::String(s) => {
            if let Cow::Owned(r) = redact_str(s) {
                *s = r;
                true
            } else {
                false
            }
        }
        Value::Array(items) => items.iter_mut().fold(false, |acc, v| redact_json(v) | acc),
        Value::Object(map) => {
            let mut changed = false;
            for (k, v) in map.iter_mut() {
                if let Value::String(s) = v
                    && is_secret_name(k)
                    && looks_secret(s)
                {
                    *s = MARK.to_owned();
                    changed = true;
                } else {
                    changed |= redact_json(v);
                }
            }
            changed
        }
        _ => false,
    }
}

/// Redacts text that arrives in pieces (an agent's streamed output) so that no
/// secret, nor any part of one, is released before it is complete: a secret split
/// across two chunks is redacted exactly as it would be in the whole text.
///
/// It holds back the unreleased tail: the last [`HELD_TOKENS`] whitespace-separated
/// tokens (the longest pattern, `NAME = value`, spans three) and any unterminated
/// `-----BEGIN` block. A release point is only used where redacting the released
/// text and the held text separately gives the same result as redacting them
/// together, so a cut never splits a match. [`StreamRedactor::finish`] releases
/// the rest at the end of a message.
///
/// Registered values may contain whitespace: the number of tokens held is the
/// larger of [`HELD_TOKENS`] and the most tokens any registered value has, so such a
/// value is never split either (see [`held_tokens`]).
#[derive(Debug, Default, Clone)]
pub struct StreamRedactor {
    pending: String,
}

/// Whitespace-separated tokens a pattern match can span at most (`NAME = value`,
/// `"api_key" : "value"`); [`StreamRedactor`] holds back at least this many.
pub const HELD_TOKENS: usize = 3;

/// Tokens [`StreamRedactor`] holds back now: [`HELD_TOKENS`], or more when a
/// registered value has more whitespace-separated parts.
pub fn held_tokens() -> usize {
    let lits = LITERALS.read().unwrap_or_else(std::sync::PoisonError::into_inner);
    lits.iter().map(|l| l.split_whitespace().count()).max().unwrap_or(0).max(HELD_TOKENS)
}

impl StreamRedactor {
    /// Adds a chunk; returns the redacted text that is now safe to show (may be empty).
    pub fn push(&mut self, chunk: &str) -> String {
        // Only a new token can make text releasable: a chunk without whitespace that
        // continues the last token changes nothing (keeps long tokens linear).
        let continues_token = !self.pending.is_empty()
            && !self.pending.ends_with(char::is_whitespace)
            && !chunk.contains(char::is_whitespace);
        self.pending.push_str(chunk);
        if continues_token {
            return String::new();
        }
        let held = held_tokens();
        let starts: Vec<usize> = self
            .pending
            .char_indices()
            .filter(|&(i, c)| {
                !c.is_whitespace()
                    && (i == 0 || self.pending[..i].chars().next_back().is_some_and(char::is_whitespace))
            })
            .map(|(i, _)| i)
            .collect();
        if starts.len() <= held {
            return String::new();
        }
        let mut candidates: Vec<usize> = starts[1..=starts.len() - held].to_vec();
        // Never release into an unterminated private-key block.
        if let Some(b) = self.pending.rfind("-----BEGIN")
            && !self.pending[b..].contains("-----END")
        {
            candidates.retain(|&c| c <= b);
        }
        let whole = redact_str(&self.pending).into_owned();
        while let Some(cut) = candidates.pop() {
            let (head, tail) = self.pending.split_at(cut);
            let head = redact_str(head).into_owned();
            if format!("{head}{}", redact_str(tail)) == whole {
                self.pending = tail.to_owned();
                return head;
            }
        }
        String::new()
    }

    /// Releases everything held (the message ended), redacted.
    pub fn finish(&mut self) -> String {
        redact_string(std::mem::take(&mut self.pending))
    }

    /// Drops what is held without showing it.
    pub fn discard(&mut self) {
        self.pending.clear();
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn r(s: &str) -> String {
        redact_str(s).into_owned()
    }

    #[test]
    fn rules_compile() {
        assert!(RULES.is_some());
    }

    #[test]
    fn known_shapes_are_redacted() {
        for secret in [
            "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWx",
            "sk-proj-AbCdEfGhIjKlMnOpQrStUvWx12",
            "ghp_0123456789abcdefghijABCDEFGHIJ0123",
            "github_pat_11ABCDEFG0123456789_abcdefghijklmnop",
            "glpat-AbCdEfGhIjKlMnOpQrSt",
            "xoxb-1234567890-abcdefghij",
            "AKIAIOSFODNN7EXAMPLE",
            "AIzaSyA1234567890abcdefghijklmnopqrstuv",
            "sk_live_0123456789abcdefABCD",
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U",
        ] {
            let out = r(&format!("before {secret} after"));
            assert_eq!(out, format!("before {MARK} after"), "{secret}");
        }
    }

    #[test]
    fn private_keys_urls_and_authorization() {
        let pem = "x\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAA\n-----END OPENSSH PRIVATE KEY-----\ny";
        assert_eq!(r(pem), "x\n[redacted private key]\ny");
        assert_eq!(
            r("git clone https://bob:s3cr3tPass@github.com/x/y.git"),
            format!("git clone https://bob:{MARK}@github.com/x/y.git")
        );
        assert_eq!(
            r("curl -H 'Authorization: Bearer abc123def456ghi789'"),
            format!("curl -H 'Authorization: Bearer {MARK}'")
        );
    }

    #[test]
    fn assignments_flags_and_fields() {
        assert_eq!(r("export GITHUB_TOKEN=abc123def456"), format!("export GITHUB_TOKEN={MARK}"));
        assert_eq!(r("DB_PASSWORD='hunter22x'"), format!("DB_PASSWORD='{MARK}'"));
        assert_eq!(r(r#"{"api_key": "k-12345678"}"#), format!(r#"{{"api_key": "{MARK}"}}"#));
        assert_eq!(r("mytool --password s3cretvalue9"), format!("mytool --password {MARK}"));
        assert_eq!(r("x-api-key: 0a1b2c3d4e5f"), format!("x-api-key: {MARK}"));
        let mut v = json!({"input": {"secret_key": "Abcdefgh12345678", "path": "src/a.rs"}, "n": 3});
        assert!(redact_json(&mut v));
        assert_eq!(v, json!({"input": {"secret_key": MARK, "path": "src/a.rs"}, "n": 3}));
    }

    #[test]
    fn code_and_ordinary_text_stay_readable() {
        for keep in [
            "pub token: Option<String>,",
            "let password = read_password();",
            "max_tokens=12000",
            "TOKEN_LIMIT=4096",
            "token = settings.token_value",
            "api_key: &str",
            "export API_KEY=$GEMINI_API_KEY",
            "password: <your password>",
            "a basic implementation_of_something",
            "input_tokens: 1234, output_tokens: 99",
            "task 0193a8c2-7f1e-7c3a-9b2d-1e2f3a4b5c6d at /Users/me/src/token.rs",
            "commit 5f0c6a2b9d8e7f6a5b4c3d2e1f0a9b8c7d6e5f4a",
        ] {
            assert_eq!(r(keep), keep, "{keep}");
        }
        let mut v = json!({"tokens": 1200, "total_tokens": 99, "method": "api_key", "step_key": "org:t1#2"});
        let before = v.clone();
        assert!(!redact_json(&mut v));
        assert_eq!(v, before);
    }

    #[test]
    fn registered_values_are_redacted_anywhere() {
        register_secret("zz-registered-value-42");
        register_secret("short");
        assert_eq!(r("echo zz-registered-value-42!"), format!("echo {MARK}!"));
        assert_eq!(r("short stays"), "short stays");
        register_secret_env([("MY_SERVICE_TOKEN", "qq-env-secret-0099"), ("HOME", "/Users/someone-long")]);
        assert_eq!(r("qq-env-secret-0099 /Users/someone-long"), format!("{MARK} /Users/someone-long"));
    }

    #[test]
    fn redaction_is_idempotent() {
        let once = r("GITHUB_TOKEN=abc123def456 and sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWx");
        assert_eq!(r(&once), once);
    }

    /// Secrets in context, with the part that must never be shown.
    fn stream_cases() -> Vec<(String, &'static str)> {
        let pem_body = "b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQ";
        vec![
            (
                "the key ghp_Q7r8S9t0U1v2W3x4Y5z6A7b8C9d0E1f2G3h4 was in .env, rotate it".into(),
                "Q7r8S9t0U1v2W3x4Y5z6A7b8C9d0E1f2G3h4",
            ),
            ("found sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWx in logs today".into(), "AbCdEfGhIjKlMnOpQrStUvWx"),
            ("AWS id AKIAIOSFODNN7EXAMPLE leaked here".into(), "IOSFODNN7EXAMPLE"),
            ("config has API_KEY = a1b2c3d4e5f6g7h8 set in prod".into(), "a1b2c3d4e5f6g7h8"),
            ("run mytool --password s3cretvalue9 then exit now".into(), "s3cretvalue9"),
            ("send Authorization: Bearer abc123def456ghi789 to the api".into(), "abc123def456ghi789"),
            ("clone https://bob:s3cr3tPass@github.com/x/y.git then build".into(), "s3cr3tPass"),
            (r#"payload {"api_key": "k-12345678zz"} was sent"#.into(), "k-12345678zz"),
            (
                format!(
                    "key:\n-----BEGIN OPENSSH PRIVATE KEY-----\n{pem_body}\n{pem_body}\n-----END OPENSSH PRIVATE KEY-----\nend of file"
                ),
                pem_body,
            ),
            // JSON with spaces around the colon: three tokens.
            (r#"body {"api_key" : "k9x8c7v6b5n4", "n": 1} was posted"#.into(), "k9x8c7v6b5n4"),
            // Tabs, a newline and a quoted value.
            ("set\tDB_PASSWORD\t=\t\"hunter22x9\"\nnext line here and more".into(), "hunter22x9"),
            ("API_KEY =\n  a1b2c3d4e5f6\nrest of the text follows".into(), "a1b2c3d4e5f6"),
            // A non-breaking space is whitespace to both the rules and the stream.
            ("token is API_TOKEN\u{a0}=\u{a0}zq81kd92la3 now ok then".into(), "zq81kd92la3"),
            ("call it --api-key\tq1w2e3r4t5y6 more words here".into(), "q1w2e3r4t5y6"),
        ]
    }

    fn leaks(shown: &str, secret: &str) -> bool {
        // No piece of the secret of 6 or more characters may be shown.
        let chars: Vec<char> = secret.chars().collect();
        chars.windows(6).any(|w| shown.contains(&w.iter().collect::<String>()))
    }

    /// Streams `pieces`; `check` sees what the live view shows after every chunk.
    fn stream_checked(pieces: &[&str], check: &dyn Fn(&str)) -> (Vec<String>, String) {
        let mut r = StreamRedactor::default();
        let mut shown: Vec<String> = Vec::new();
        for p in pieces {
            shown.push(r.push(p));
            check(&shown.concat());
        }
        let before_finish = shown.concat();
        shown.push(r.finish());
        check(&shown.concat());
        (shown, before_finish)
    }

    #[test]
    fn a_secret_split_at_any_position_is_never_shown() {
        for (text, secret) in stream_cases() {
            let whole = redact_str(&text).into_owned();
            assert!(!leaks(&whole, secret), "the rules miss {text}");
            for i in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
                let (shown, _) = stream_checked(&[&text[..i], &text[i..]], &|now| {
                    assert!(!leaks(now, secret), "split at {i} of {text:?}: the live view showed {now:?}");
                });
                let all = shown.concat();
                assert!(!leaks(&all, secret), "split at {i} of {text:?} showed {all:?}");
                assert_eq!(all, whole, "split at {i} of {text:?}");
            }
        }
    }

    #[test]
    fn a_secret_streamed_character_by_character_or_in_three_pieces_is_never_shown() {
        for (text, secret) in stream_cases() {
            let whole = redact_str(&text).into_owned();
            let chars: Vec<String> = text.chars().map(String::from).collect();
            let pieces: Vec<&str> = chars.iter().map(String::as_str).collect();
            let (shown, _) =
                stream_checked(&pieces, &|now| assert!(!leaks(now, secret), "{text:?}: {now:?}"));
            assert!(!leaks(&shown.concat(), secret), "{text:?}");
            assert_eq!(shown.concat(), whole);
            let n = text.len();
            for i in (0..n).step_by(3).filter(|&i| text.is_char_boundary(i)) {
                for j in (i..n).step_by(5).filter(|&j| text.is_char_boundary(j)) {
                    let (shown, _) = stream_checked(&[&text[..i], &text[i..j], &text[j..]], &|now| {
                        assert!(!leaks(now, secret), "{i}/{j} of {text:?}: {now:?}");
                    });
                    assert!(!leaks(&shown.concat(), secret), "{i}/{j} of {text:?}");
                    assert_eq!(shown.concat(), whole, "{i}/{j} of {text:?}");
                }
            }
        }
    }

    #[test]
    fn ordinary_text_keeps_streaming_with_a_short_delay() {
        // (Other tests may register longer values meanwhile, so the exact number of
        // words held is not asserted here.)
        let text = "Reading the workspace files now and then running all of the tests again soon.";
        let mut r = StreamRedactor::default();
        let mut shown = String::new();
        for w in text.split_inclusive(' ') {
            shown.push_str(&r.push(w));
            assert!(text.starts_with(&shown));
        }
        assert!(shown.starts_with("Reading the workspace"), "{shown:?}");
        assert!(text.split_whitespace().count() - shown.split_whitespace().count() >= HELD_TOKENS);
        shown.push_str(&r.finish());
        assert_eq!(shown, text);
    }

    #[test]
    fn a_long_secret_streamed_in_small_pieces_is_never_partly_shown() {
        let secret = format!("sk-ant-{}", "A1b2C3d4".repeat(400));
        let text = format!("the blob {secret} ends the message here ok");
        let pieces: Vec<&str> = text.as_bytes().chunks(7).map(|c| std::str::from_utf8(c).unwrap()).collect();
        let (shown, _) = stream_checked(&pieces, &|now| assert!(!now.contains("A1b2C3"), "{now:?}"));
        assert_eq!(shown.concat(), "the blob [redacted] ends the message here ok");
        for i in (0..text.len()).step_by(97) {
            let (shown, _) =
                stream_checked(&[&text[..i], &text[i..]], &|now| assert!(!now.contains("A1b2C3")));
            assert_eq!(shown.concat(), "the blob [redacted] ends the message here ok", "split at {i}");
        }
    }

    #[test]
    fn a_registered_value_with_spaces_is_held_whole() {
        let value = "correct horse battery staple 42 x9 zulu";
        register_secret(value);
        assert!(held_tokens() >= 7);
        let text = format!("the passphrase is {value} and that is all for now");
        let secret_parts = ["horse battery", "battery staple", "staple 42", "42 x9", "x9 zulu"];
        let whole = redact_str(&text).into_owned();
        assert_eq!(whole, "the passphrase is [redacted] and that is all for now");
        let no_part = |now: &str| {
            for p in secret_parts {
                assert!(!now.contains(p), "{now:?} shows {p:?}");
            }
        };
        for i in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
            let (shown, _) = stream_checked(&[&text[..i], &text[i..]], &no_part);
            assert_eq!(shown.concat(), whole, "split at {i}");
        }
        let words: Vec<&str> = text.split_inclusive(' ').collect();
        let (shown, _) = stream_checked(&words, &no_part);
        assert_eq!(shown.concat(), whole);
    }

    #[test]
    fn an_unterminated_private_key_is_held_until_it_ends_or_the_message_does() {
        let mut r = StreamRedactor::default();
        let mut shown =
            r.push("here: -----BEGIN RSA PRIVATE KEY----- MIIEow IBAAKCAQ EAx1y2z3 more key data lines");
        assert!(!shown.contains("MIIEow"), "{shown}");
        shown.push_str(&r.finish());
        assert!(!shown.contains("MIIEow") && shown.contains("[redacted private key]"), "{shown}");
    }
}
