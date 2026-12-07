//! The dependency hand-off's aggregate bound (ADR 0058, A3).
//!
//! A task's `dependencies` (each one's structured report, the files its
//! session opened, its report file and identity) take at most
//! [`MAX_HANDOFF_BYTES`] of the prompt **in total**, measured the way the
//! prompt carries them: the pretty-printed `dependencies` field of the
//! context plus the note that explains them.
//!
//! What is kept, in order, for every dependency:
//! 1. identity and status (task, title, status, assignment, report file);
//! 2. the report's type and summary;
//! 3. blockers and open questions;
//! 4. findings and evidence;
//! 5. the files read, with their line anchors;
//! 6. the report's other fields;
//! 7. the report's texts in full instead of shortened.
//!
//! The budget is shared by water-filling: dependencies that need little get
//! all they need, the rest split what is left equally, so an early dependency
//! cannot take the whole budget. Paths and anchors are never shortened: a file
//! entry, or a `path`/`file`/`line` field, is kept whole or left out and
//! counted. Every cut is explicit: `report_shortened`, `omitted` (entries
//! left out per list) and `omitted_fields` (report fields left out); a
//! dependency left out entirely is counted in the context's
//! `dependencies_omitted`. Deterministic: the same input gives the same output.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::context::ContextDependency;
use crate::model::TaskStatus;

/// The most the whole dependency hand-off may take in a prompt (32 KiB).
pub const MAX_HANDOFF_BYTES: usize = 32 * 1024;

/// The note the prompt adds when any dependency hands something on.
pub const HANDOFF_NOTE: &str = "\nEach entry of `dependencies` is finished work this task builds on. Its `report` is \
     what that agent reported (a claim), `files_read` the files Switchyard saw its session open (a fact, with the \
     lines read as `path:FROM-TO`), and `report_file`, when present, its full report with Switchyard's own record. \
     The hand-off is bounded: `report_shortened` means texts were cut, `omitted` counts the entries left out of a \
     list, `omitted_fields` names report fields left out, and `dependencies_omitted` counts dependencies left out; \
     read `report_file` when you need what was cut. Build on this evidence: do not re-read those files or repeat \
     that investigation unless you need a detail the report lacks or have a specific reason to doubt it, and then \
     say which in your report.";

/// One dependency as Core read it, before bounding. `report` is already
/// redacted; `files_omitted` counts files Core's record did not list.
#[derive(Debug, Clone, PartialEq)]
pub struct HandoffInput {
    pub task_id: Uuid,
    pub title: String,
    pub status: TaskStatus,
    /// The accepted result's summary, used only without a report.
    pub result_summary: Option<String>,
    pub assignment_id: Option<Uuid>,
    pub report: Option<Value>,
    pub files_read: Vec<String>,
    pub files_omitted: usize,
    pub report_file: Option<String>,
}

/// The bounded hand-off: the dependencies to put in the context and how many
/// were left out entirely.
#[derive(Debug, Clone, PartialEq)]
pub struct Handoff {
    pub dependencies: Vec<ContextDependency>,
    pub omitted: usize,
}

/// Fields that name a place in the code: never shortened.
const PLACE_KEYS: &[&str] = &["path", "file", "file_path", "files", "location", "line", "lines"];
const TITLE_CHARS: usize = 200;
const SUMMARY_CHARS: usize = 2000;
const SHORT_SUMMARY_CHARS: usize = 300;
const ITEM_CHARS: usize = 500;
const FIELD_CHARS: usize = 1000;
const QUESTIONS: &[&str] = &["blockers", "open_questions", "question"];
const FINDINGS: &[&str] = &["findings", "evidence"];

