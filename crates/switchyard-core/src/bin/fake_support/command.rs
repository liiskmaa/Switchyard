//! What a fake CLI's approved shell command "prints", shared by the three fakes so
//! the command ledger (ADR 0051) is exercised the same way through every adapter.
//! The syntax avoids redirections and separators, which exact-command policy rules
//! refuse:
//!
//! * `echo TEXT` prints TEXT to stdout;
//! * `echoerr TEXT` prints TEXT to stderr;
//! * `fail N` ends with exit code N and `fake failure` on stderr;
//! * `failout N LINES TEXT` ends with exit code N after LINES lines of noise and then
//!   TEXT on stdout (a long output whose end explains the failure);
//! * `sleep MS` takes MS milliseconds, then prints `slept` (a long-running command,
//!   ADR 0054: the turn stays open with no other activity);
//! * anything else prints `ok`.
//!
//! Nothing is executed (`touch FILE` is handled by the fakes themselves).

pub struct Output {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i64,
}

pub fn run(command: &str) -> Output {
    let command = command.trim();
    let line = |t: &str| format!("{}\n", t.trim().trim_matches(|c| c == '"' || c == '\''));
    if let Some(t) = command.strip_prefix("echoerr ") {
        return Output { stdout: String::new(), stderr: line(t), exit_code: 0 };
    }
    if let Some(t) = command.strip_prefix("echo ") {
        return Output { stdout: line(t), stderr: String::new(), exit_code: 0 };
    }
    if let Some(rest) = command.strip_prefix("failout ") {
        let mut parts = rest.trim().splitn(3, ' ');
        let code = parts.next().and_then(|n| n.parse().ok()).unwrap_or(1);
        let lines = parts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
        let text = parts.next().unwrap_or("");
        let mut stdout: String = (0..lines).map(|i| format!("noise line {i}\n")).collect();
        stdout.push_str(&line(text));
        return Output { stdout, stderr: String::new(), exit_code: code };
    }
    if let Some(ms) = command.strip_prefix("sleep ") {
        std::thread::sleep(std::time::Duration::from_millis(ms.trim().parse().unwrap_or(0)));
        return Output { stdout: "slept\n".into(), stderr: String::new(), exit_code: 0 };
    }
    if let Some(n) = command.strip_prefix("fail ") {
        return Output {
            stdout: String::new(),
            stderr: "fake failure\n".into(),
            exit_code: n.trim().parse().unwrap_or(1),
        };
    }
    Output { stdout: "ok\n".into(), stderr: String::new(), exit_code: 0 }
}
