import type { Tone } from "../../components/ui";
import type { CommandRecord } from "../../types/protocol";

/** What Core puts where it removed a secret (ADR 0051). */
export const REDACTED = "[redacted]";

const FIELD_LABEL: Record<string, string> = {
  exit_code: "exit codes",
  exit_code_on_success: "the exit code of a command that succeeded",
  run_ms: "run times",
  stderr: "stderr apart from stdout",
  cwd: "a directory per command",
};

/** "Claude Code does not report exit codes or run times." — never shown as 0. */
export function notExposedText(provider: string, fields: string[]): string | null {
  const labels = fields.map((f) => FIELD_LABEL[f] ?? f);
  if (labels.length === 0) return null;
  const list = labels.length === 1 ? labels[0] : `${labels.slice(0, -1).join(", ")} or ${labels[labels.length - 1]}`;
  return `${provider} does not report ${list}.`;
}

export function commandTitle(c: CommandRecord): string {
  if (c.command) return c.command;
  const input = c.input;
  if (input && typeof input === "object") {
    const o = input as Record<string, unknown>;
    for (const k of ["command", "file_path", "path", "pattern", "title", "url"]) {
      if (typeof o[k] === "string") return `${c.tool} ${o[k] as string}`;
    }
  }
  return c.tool;
}

export function statusTone(c: CommandRecord): Tone {
  switch (c.status) {
    case "succeeded":
      return "ok";
    case "failed":
      return "error";
    case "rejected":
    case "unfinished":
      return "warn";
    default:
      return "accent";
  }
}

export function statusLabel(c: CommandRecord): string {
  if (c.status === "running") return "running";
  if (c.status === "rejected") return "not run";
  if (c.status === "unfinished") return "no result";
  return c.exit_code !== null && c.exit_code !== 0 ? `exit ${c.exit_code}` : c.status;
}

/** "2.4s" for short calls, "3m 05s" for long ones. */
export function durationText(ms: number | null): string | null {
  if (ms === null) return null;
  if (ms < 1000) return `${ms}ms`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)}s`;
  const m = Math.floor(ms / 60_000);
  const s = Math.floor((ms % 60_000) / 1000);
  return `${m}m ${String(s).padStart(2, "0")}s`;
}

/** Splits text at redaction marks so they can be shown as such. */
export function splitRedacted(text: string): { text: string; redacted: boolean }[] {
  const parts: { text: string; redacted: boolean }[] = [];
  let rest = text;
  for (;;) {
    const i = rest.indexOf(REDACTED);
    if (i < 0) break;
    if (i > 0) parts.push({ text: rest.slice(0, i), redacted: false });
    parts.push({ text: REDACTED, redacted: true });
    rest = rest.slice(i + REDACTED.length);
  }
  if (rest) parts.push({ text: rest, redacted: false });
  return parts;
}