/// The bytes the hand-off adds to the prompt: the `dependencies` (and
/// `dependencies_omitted`) fields as the pretty-printed context carries them,
/// plus the note. Zero without dependencies.
pub fn handoff_bytes(deps: &[ContextDependency], omitted: usize) -> usize {
    if deps.is_empty() && omitted == 0 {
        return 0;
    }
    #[derive(Serialize)]
    struct Shape<'a> {
        dependencies: &'a [ContextDependency],
        #[serde(skip_serializing_if = "is_zero")]
        dependencies_omitted: usize,
    }
    // The fields sit at the same depth in the context as in this object;
    // the comma, newline and indent around them are counted generously.
    let shape = Shape { dependencies: deps, dependencies_omitted: omitted };
    serde_json::to_string_pretty(&shape).map_or(usize::MAX, |s| s.len() + 8) + HANDOFF_NOTE.len()
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// Bounds the hand-off to `max` bytes (see the module documentation).
pub fn bound(inputs: &[HandoffInput], max: usize) -> Handoff {
    let attempt = |kept: usize| {
        let omitted = inputs.len() - kept;
        let deps = fill(&inputs[..kept], max, omitted);
        (handoff_bytes(&deps, omitted) <= max).then_some(Handoff { dependencies: deps, omitted })
    };
    if let Some(h) = attempt(inputs.len()) {
        return h;
    }
    // Not even every identity fits: keep the most leading dependencies that
    // do and count the rest (more kept never takes less room).
    let kept = longest_prefix(inputs.len(), |k| attempt(k).is_some());
    attempt(kept).unwrap_or(Handoff { dependencies: Vec::new(), omitted: inputs.len() })
}

/// Water-filling: each dependency gets what it needs, at most an equal
/// share of what is left, smallest needs first.
fn fill(inputs: &[HandoffInput], max: usize, omitted: usize) -> Vec<ContextDependency> {
    let full: Vec<ContextDependency> = inputs.iter().map(|i| render(i, usize::MAX)).collect();
    if handoff_bytes(&full, omitted) <= max {
        return full;
    }
    let overhead = handoff_bytes(&[], omitted.max(1));
    let mut budget = max.saturating_sub(overhead + 64);
    let mut order: Vec<usize> = (0..inputs.len()).collect();
    order.sort_by_key(|&i| (size(&full[i]), i));
    let mut out: Vec<Option<ContextDependency>> = vec![None; inputs.len()];
    let mut left = inputs.len();
    for i in order {
        let share = budget / left.max(1);
        let d = render_within(&inputs[i], share.min(size(&full[i])));
        budget = budget.saturating_sub(size(&d));
        left -= 1;
        out[i] = Some(d);
    }
    out.into_iter().flatten().collect()
}

/// A dependency's bytes inside the prompt's `dependencies` array.
fn size(d: &ContextDependency) -> usize {
    serde_json::to_string_pretty(d).map_or(usize::MAX, |s| s.len() + 4 * s.matches('\n').count() + 8)
}

/// [`render`] within `b` bytes, the bookkeeping of what was cut included:
/// renders again with less room until the result fits (or only the identity
/// is left).
fn render_within(i: &HandoffInput, b: usize) -> ContextDependency {
    let mut room = b;
    loop {
        let d = render(i, room);
        let n = size(&d);
        if n <= b || room == 0 {
            return d;
        }
        room = room.saturating_sub(n - b + 16);
    }
}

