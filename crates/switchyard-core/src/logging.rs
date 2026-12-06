use std::io::Write;

use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;

/// Core's log goes to stderr, which the desktop app keeps in `logs/core.log`.
/// Every formatted line passes the redaction boundary (ADR 0051) before it is
/// written: agent warnings, provider errors and failure details can quote output.
struct RedactingStderr;

/// Collects one log record and writes it redacted when dropped.
struct RecordWriter(Vec<u8>);

impl Write for RecordWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for RecordWriter {
    fn drop(&mut self) {
        if self.0.is_empty() {
            return;
        }
        write_redacted(&self.0, &mut std::io::stderr().lock());
    }
}

/// Writes one formatted log record to `out`, redacted.
fn write_redacted(record: &[u8], out: &mut impl Write) {
    let text = String::from_utf8_lossy(record);
    let _ = out.write_all(switchyard_events::redact::redact_str(&text).as_bytes());
}

impl<'a> MakeWriter<'a> for RedactingStderr {
    type Writer = RecordWriter;

    fn make_writer(&'a self) -> Self::Writer {
        RecordWriter(Vec::with_capacity(256))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    Text,
    Json,
}

/// Installs a stderr subscriber. Level comes from `SWITCHYARD_LOG`
/// (`tracing` filter syntax), defaulting to `info`.
pub fn init(format: LogFormat) {
    let filter = EnvFilter::try_from_env("SWITCHYARD_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    let builder = tracing_subscriber::fmt().with_env_filter(filter).with_writer(RedactingStderr);
    let result = match format {
        LogFormat::Text => builder.try_init(),
        LogFormat::Json => builder.json().with_current_span(false).try_init(),
    };
    if let Err(err) = result {
        eprintln!("switchyard-core: logging already initialized: {err}");
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn a_log_record_is_redacted_before_it_is_written() {
        let mut record = RedactingStderr.make_writer();
        record.write_all(b"WARN agent warning message=\"export GITHUB_TOKEN=a1b2c3d4e5f6g7h8\"").unwrap();
        record.write_all(b" sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWx\n").unwrap();
        let mut out = Vec::new();
        write_redacted(&std::mem::take(&mut record.0), &mut out);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "WARN agent warning message=\"export GITHUB_TOKEN=[redacted]\" [redacted]\n"
        );
    }
}
