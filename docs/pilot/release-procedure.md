# Pilot release procedure

How to build a pilot `Switchyard.app` that matches one exact commit. Last done for S7, commit
`165034e`; that build's results are at the end.

No signing or notarization yet: pilot builds are hand-delivered only.

## Rules

1. **Build from a clean export of a commit, never from a working copy.** A developer checkout can
   hold uncommitted changes. `npm run build` in it would ship them without any record.
2. **Use the default Cargo target folder.**
   - `CARGO_TARGET_DIR` must be **unset**: `scripts/prepare-core-sidecar.mjs` builds Core with
     `cargo build --release` but copies `<export>/target/release/switchyard-core` regardless of
     that variable.
   - With the variable set, the bundle could get a stale Core from an earlier build.
3. **Don't build into the folder of an app that is running.** Building in a separate export folder
   keeps a running `target/release/bundle/macos/Switchyard.app` untouched.
4. **One build at a time,** on a machine that isn't otherwise heavily loaded.

## Steps

Set these first, in the same shell. `REPO` is the path of your Switchyard checkout.

```sh
REPO=/path/to/your/switchyard/checkout
COMMIT=<full or short commit id>
OUT=$HOME/switchyard-release/$COMMIT
```

**1. Export exactly that commit.**

```sh
mkdir -p "$OUT/src"
git -C "$REPO" archive "$COMMIT" | tar -x -C "$OUT/src"
```

**2. Build.**

```sh
cd "$OUT/src"
unset CARGO_TARGET_DIR
npm ci                     # npm >= 11; S7 linked the checkout's node_modules instead, so this step is unverified
npm run build              # Core sidecar, then the Tauri app
```

The app is at `$OUT/src/target/release/bundle/macos/Switchyard.app`. On a loaded Intel MacBook it
took about 35 minutes.

**3. Write the build manifest.**

```sh
APP="$OUT/src/target/release/bundle/macos/Switchyard.app"
{
  echo "commit: $(git -C "$REPO" rev-parse "$COMMIT")"
  echo "built: $(date -u +%Y-%m-%dT%H:%M:%SZ) on $(uname -m), $(sw_vers -productVersion)"
  echo "rustc: $(rustc --version)"
  echo "node: $(node --version)"
  echo "files in the bundle:"
  (cd "$APP" && find . -type f | sort)
  echo "sha256:"
  shasum -a 256 "$APP/Contents/MacOS/switchyard-core" "$APP/Contents/MacOS/switchyard-desktop" \
    "$OUT/src/target/release/switchyard-core" | sed "s#$OUT/src/##"
} > "$OUT/BUILD-MANIFEST.txt"
```

**4. Check before handing it out.** Each of these must hold:

- **Source:** the export equals the commit. This prints nothing:

  ```sh
  mkdir "$OUT/check" && git -C "$REPO" archive "$COMMIT" | tar -x -C "$OUT/check"
  diff -rq "$OUT/check" "$OUT/src" -x target -x node_modules -x binaries -x dist
  ```

- **Core:** the bundled `switchyard-core` has the same SHA-256 as `target/release/switchyard-core`
  (both are in the manifest).
- **Contents:** the bundle holds exactly `Info.plist`, `MacOS/switchyard-desktop`,
  `MacOS/switchyard-core` and `Resources/icon.icns`. No database, log or workspace.
- **Architecture:** `file "$APP"/Contents/MacOS/*` must show `x86_64`. The first cohort is Intel
  Macs only.
- **Startup and shutdown with isolated data.** Run this from a new shell, so no agent CLI can be
  used:

  ```sh
  mkdir -p /tmp/sy-check
  SWITCHYARD_DATA_DIR=/tmp/sy-check/data SWITCHYARD_SOCKET=/tmp/sy-check/core.sock \
  SWITCHYARD_CLAUDE_BIN=/usr/bin/false SWITCHYARD_CODEX_BIN=/usr/bin/false \
  SWITCHYARD_GEMINI_BIN=/usr/bin/false "$APP/Contents/MacOS/switchyard-desktop" &
  ```

  Then:
  1. The top bar says "Core connected · pid N", and `ps -o command= -p N` is the bundle's own
     `switchyard-core`.
  2. Core's socket appears at `/tmp/sy-check/core.sock`.
  3. **Settings → Stop… → Stop Core** ends Core within seconds, and removes the socket and the
     database's `-wal`/`-shm` files.
  4. **Start Core** brings it back on the same data.
  5. Stop it again and quit the app. No process from `$APP` is left (`pgrep -fl "$APP"`).

**5. Hand over** the app and `BUILD-MANIFEST.txt` together. The pilot user can confirm their copy
with:

```sh
shasum -a 256 /Applications/Switchyard.app/Contents/MacOS/switchyard-core
```

Compare the result with the manifest.

## Why a manifest

Core reports only its version (`0.1.0`), not its commit. The manifest is the record connecting a
binary to its source. Embedding the commit in Core, so `system.health` and the app show it, is a
small code change that was decided against for now (2026-12-07). `BUILD-MANIFEST.txt` is the
provenance record.

## Last build (S7, 2026-12-07)

- **Source and Core:**
  - commit `165034e`; the export was identical to `git archive 165034e`;
  - `switchyard-core` SHA-256 `0e434fc33ec7c5fb83824d15a33e1ba036f0153bcada9861ed5b2228d9c139c8`,
    identical in the bundle, the staged sidecar and `target/release`.
- **Bundle:** four files, x86_64 only, built on macOS on an Intel Core i7. Not signed; no DMG.
- **Isolated launch:**
  - Core up in about 10 s;
  - `system.health` ok, schema 14, protocol 4;
  - Stop: Core exited in about 2 s, with the socket and WAL removed;
  - Start again: up in about 1 s on the same data;
  - nothing left running after quitting.