/// The richest form of one dependency whose parts take at most `b` bytes
/// (the record of what was cut comes on top; see [`render_within`]); at
/// least its identity.
fn render(i: &HandoffInput, b: usize) -> ContextDependency {
    let mut d = ContextDependency {
        task_id: i.task_id,
        title: shorten_str(&i.title, TITLE_CHARS),
        status: i.status,
        result_summary: None,
        assignment_id: i.assignment_id,
        report: None,
        report_shortened: false,
        files_read: Vec::new(),
        report_file: i.report_file.clone(),
        omitted: BTreeMap::new(),
        omitted_fields: Vec::new(),
    };
    let report = match &i.report {
        Some(Value::Object(r)) => Some(r),
        _ => None,
    };
    if report.is_none() {
        // Without a report, the accepted result's summary says what was done.
        for n in [SUMMARY_CHARS, SHORT_SUMMARY_CHARS] {
            d.result_summary = i.result_summary.as_deref().map(|s| shorten_str(s, n));
            if size(&d) <= b {
                break;
            }
        }
        if size(&d) > b {
            d.result_summary = None;
        }
        add_files(&mut d, i, b);
        return d;
    }
    let Some(full) = report else { return d };
    let mut rep = Map::new();
    if let Some(t) = full.get("type") {
        rep.insert("type".into(), t.clone());
    }
    d.report = Some(Value::Object(rep.clone()));
    if size(&d) > b {
        // Not even the report's type fits: identity only, the report counted as left out.
        d.report = None;
        d.omitted_fields = full.keys().map(|k| format!("report.{k}")).collect();
        d.report_shortened = true;
        if !i.files_read.is_empty() || i.files_omitted > 0 {
            d.omitted.insert("files_read".into(), i.files_read.len() + i.files_omitted);
        }
        return d;
    }
    if let Some(s) = full.get("summary") {
        let mut placed = false;
        for n in [SUMMARY_CHARS, SHORT_SUMMARY_CHARS] {
            let v = shorten_value(s, n);
            set(&mut d, "summary", v.clone());
            if size(&d) <= b {
                d.report_shortened |= &v != s;
                placed = true;
                break;
            }
        }
        if !placed {
            unset(&mut d, "summary");
            d.omitted_fields.push("report.summary".into());
            d.report_shortened = true;
        }
    }
    for key in QUESTIONS.iter().chain(FINDINGS) {
        if let Some(v) = full.get(*key) {
            add_field(&mut d, key, v, b, ITEM_CHARS);
        }
    }
    add_files(&mut d, i, b);
    let handled = |k: &str| k == "type" || k == "summary" || QUESTIONS.contains(&k) || FINDINGS.contains(&k);
    for (key, v) in full.iter().filter(|(k, _)| !handled(k)) {
        add_field(&mut d, key, v, b, FIELD_CHARS);
    }
    // Every field is in: the texts in full, if that fits.
    if d.omitted_fields.is_empty() && d.omitted.keys().all(|k| !k.starts_with("report.")) {
        let mut whole = d.clone();
        whole.report = Some(Value::Object(full.clone()));
        if size(&whole) <= b {
            whole.report_shortened = false;
            return whole;
        }
    }
    d
}

fn set(d: &mut ContextDependency, key: &str, v: Value) {
    if let Some(Value::Object(r)) = d.report.as_mut() {
        r.insert(key.to_owned(), v);
    }
}

fn unset(d: &mut ContextDependency, key: &str) {
    if let Some(Value::Object(r)) = d.report.as_mut() {
        r.remove(key);
    }
}

/// Adds one report field: whole (texts shortened to `chars`), or a list's
/// longest prefix that fits with the rest counted, or left out and named.
fn add_field(d: &mut ContextDependency, key: &str, v: &Value, b: usize, chars: usize) {
    let short = shorten_value(v, chars);
    set(d, key, short.clone());
    if size(d) <= b {
        d.report_shortened |= &short != v;
        return;
    }
    if let Value::Array(items) = &short {
        let k = longest_prefix(items.len(), |k| {
            set(d, key, Value::Array(items[..k].to_vec()));
            size(d) <= b
        });
        if k > 0 {
            set(d, key, Value::Array(items[..k].to_vec()));
            d.omitted.insert(format!("report.{key}"), items.len() - k);
            d.report_shortened = true;
            return;
        }
        unset(d, key);
        d.omitted.insert(format!("report.{key}"), items.len());
        d.report_shortened = true;
        return;
    }
    unset(d, key);
    d.omitted_fields.push(format!("report.{key}"));
    d.report_shortened = true;
}

