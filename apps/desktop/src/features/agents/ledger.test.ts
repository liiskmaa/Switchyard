import { describe, expect, it } from "vitest";

import type { CommandRecord } from "../../types/protocol";
import { commandTitle, durationText, notExposedText, splitRedacted, statusLabel, statusTone } from "./ledger";

const rec = (over: Partial<CommandRecord> = {}): CommandRecord => ({
  call_id: "c1",
  tool: "shell",
  command: "cargo test",
  cwd: null,
  input: {},
  input_truncated: false,
  started_at_ms: 0,
  ended_at_ms: 1000,
  duration_ms: 1000,
  run_ms: null,
  exit_code: null,
  status: "succeeded",
  output: "",
  stderr: null,
  output_truncated: false,
  ...over,
});

describe("command ledger", () => {
  it("names what the CLI does not report instead of showing zero", () => {
    expect(notExposedText("Claude Code", ["exit_code_on_success", "run_ms", "cwd"])).toBe(
      "Claude Code does not report the exit code of a command that succeeded, run times or a directory per command.",
    );
    expect(notExposedText("Codex", ["stderr"])).toBe("Codex does not report stderr apart from stdout.");
    expect(notExposedText("Codex", [])).toBeNull();
  });

  it("labels outcomes by exit code when there is one", () => {
    expect(statusLabel(rec({ status: "failed", exit_code: 101 }))).toBe("exit 101");
    expect(statusLabel(rec({ status: "failed", exit_code: null }))).toBe("failed");
    expect(statusLabel(rec({ status: "rejected" }))).toBe("not run");
    expect(statusLabel(rec({ status: "unfinished" }))).toBe("no result");
    expect(statusTone(rec({ status: "running" }))).toBe("accent");
    expect(statusTone(rec({ status: "failed" }))).toBe("error");
  });

  it("titles a call by its command, else by its input", () => {
    expect(commandTitle(rec())).toBe("cargo test");
    expect(commandTitle(rec({ command: null, tool: "Read", input: { file_path: "src/a.rs" } }))).toBe("Read src/a.rs");
    expect(commandTitle(rec({ command: null, tool: "WebSearch", input: 3 }))).toBe("WebSearch");
  });

  it("formats durations, absent ones as absent", () => {
    expect(durationText(null)).toBeNull();
    expect(durationText(420)).toBe("420ms");
    expect(durationText(2_400)).toBe("2.4s");
    expect(durationText(185_000)).toBe("3m 05s");
  });

  it("marks redacted secrets in text", () => {
    expect(splitRedacted("GITHUB_TOKEN=[redacted] and [redacted]")).toEqual([
      { text: "GITHUB_TOKEN=", redacted: false },
      { text: "[redacted]", redacted: true },
      { text: " and ", redacted: false },
      { text: "[redacted]", redacted: true },
    ]);
    expect(splitRedacted("plain")).toEqual([{ text: "plain", redacted: false }]);
  });
});
