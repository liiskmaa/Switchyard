# Pilot prerequisites (operator checklist)

What must be done before the first pilot user receives a build. Each item has a check that says
when it is done.

| # | Prerequisite | Done when | Status |
|---|---|---|---|
| 1 | Historical secret flags classified (below) | Every flagged value is marked real or false positive by the operator, on this Mac, without the values leaving it | Open |
| 2 | Confirmed credentials rotated | Each real credential is revoked at its provider and replaced | Open |
| 3 | Decision on the history itself | One of ADR 0051's options chosen: leave it (IPC already redacts it on read) or an offline scrub (needs its own approval and a backup) | Open; the current decision is "leave unchanged" |
| 4 | Pilot build made with the release procedure | `BUILD-MANIFEST.txt` exists and every check in [release-procedure.md](release-procedure.md) passed | Done for `165034e` (x86_64) |
| 5 | Pilot user's architecture | The pilot user's Mac is Intel. Apple Silicon is excluded from the first cohort (decided 2026-12-07) | Decided: Intel only. Checked per user |
| 6 | Supported configuration stated | Pilot users get [README.md](README.md) with the support matrix (Claude Code 2.1.337, Codex 0.166.0, Gemini not supported) | Done |
| 7 | Feedback channel and weekly check-in agreed | Contact, weekly time and the log template in [validation-plan.md](validation-plan.md) sent | Open |
| 8 | Data agreement | The pilot user confirms the repository holds no production secrets or client data they may not send to Anthropic and OpenAI | Open (per user) |

**Pilot data:** this means pilot users' repositories and their results. None of it should be put
on the operator's machine until items 1–3 are done. Pilot users run Switchyard on their own Macs
with a fresh data folder; the bundle contains no data (checked).

## Classifying the 60 historical flags

**What the scan found** (read-only, counts only):
- **Command:** `cargo run -p switchyard-storage --example redaction_scan -- "<data dir>/switchyard.db"`.
- **Re-run 2026-12-07:** still 60 values.
  - **53 in `events.payload`:** 41 `agent.tool_completed`, 9 `agent.tool_started`, 1
    `agent.message`, 1 `agent.permission_evaluated`, 1 `agent.turn_completed`.
  - **7 in `policy_evaluations.input`.**
- **Kinds:**
  - `assignment` (a `NAME=value` or `name: value` with a secret-like name): 54;
  - `flag` (`--token value`): 4;
  - `url_credentials` (`scheme://user:pass@`): 4;
  - `token_shape` (a known token format such as `sk-…`, `ghp_…`, `AKIA…`): 1.

  One value can match several kinds.

**What the classes mean:**
- **Probably real:** `token_shape` and `url_credentials`. These have the shape of a real credential.
- **Undecided:** `assignment` and `flag` match names such as `API_KEY=` or `--token`. They include
  test placeholders and examples, so each must be judged.

**Rules:**
- Values are never printed into chat, reports, logs, tickets or AI tools.
- The database, the journal and its backups are not modified.
- Only the operator does this, on this Mac.

**Step 1: check the credentials you hold.** This is the most useful check and needs no new tool.
For each credential you actually use (API keys, tokens, passwords in `.env` files, the keychain, CI
settings), ask the database whether it occurs, without printing anything but a count:

```sh
python3 - <<'EOF'
import getpass, os, sqlite3
db = os.path.expanduser("~/Library/Application Support/Switchyard/switchyard.db")
con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
while True:
    label = input("Credential label (empty to stop): ").strip()
    if not label:
        break
    secret = getpass.getpass("Paste the credential (not shown): ")
    n_ev = con.execute("SELECT count(*) FROM events WHERE instr(payload, ?) > 0", (secret,)).fetchone()[0]
    n_pe = con.execute("SELECT count(*) FROM policy_evaluations WHERE instr(input, ?) > 0", (secret,)).fetchone()[0]
    print(f"{label}: events {n_ev}, policy evaluations {n_pe}")
EOF
```

- **Safe to run:**
  - the credential is read with `getpass` (not echoed, not in shell history or the process list);
  - the database is opened read-only;
  - only counts are printed.
- **Any non-zero count is a confirmed exposure:** rotate that credential.
- **Copies elsewhere:** the agent CLIs keep their own transcripts (`~/.claude/projects`,
  `~/.codex/sessions`), so assume the same credential is there too. Rotation covers both.

**Step 2: rotate.**
- Rotate every credential found in step 1.
- Also rotate the credentials behind the `token_shape` and `url_credentials` matches if step 1
  didn't find them (the credential may be one you no longer remember).
- Record the label, the date rotated, and who did it.
- Record no values.

**Step 3: the undecided `assignment`/`flag` matches.** After steps 1 and 2, the remaining matches
are credentials you don't hold (old, test or third-party values) or false positives. Classify
them as follows:

- **(a) Manually, read-only:**
  - The operator opens a read-only `sqlite3` session alone, finds the rows (the scan names the
    event types), and judges each value on screen.
  - Values are seen only by the operator, on this Mac.
  - Slow, and easy to miss one.
- **(b) A fingerprinting tool** was considered and **declined** (2026-12-07). Use (a).

When every match is classified and every real credential is rotated, items 1 and 2 are done.