/// Adds the files read, whole entries only: all, or the longest prefix that
/// fits; the rest (and those Core's record did not list) are counted.
fn add_files(d: &mut ContextDependency, i: &HandoffInput, b: usize) {
    d.files_read = i.files_read.clone();
    if size(d) > b {
        let files = i.files_read.clone();
        let k = longest_prefix(files.len(), |k| {
            d.files_read = files[..k].to_vec();
            size(d) <= b
        });
        d.files_read = files[..k].to_vec();
    }
    let left_out = i.files_read.len() - d.files_read.len() + i.files_omitted;
    if left_out > 0 {
        d.omitted.insert("files_read".into(), left_out);
    }
}

/// The largest `k` in `0..=n` for which `fits(k)` holds, assuming that it
/// holds for every smaller `k` once it holds for `k` (a prefix gets no bigger
/// by dropping entries).
fn longest_prefix(n: usize, mut fits: impl FnMut(usize) -> bool) -> usize {
    let (mut lo, mut hi) = (0, n);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if fits(mid) { lo = mid } else { hi = mid - 1 }
    }
    lo
}

fn shorten_str(s: &str, n: usize) -> String {
    if s.chars().count() > n { format!("{}…", s.chars().take(n).collect::<String>()) } else { s.to_owned() }
}

