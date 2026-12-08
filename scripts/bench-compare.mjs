#!/usr/bin/env node
// Compares benchmark runs (crates/switchyard-core/tests/benchmark.rs).
//
//   node scripts/bench-compare.mjs [results.jsonl] [--by label|git]
//
// One table per scenario, one row per label (or commit): runs, passed, and
// the median of each figure. Medians, because one run of a model is noisy;
// compare rows with the same scenario and lead model only.
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

const args = process.argv.slice(2);
const byIndex = args.indexOf("--by");
const by = byIndex >= 0 ? args[byIndex + 1] : "label";
const file =
  args.find((a, i) => !a.startsWith("--") && (byIndex < 0 || i !== byIndex + 1)) ??
  join(dirname(fileURLToPath(import.meta.url)), "../target/bench/results.jsonl");

const runs = readFileSync(file, "utf8")
  .split("\n")
  .filter((l) => l.trim())
  .map((l) => JSON.parse(l));

const median = (xs) => {
  const v = xs.filter((x) => typeof x === "number").sort((a, b) => a - b);
  if (v.length === 0) return null;
  const m = Math.floor(v.length / 2);
  return v.length % 2 ? v[m] : (v[m - 1] + v[m]) / 2;
};
const k = (n) => (n == null ? "–" : n >= 1000 ? `${Math.round(n / 1000)}k` : String(Math.round(n)));

const columns = [
  ["tokens", (r) => r.measure.total_tokens, k],
  ["sent", (r) => r.measure.input_tokens, k],
  ["cache rd", (r) => r.measure.cached_input_tokens, k],
  ["cache wr", (r) => r.measure.cache_write_tokens, k],
  ["output", (r) => r.measure.output_tokens, k],
  ["requests", (r) => r.measure.requests, k],
  ["turns", (r) => r.measure.turns, k],
  ["lead turns", (r) => r.team.supervision_turns, k],
  ["corrections", (r) => r.team.corrections, k],
  ["side", (r) => r.measure.side_tokens, k],
  ["minutes", (r) => r.wall_ms / 60000, (n) => (n == null ? "–" : n.toFixed(1))],
  ["$ est", (r) => r.measure.cost_usd_estimate, (n) => (n == null ? "–" : n.toFixed(2))],
];

const groupKey = (r) => {
  const g = by === "git" ? `${r.git ?? "?"}${r.dirty ? "+" : ""}` : (r.label ?? `${r.git ?? "?"}${r.dirty ? "+" : ""}`);
  return `${g} · ${r.lead?.model ?? "default"}`;
};

for (const scenario of [...new Set(runs.map((r) => r.scenario))]) {
  const rows = new Map();
  for (const r of runs.filter((r) => r.scenario === scenario)) {
    const key = groupKey(r);
    rows.set(key, [...(rows.get(key) ?? []), r]);
  }
  const header = ["run", "n", "passed", ...columns.map((c) => c[0])];
  const table = [...rows].map(([key, rs]) => [
    key,
    String(rs.length),
    `${rs.filter((r) => r.passed).length}/${rs.length}`,
    ...columns.map(([, get, fmt]) => fmt(median(rs.map(get)))),
  ]);
  const widths = header.map((h, i) => Math.max(h.length, ...table.map((row) => row[i].length)));
  const line = (row) => row.map((c, i) => (i === 0 ? c.padEnd(widths[i]) : c.padStart(widths[i]))).join("  ");
  console.log(`\n${scenario} (median per run)`);
  console.log(line(header));
  for (const row of table) console.log(line(row));
}
