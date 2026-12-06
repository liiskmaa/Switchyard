//! Read-only assessment of a Switchyard database for secrets stored before the
//! redaction boundary existed (ADR 0051).
//!
//! ```sh
//! cargo run -p switchyard-storage --example redaction_scan -- "<data dir>/switchyard.db"
//! ```
//!
//! Opens the file read-only, checks every text value of every table with the same
//! rules Core applies, and prints counts per table, column and kind of secret:
//! never the values themselves. Secret-named variables of this process's own
//! environment are registered first, as Core does at startup.

use std::collections::BTreeMap;

use rusqlite::{Connection, OpenFlags, types::ValueRef};
use switchyard_events::redact;

/// Values checked, values with a likely secret, and matches per kind.
type Tally = (u64, u64, BTreeMap<&'static str, u64>);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: redaction_scan <switchyard.db>");
        std::process::exit(2);
    };
    redact::register_secret_env(std::env::vars());
    let conn = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let tables: Vec<String> = conn
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    // (table, column) -> (values checked, values with a secret, kinds)
    let mut report: BTreeMap<(String, String), Tally> = BTreeMap::new();
    // event_type -> events with a secret
    let mut by_event: BTreeMap<String, u64> = BTreeMap::new();
    for t in &tables {
        let columns: Vec<String> = conn
            .prepare(&format!("SELECT name FROM pragma_table_info('{t}')"))?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let is_events = t == "events";
        let select = if is_events {
            "event_type, payload".to_owned()
        } else {
            columns.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(", ")
        };
        let names: Vec<String> =
            if is_events { vec!["event_type".into(), "payload".into()] } else { columns.clone() };
        let mut stmt = conn.prepare(&format!("SELECT {select} FROM \"{t}\""))?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            for (i, col) in names.iter().enumerate() {
                let ValueRef::Text(bytes) = row.get_ref(i)? else { continue };
                let Ok(text) = std::str::from_utf8(bytes) else { continue };
                let entry = report.entry((t.clone(), col.clone())).or_default();
                entry.0 += 1;
                let kinds = redact::kinds(text);
                if kinds.is_empty() {
                    continue;
                }
                entry.1 += 1;
                for k in kinds {
                    *entry.2.entry(k).or_default() += 1;
                }
                if is_events && col == "payload" {
                    let et: String = row.get(0)?;
                    *by_event.entry(et).or_default() += 1;
                }
            }
        }
    }
    println!("table.column\tchecked\twith_secret\tkinds");
    let mut total = 0;
    for ((t, c), (checked, hits, kinds)) in &report {
        if *hits == 0 {
            continue;
        }
        total += hits;
        let k: Vec<String> = kinds.iter().map(|(k, n)| format!("{k}={n}")).collect();
        println!("{t}.{c}\t{checked}\t{hits}\t{}", k.join(" "));
    }
    if !by_event.is_empty() {
        println!("\nevents.payload by event_type:");
        for (et, n) in &by_event {
            println!("  {et}\t{n}");
        }
    }
    let checked: u64 = report.values().map(|v| v.0).sum();
    println!("\nvalues with a likely secret: {total}");
    println!("scanned: {} tables, {} text columns, {checked} values", tables.len(), report.len());
    // Further arguments: plain-text files (Core's log), scanned line by line.
    for file in std::env::args().skip(2) {
        let text = std::fs::read(&file).map(|b| String::from_utf8_lossy(&b).into_owned())?;
        let mut kinds: BTreeMap<&'static str, u64> = BTreeMap::new();
        let (mut lines, mut hits) = (0u64, 0u64);
        for line in text.lines() {
            lines += 1;
            let k = redact::kinds(line);
            if !k.is_empty() {
                hits += 1;
            }
            for k in k {
                *kinds.entry(k).or_default() += 1;
            }
        }
        let k: Vec<String> = kinds.iter().map(|(k, n)| format!("{k}={n}")).collect();
        let name = std::path::Path::new(&file).file_name().map(|n| n.to_string_lossy().into_owned());
        println!(
            "file {}\t{lines} lines\t{hits} with a likely secret\t{}",
            name.unwrap_or_default(),
            k.join(" ")
        );
    }
    Ok(())
}