/// Shortens every text longer than `n` characters, except fields that name
/// a place in the code.
fn shorten_value(v: &Value, n: usize) -> Value {
    match v {
        Value::String(s) => Value::String(shorten_str(s, n)),
        Value::Array(a) => Value::Array(a.iter().map(|x| shorten_value(x, n)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| {
                    let x = if PLACE_KEYS.contains(&k.as_str()) { x.clone() } else { shorten_value(x, n) };
                    (k.clone(), x)
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::context::{TaskContext, render as render_prompt};

    fn input(title: &str, report: Option<Value>, files: Vec<String>) -> HandoffInput {
        HandoffInput {
            task_id: Uuid::from_u128(title.len() as u128 + 7),
            title: title.into(),
            status: TaskStatus::Completed,
            result_summary: Some("done".into()),
            assignment_id: Some(Uuid::from_u128(1)),
            report,
            files_read: files,
            files_omitted: 0,
            report_file: Some(format!(".switchyard/report-{title}.md")),
        }
    }

    fn big_report(tag: &str, n: usize) -> Value {
        json!({
            "type": "findings",
            "summary": format!("{tag}: {}", "summary words ".repeat(300)),
            "blockers": [format!("{tag} blocker")],
            "open_questions": [format!("{tag} question?")],
            "findings": (0..n).map(|i| json!({"title": format!("{tag} finding {i}"),
                "path": format!("src/{tag}/module_{i}.rs"), "line": i + 1,
                "evidence": format!("src/{tag}/module_{i}.rs:{} {}", i + 1, "evidence ".repeat(120))})).collect::<Vec<_>>(),
            "details": "details ".repeat(3000),
            "tests_run": [{"command": "cargo test", "outcome": "passed"}],
        })
    }

    fn files(tag: &str, n: usize) -> Vec<String> {
        (0..n).map(|i| format!("src/{tag}/file_{i}.rs:{}-{}", i * 10 + 1, i * 10 + 40)).collect()
    }

    /// The bytes the dependencies add to the real prompt (the note included).
    fn prompt_growth(h: &Handoff) -> usize {
        let base = TaskContext::example_for_tests();
        let mut with = base.clone();
        with.dependencies = h.dependencies.clone();
        with.dependencies_omitted = h.omitted;
        render_prompt(&with).len() - render_prompt(&base).len()
    }

    #[test]
    fn a_handoff_that_fits_is_kept_whole() {
        let r = json!({"type": "findings", "summary": "s", "findings": [{"title": "t", "path": "src/a.rs"}]});
        let h = bound(&[input("a", Some(r.clone()), files("a", 3))], MAX_HANDOFF_BYTES);
        let d = &h.dependencies[0];
        assert_eq!(d.report.as_ref(), Some(&r));
        assert!(!d.report_shortened && d.omitted.is_empty() && d.omitted_fields.is_empty());
        assert_eq!(d.files_read, files("a", 3));
        assert_eq!(d.result_summary, None, "the report carries the summary");
        assert!(handoff_bytes(&h.dependencies, 0) >= prompt_growth(&h), "the measure covers the prompt");
    }

    #[test]
    fn one_oversized_report_is_cut_explicitly_and_keeps_its_priorities() {
        let h = bound(&[input("big", Some(big_report("big", 200)), files("big", 300))], MAX_HANDOFF_BYTES);
        let d = &h.dependencies[0];
        assert!(prompt_growth(&h) <= MAX_HANDOFF_BYTES, "{}", prompt_growth(&h));
        assert!(handoff_bytes(&h.dependencies, h.omitted) <= MAX_HANDOFF_BYTES);
        let r = d.report.as_ref().unwrap();
        assert!(d.report_shortened);
        assert_eq!(r["type"], "findings");
        assert!(r["summary"].as_str().unwrap().ends_with('…'));
        assert_eq!(r["blockers"][0], "big blocker", "blockers come before findings");
        assert_eq!(r["open_questions"][0], "big question?");
        let kept = r["findings"].as_array().map_or(0, Vec::len);
        assert_eq!(kept + d.omitted.get("report.findings").copied().unwrap_or(0), 200, "{:?}", d.omitted);
        // A kept finding keeps its path whole.
        if kept > 0 {
            assert_eq!(r["findings"][0]["path"], "src/big/module_0.rs");
        }
        assert_eq!(d.files_read.len() + d.omitted.get("files_read").copied().unwrap_or(0), 300);
        assert!(d.files_read.iter().all(|f| files("big", 300).contains(f)), "entries whole");
    }

    #[test]
    fn many_dependencies_share_the_budget_and_none_is_silently_dropped() {
        let inputs: Vec<HandoffInput> = (0..12)
            .map(|i| {
                let tag = format!("dep{i:02}");
                input(&tag, Some(big_report(&tag, 40)), files(&tag, 40))
            })
            .collect();
        let h = bound(&inputs, MAX_HANDOFF_BYTES);
        assert!(prompt_growth(&h) <= MAX_HANDOFF_BYTES, "{}", prompt_growth(&h));
        assert_eq!(h.omitted, 0, "twelve identities fit");
        assert_eq!(h.dependencies.len(), 12);
        let sizes: Vec<usize> = h.dependencies.iter().map(size).collect();
        let (lo, hi) = (*sizes.iter().min().unwrap(), *sizes.iter().max().unwrap());
        assert!(hi < 2 * lo + 400, "a fair share each, not the first taking it all: {sizes:?}");
        for d in &h.dependencies {
            let r = d.report.as_ref().unwrap();
            assert!(r["blockers"].is_array() || d.omitted.contains_key("report.blockers"), "{d:?}");
        }
    }

    #[test]
    fn a_short_dependency_keeps_everything_beside_long_ones() {
        let small = json!({"type": "findings", "summary": "small", "findings": [{"title": "t", "path": "src/x.rs", "line": 3}]});
        let mut inputs = vec![input("small", Some(small.clone()), files("small", 2))];
        inputs.extend(
            (0..4).map(|i| input(&format!("long{i}"), Some(big_report("long", 100)), files("long", 100))),
        );
        let h = bound(&inputs, MAX_HANDOFF_BYTES);
        assert_eq!(h.dependencies[0].report.as_ref(), Some(&small), "needs little, gets all of it");
        assert_eq!(h.dependencies[0].files_read, files("small", 2));
        assert!(prompt_growth(&h) <= MAX_HANDOFF_BYTES);
    }

    #[test]
    fn more_dependencies_than_identities_fit_are_counted_not_lost() {
        let inputs: Vec<HandoffInput> =
            (0..400).map(|i| input(&format!("{i:03} {}", "t".repeat(150)), None, vec![])).collect();
        let h = bound(&inputs, MAX_HANDOFF_BYTES);
        assert!(h.omitted > 0);
        assert_eq!(h.dependencies.len() + h.omitted, 400);
        assert!(prompt_growth(&h) <= MAX_HANDOFF_BYTES, "{}", prompt_growth(&h));
        assert_eq!(h.dependencies[0].title, inputs[0].title, "titles under the limit are whole");
        let long = input(&"x".repeat(500), None, vec![]);
        let d = &bound(&[long], MAX_HANDOFF_BYTES).dependencies[0];
        assert_eq!(d.title.chars().count(), TITLE_CHARS + 1, "a long title is shortened with a mark");
    }

    #[test]
    fn long_paths_and_anchors_are_kept_whole_or_counted() {
        let long = |i: usize| format!("{}/file_{i}.rs:1-200", "deeply/nested/directory".repeat(12));
        let all: Vec<String> = (0..200).map(long).collect();
        let r = json!({"type": "findings", "summary": "s",
            "findings": (0..60).map(|i| json!({"title": "t", "path": long(i), "evidence": "e"})).collect::<Vec<_>>()});
        let h = bound(&[input("paths", Some(r), all.clone())], MAX_HANDOFF_BYTES);
        let d = &h.dependencies[0];
        assert!(d.files_read.iter().all(|f| all.contains(f)), "no file entry is cut");
        assert_eq!(d.files_read.len() + d.omitted["files_read"], 200);
        for f in d.report.as_ref().unwrap()["findings"].as_array().unwrap() {
            assert!(f["path"].as_str().unwrap().ends_with(":1-200"), "paths in findings are whole");
        }
        assert!(prompt_growth(&h) <= MAX_HANDOFF_BYTES);
    }

    #[test]
    fn multibyte_text_is_measured_in_bytes() {
        let r = json!({"type": "findings", "summary": "ü€😀".repeat(3000),
            "findings": (0..100).map(|i| json!({"title": format!("Prüfung {i} — 檢查"), "evidence": "日本語のテキスト".repeat(80)})).collect::<Vec<_>>()});
        let inputs: Vec<HandoffInput> =
            (0..3).map(|i| input(&format!("ü{i}"), Some(r.clone()), files("ü", 50))).collect();
        let h = bound(&inputs, MAX_HANDOFF_BYTES);
        assert!(prompt_growth(&h) <= MAX_HANDOFF_BYTES, "{}", prompt_growth(&h));
        assert!(handoff_bytes(&h.dependencies, h.omitted) <= MAX_HANDOFF_BYTES);
        for d in &h.dependencies {
            assert!(serde_json::to_string(d).is_ok());
            assert!(d.report_shortened);
        }
    }

    #[test]
    fn the_same_input_gives_the_same_handoff() {
        let inputs: Vec<HandoffInput> =
            (0..5).map(|i| input(&format!("d{i}"), Some(big_report("d", 60 + i)), files("d", 80))).collect();
        assert_eq!(bound(&inputs, MAX_HANDOFF_BYTES), bound(&inputs, MAX_HANDOFF_BYTES));
    }

    #[test]
    fn malformed_and_missing_reports_are_safe() {
        let inputs = vec![
            input("string", Some(json!("not an object")), files("s", 2)),
            input("array", Some(json!([1, 2, 3])), vec![]),
            input("none", None, vec![]),
            input("empty", Some(json!({})), vec![]),
        ];
        let h = bound(&inputs, MAX_HANDOFF_BYTES);
        assert_eq!(h.dependencies[0].report, None, "only an object is a report");
        assert_eq!(h.dependencies[0].result_summary.as_deref(), Some("done"));
        assert_eq!(h.dependencies[1].report, None);
        assert_eq!(h.dependencies[3].report, Some(json!({})));
    }

    #[test]
    fn files_core_did_not_list_are_counted() {
        let mut i = input("f", None, files("f", 3));
        i.files_omitted = 9;
        let h = bound(&[i], MAX_HANDOFF_BYTES);
        assert_eq!(h.dependencies[0].omitted["files_read"], 9);
    }
}
