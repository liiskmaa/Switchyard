#!/usr/bin/env node
// Keeps Cargo's build output from filling the disk.
//
// Cargo never deletes superseded artifacts: every code change and every
// integration-test binary leaves a new `name-<hash>` file in `deps/`, and the
// old ones stay forever (target/debug reached 31 GB). This runs before
// `npm run dev`, `npm test`, `npm run lint` and `npm run build:core`: when a
// profile's intermediate output (deps, build, incremental, .fingerprint) is
// over the limit, it is removed and the next build starts fresh.
//
// The top-level binaries (switchyard-core, the fakes, the desktop app) are
// kept, so a running Core and Settings → Restart keep working.
//
// Limit: SWITCHYARD_TARGET_MAX_GB (default 8) per profile. `--force` prunes
// regardless of size.

import { existsSync, lstatSync, readdirSync, rmSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(fileURLToPath(new URL(".", import.meta.url)), "..");
const target = process.env.CARGO_TARGET_DIR || join(root, "target");
const limitGb = Number(process.env.SWITCHYARD_TARGET_MAX_GB || 8);
const force = process.argv.includes("--force");
const PRUNABLE = ["deps", "build", "incremental", ".fingerprint", "examples"];

function size(path) {
  let total = 0;
  const stack = [path];
  while (stack.length > 0) {
    const p = stack.pop();
    let st;
    try {
      st = lstatSync(p);
    } catch {
      continue;
    }
    if (st.isDirectory()) {
      for (const e of readdirSync(p)) stack.push(join(p, e));
    } else {
      total += st.blocks * 512;
    }
  }
  return total;
}

const gb = (n) => (n / 1024 ** 3).toFixed(1);

for (const profile of ["debug", "release"]) {
  const dir = join(target, profile);
  if (!existsSync(dir)) continue;
  const parts = PRUNABLE.map((d) => join(dir, d)).filter(existsSync);
  const used = parts.reduce((n, p) => n + size(p), 0);
  if (!force && used <= limitGb * 1024 ** 3) continue;
  for (const p of parts) rmSync(p, { recursive: true, force: true });
  // Libraries and dep-info files at the top level are rebuilt too; binaries stay.
  for (const e of readdirSync(dir)) {
    if (/\.(rlib|a|d|dylib)$/.test(e)) rmSync(join(dir, e), { force: true });
  }
  console.log(`prune-target: removed ${gb(used)} GB of old build output from target/${profile} (limit ${limitGb} GB)`);
}
