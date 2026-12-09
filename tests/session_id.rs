use std::{
    path::Path,
    process::{Command, Output},
};

use anyhow::Result;
use rusqlite::Connection;
use serde_json::Value;
use tempfile::TempDir;
use work_tracker::{
    db::{SCHEMA_VERSION, Tracker},
    domain::Status,
};

/// Runs the CLI with every session source cleared, then applies `env`.
fn run(database: &Path, env: &[(&str, &str)], args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_work-tracker"));
    command
        .arg("--database")
        .arg(database)
        .args(args)
        .env("NO_COLOR", "1")
        .env("WORK_TRACKER_ACTOR", "session-test")
        .env_remove("WORK_TRACKER_SESSION_ID")
        .env_remove("CODEX_THREAD_ID")
        .env_remove("CLAUDE_CODE_SESSION_ID");
    for (name, value) in env {
        command.env(name, value);
    }
    command.output().unwrap()
}

fn stdout(output: Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn history_sessions(database: &Path, id: i64) -> Vec<Value> {
    let history: Value = serde_json::from_str(&stdout(run(
        database,
        &[],
        &["history", &id.to_string(), "--json"],
    )))
    .unwrap();
    history
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["session_id"].clone())
        .collect()
}

#[test]
fn every_history_write_records_the_tracker_session() -> Result<()> {
    let mut tracker = Tracker::open(Path::new(":memory:"))?.with_session_id(Some("s-1"));
    let blocker = tracker.create("Blocker", None, Status::Pending, "agent", None)?;
    let item = tracker.create("Item", None, Status::Pending, "agent", None)?;
    tracker.add_dependencies(item.id, &[blocker.id], "agent", None)?;
    tracker.update(item.id, Some("Item renamed"), None, "agent", None)?;
    tracker.add_note(item.id, "context", "agent")?;
    // Completing the blocker also writes an automatic-unblock entry on the item.
    tracker.set_status(blocker.id, Status::Done, "agent", None)?;
    // An already-applied status is idempotent and writes nothing.
    tracker.set_status(blocker.id, Status::Done, "agent", None)?;

    let entries = [tracker.history(blocker.id)?, tracker.history(item.id)?].concat();
    assert_eq!(entries.len(), 7, "{entries:#?}");
    assert!(
        entries
            .iter()
            .all(|entry| entry.session_id.as_deref() == Some("s-1")),
        "{entries:#?}"
    );
    Ok(())
}

#[test]
fn blank_or_absent_session_is_recorded_as_none() -> Result<()> {
    let mut tracker = Tracker::open(Path::new(":memory:"))?.with_session_id(Some("   "));
    let item = tracker.create("Item", None, Status::Pending, "agent", None)?;
    let mut tracker = tracker.with_session_id(None);
    tracker.add_note(item.id, "context", "agent")?;
    assert!(
        tracker
            .history(item.id)?
            .iter()
            .all(|entry| entry.session_id.is_none())
    );
    Ok(())
}

#[test]
fn opening_a_legacy_ledger_adds_session_id_and_keeps_history() -> Result<()> {
    let temp = TempDir::new()?;
    let path = temp.path().join("legacy.db");
    let legacy = Connection::open(&path)?;
    legacy.execute_batch(include_str!("fixtures/schema_v1.sql"))?;
    legacy.execute(
        "INSERT INTO work_items(id,title,status,created_at,updated_at) VALUES(42,'Legacy','pending',?1,?1)",
        ["2026-10-01T00:00:00.000Z"],
    )?;
    legacy.execute(
        "INSERT INTO history_entries(work_item_id,kind,actor,occurred_at,changes_json) VALUES(42,'created','legacy',?1,'{}')",
        ["2026-10-01T00:00:00.000Z"],
    )?;
    drop(legacy);

    let mut tracker = Tracker::open(&path)?.with_session_id(Some("s-new"));
    tracker.add_note(42, "after migration", "agent")?;
    drop(tracker);
    // Reopening must not try to add the column again.
    let history = Tracker::open(&path)?.history(42)?;
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].session_id, None);
    assert_eq!(history[1].session_id.as_deref(), Some("s-new"));

    let connection = Connection::open(&path)?;
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    assert_eq!(version, SCHEMA_VERSION);
    Ok(())
}

#[test]
fn cli_resolves_session_from_flag_then_codex_then_claude() {
    let temp = TempDir::new().unwrap();
    let database = temp.path().join("tracker.db");
    let created: Value = serde_json::from_str(&stdout(run(
        &database,
        &[("CLAUDE_CODE_SESSION_ID", "claude-1")],
        &["add", "Session work", "--json"],
    )))
    .unwrap();
    let id = created["id"].as_i64().unwrap().to_string();

    let both = [
        ("CLAUDE_CODE_SESSION_ID", "claude-1"),
        ("CODEX_THREAD_ID", "codex-1"),
    ];
    stdout(run(&database, &both, &["note", &id, "from codex"]));
    stdout(run(
        &database,
        &both,
        &["note", &id, "explicit", "--session-id", "manual-1"],
    ));
    stdout(run(
        &database,
        &[("WORK_TRACKER_SESSION_ID", "env-1")],
        &["status", &id, "active"],
    ));
    stdout(run(&database, &[], &["note", &id, "outside any session"]));

    assert_eq!(
        history_sessions(&database, created["id"].as_i64().unwrap()),
        [
            Value::from("claude-1"),
            Value::from("codex-1"),
            Value::from("manual-1"),
            Value::from("env-1"),
            Value::Null,
        ]
    );

    let human = stdout(run(&database, &[], &["history", &id]));
    assert!(
        human.contains("by session-test (session claude-1)"),
        "{human}"
    );
    assert!(
        human
            .lines()
            .any(|line| line.ends_with("by session-test") && line.contains("noted")),
        "{human}"
    );
}
