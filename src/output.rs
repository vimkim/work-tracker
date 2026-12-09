#![deny(clippy::print_stdout)]

use std::{
    fmt::Write as _,
    io::{self, IsTerminal, Write as _},
};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local};
use serde::Serialize;
use serde_json::Value;

use crate::db::{DependencyMutation, ListFilter, SearchHit, StatusTransition};
use crate::doctor::{Check, CheckStatus};
use crate::domain::{DependencyRef, HistoryEntry, Priority, Status, WorkDependencies, WorkItem};
use crate::todo::{TodoView, seoul_offset};

#[derive(Debug, Default, Clone, Copy, clap::ValueEnum)]
pub enum ColorMode {
    #[default]
    Auto,
    Always,
    Never,
}

impl ColorMode {
    pub fn resolve(self, json: bool) -> Colors {
        Colors(self.enabled(
            json,
            std::io::stdout().is_terminal(),
            std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty()),
            std::env::var_os("TERM").is_some_and(|value| value == "dumb"),
        ))
    }

    fn enabled(self, json: bool, terminal: bool, no_color: bool, dumb: bool) -> bool {
        !json
            && match self {
                Self::Auto => terminal && !no_color && !dumb,
                Self::Always => true,
                Self::Never => false,
            }
    }
}

/// Styles already-padded cells so escape sequences do not affect column widths.
#[derive(Debug, Default, Clone, Copy)]
pub struct Colors(bool);

impl Colors {
    fn paint(self, text: impl std::fmt::Display, style: &str) -> String {
        if self.0 {
            format!("\x1b[{style}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    fn status(self, status: Status, width: usize) -> String {
        let text = format!("{status:<width$}");
        match status {
            Status::Active | Status::Done => self.paint(text, "32"),
            Status::Waiting => self.paint(text, "33"),
            Status::Blocked => self.paint(text, "31"),
            Status::Cancelled | Status::Deleted => self.paint(text, "2"),
            Status::Pending => text,
        }
    }

    fn priority(self, priority: Priority, width: usize) -> String {
        let text = format!("{priority:<width$}");
        match priority {
            Priority::High => self.paint(text, "1;35"),
            Priority::Low => self.paint(text, "2"),
            Priority::Normal => text,
        }
    }
}

/// The index form of a Work Item: enough to choose which items to `show`.
#[derive(Serialize)]
pub struct CompactItem<'a> {
    id: i64,
    status: Status,
    title: &'a str,
    workdir: Option<&'a str>,
    priority: Priority,
    planned_date: Option<chrono::NaiveDate>,
    due_date: Option<chrono::NaiveDate>,
    updated_at: DateTime<chrono::Utc>,
}

impl<'a> From<&'a WorkItem> for CompactItem<'a> {
    fn from(item: &'a WorkItem) -> Self {
        Self {
            id: item.id,
            status: item.status,
            title: &item.title,
            workdir: item.workdir.as_deref(),
            priority: item.schedule.priority,
            planned_date: item.schedule.planned_date,
            due_date: item.schedule.due_date,
            updated_at: item.updated_at,
        }
    }
}

#[derive(Serialize)]
struct SearchResult<'a> {
    #[serde(flatten)]
    item: CompactItem<'a>,
    matched_in: &'a str,
    snippet: &'a str,
}

pub fn print_search_json(hits: &[SearchHit]) -> Result<()> {
    print_json(
        &hits
            .iter()
            .map(|hit| SearchResult {
                item: CompactItem::from(&hit.item),
                matched_in: hit.matched_in,
                snippet: &hit.snippet,
            })
            .collect::<Vec<_>>(),
    )
}

pub fn print_search(hits: &[SearchHit], colors: Colors) -> Result<()> {
    if hits.is_empty() {
        writeln!(io::stdout(), "No matching work items.")?;
        return Ok(());
    }
    for hit in hits {
        writeln!(
            io::stdout(),
            "{:<7} {} {}",
            hit.item.id,
            colors.status(hit.item.status, 10),
            hit.item.title
        )?;
        writeln!(
            io::stdout(),
            "        {}",
            colors.paint(format!("{}: {}", hit.matched_in, hit.snippet), "2")
        )?;
    }
    Ok(())
}

pub fn print_checks(checks: &[Check], json: bool, colors: Colors) -> Result<()> {
    if json {
        let ok = !checks.iter().any(Check::failed_required);
        return print_json(&serde_json::json!({"ok": ok, "checks": checks}));
    }
    for check in checks {
        let (label, style) = match check.status {
            CheckStatus::Ok => ("ok", "32"),
            CheckStatus::Warn => ("warn", "33"),
            CheckStatus::Fail => ("FAIL", "31"),
        };
        writeln!(
            io::stdout(),
            "{} {:<10} {}",
            colors.paint(format!("{label:<5}"), style),
            check.name,
            check.detail
        )?;
    }
    Ok(())
}

pub fn print_compact_json(items: &[WorkItem]) -> Result<()> {
    print_json(&items.iter().map(CompactItem::from).collect::<Vec<_>>())
}

pub fn print_json(value: &impl Serialize) -> Result<()> {
    writeln!(io::stdout(), "{}", serde_json::to_string_pretty(value)?)?;
    Ok(())
}

// This is the rendering order, not a substitute for inspecting the live schema.
// Both the schema and each serialized item must match these rendered fields.
const ITEM_FIELDS: &[(&str, &str)] = &[
    ("id", "ID:"),
    ("status", "Status:"),
    ("title", "Title:"),
    ("workdir", "Work dir:"),
    ("priority", "Priority:"),
    ("planned_date", "Planned:"),
    ("due_date", "Due:"),
    ("description", "Description:"),
    ("created_at", "Created:"),
    ("updated_at", "Updated:"),
    ("deleted_at", "Deleted:"),
    ("purge_after", "Purge after:"),
];

pub fn item_field_names() -> impl Iterator<Item = &'static str> {
    ITEM_FIELDS.iter().map(|(name, _)| *name)
}

/// Validate the actual serializer, so adding a label alone cannot satisfy coverage.
pub fn item_json(item: &WorkItem) -> Result<Value> {
    let value = serde_json::to_value(item)?;
    check_item_fields(&value)?;
    Ok(value)
}

fn check_item_fields(value: &Value) -> Result<()> {
    let fields = value
        .as_object()
        .context("Work Item must serialize to an object")?;
    let missing: Vec<_> = item_field_names()
        .filter(|name| !fields.contains_key(*name))
        .collect();
    let unknown: Vec<_> = fields
        .keys()
        .filter(|name| !item_field_names().any(|field| field == name.as_str()))
        .collect();
    if !missing.is_empty() || !unknown.is_empty() {
        bail!(
            "Work Item serialization does not match detail fields: missing fields {missing:?}; unknown fields {unknown:?}"
        );
    }
    Ok(())
}

pub fn format_item(item: &WorkItem, colors: Colors) -> Result<String> {
    let fields = item_json(item)?;
    let mut text = String::new();
    for &(name, label) in ITEM_FIELDS {
        let value = &fields[name];
        let rendered = match name {
            "status" => colors.status(item.status, 0),
            "priority" => colors.priority(item.schedule.priority, 0),
            "workdir" => value.as_str().unwrap_or("unknown").to_owned(),
            "created_at" | "updated_at" | "deleted_at" | "purge_after" if !value.is_null() => {
                DateTime::parse_from_rfc3339(
                    value
                        .as_str()
                        .context("Work Item timestamp must be a string")?,
                )?
                .with_timezone(&Local)
                .format("%Y-%m-%d %H:%M:%S%.f %:z")
                .to_string()
            }
            _ if value.is_null() => "-".to_owned(),
            _ => value
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string()),
        };
        writeln!(text, "{label:<12} {rendered}").unwrap();
    }
    Ok(text)
}

pub fn format_item_with_deps(
    item: &WorkItem,
    deps: &WorkDependencies,
    colors: Colors,
) -> Result<String> {
    let mut text = format_item(item, colors)?;
    if !deps.blocked_by.is_empty() {
        writeln!(
            text,
            "{:<12} {}",
            "Blocked by:",
            format_dep_refs(&deps.blocked_by, colors)
        )
        .unwrap();
    }
    if !deps.blocks.is_empty() {
        writeln!(
            text,
            "{:<12} {}",
            "Blocks:",
            format_dep_refs(&deps.blocks, colors)
        )
        .unwrap();
    }
    Ok(text)
}

fn format_dep_refs(refs: &[DependencyRef], colors: Colors) -> String {
    refs.iter()
        .map(|dep| {
            format!(
                "#{} [{}] {}",
                dep.id,
                colors.status(dep.status, 0),
                dep.title
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn print_item(item: &WorkItem, colors: Colors) -> Result<()> {
    write!(io::stdout(), "{}", format_item(item, colors)?)?;
    Ok(())
}

pub fn print_item_with_deps(
    item: &WorkItem,
    deps: &WorkDependencies,
    colors: Colors,
) -> Result<()> {
    write!(
        io::stdout(),
        "{}",
        format_item_with_deps(item, deps, colors)?
    )?;
    Ok(())
}

pub fn print_item_details_with_deps(
    items: &[(WorkItem, WorkDependencies)],
    filter: ListFilter,
    colors: Colors,
) -> Result<()> {
    if items.is_empty() {
        return match filter {
            ListFilter::Actionable => print_actionable_items(&[], colors),
            ListFilter::Ready => print_ready_items(&[], colors),
            ListFilter::All | ListFilter::Status(_) => print_items(&[], colors),
        };
    }
    // Format every item before writing, so validation errors cannot leave partial output.
    let details = items
        .iter()
        .map(|(item, deps)| format_item_with_deps(item, deps, colors))
        .collect::<Result<Vec<_>>>()?;
    write!(io::stdout(), "{}", details.join("\n"))?;
    match filter {
        ListFilter::Actionable => {
            writeln!(
                io::stdout(),
                "{}",
                colors.paint(actionable_footer(items.len()), "2")
            )?;
        }
        ListFilter::Ready => {
            writeln!(
                io::stdout(),
                "{}",
                colors.paint(ready_footer(items.len()), "2")
            )?;
        }
        ListFilter::All | ListFilter::Status(_) => {}
    }
    Ok(())
}

pub fn print_item_details(items: &[WorkItem], actionable: bool, colors: Colors) -> Result<()> {
    if items.is_empty() {
        return if actionable {
            print_actionable_items(items, colors)
        } else {
            print_items(items, colors)
        };
    }
    // Format every item before writing, so validation errors cannot leave partial output.
    let details = items
        .iter()
        .map(|item| format_item(item, colors))
        .collect::<Result<Vec<_>>>()?;
    write!(io::stdout(), "{}", details.join("\n"))?;
    if actionable {
        writeln!(
            io::stdout(),
            "{}",
            colors.paint(actionable_footer(items.len()), "2")
        )?;
    }
    Ok(())
}

pub fn print_items(items: &[WorkItem], colors: Colors) -> Result<()> {
    if items.is_empty() {
        writeln!(io::stdout(), "No work items.")?;
        return Ok(());
    }
    print_table(items, colors)
}

/// Prints the default `list` view and tells the reader how to widen it.
pub fn print_actionable_items(items: &[WorkItem], colors: Colors) -> Result<()> {
    if items.is_empty() {
        writeln!(
            io::stdout(),
            "No actionable work items. Use --all to include done and cancelled."
        )?;
        return Ok(());
    }
    print_table(items, colors)?;
    writeln!(
        io::stdout(),
        "{}",
        colors.paint(actionable_footer(items.len()), "2")
    )?;
    Ok(())
}

fn actionable_footer(count: usize) -> String {
    let noun = if count == 1 { "item" } else { "items" };
    format!("Showing {count} actionable work {noun}. Use --all to include done and cancelled.")
}

pub fn print_ready_items(items: &[WorkItem], colors: Colors) -> Result<()> {
    if items.is_empty() {
        writeln!(
            io::stdout(),
            "No ready work items. Use --all to include blocked, waiting, done, and cancelled."
        )?;
        return Ok(());
    }
    print_table(items, colors)?;
    writeln!(
        io::stdout(),
        "{}",
        colors.paint(ready_footer(items.len()), "2")
    )?;
    Ok(())
}

fn ready_footer(count: usize) -> String {
    let noun = if count == 1 { "item" } else { "items" };
    format!(
        "Showing {count} ready work {noun}. Use --all to include blocked, waiting, done, and cancelled."
    )
}

pub fn print_status_transition(
    transition: &StatusTransition,
    deps: &WorkDependencies,
    colors: Colors,
) -> Result<()> {
    print_item_with_deps(&transition.item, deps, colors)?;
    if !transition.unblocked.is_empty() {
        writeln!(io::stdout(), "\nUnblocked:")?;
        for dependent in &transition.unblocked {
            writeln!(
                io::stdout(),
                "  #{} [{}] {}",
                dependent.id,
                colors.status(dependent.status, 0),
                dependent.title
            )?;
        }
    }
    if !transition.still_blocked.is_empty() {
        writeln!(io::stdout(), "\nStill blocked by #{}:", transition.item.id)?;
        for dependent in &transition.still_blocked {
            writeln!(
                io::stdout(),
                "  #{} [{}] {}",
                dependent.id,
                colors.status(dependent.status, 0),
                dependent.title
            )?;
        }
    }
    Ok(())
}

pub fn print_dependencies(deps: &WorkDependencies, json: bool, colors: Colors) -> Result<()> {
    if json {
        return print_json(deps);
    }
    writeln!(
        io::stdout(),
        "#{} [{}] ready: {}",
        deps.work_item_id,
        colors.status(deps.status, 0),
        if deps.ready { "yes" } else { "no" }
    )?;
    if deps.blocked_by.is_empty() {
        writeln!(io::stdout(), "Blocked by:  -")?;
    } else {
        writeln!(
            io::stdout(),
            "Blocked by:  {}",
            format_dep_refs(&deps.blocked_by, colors)
        )?;
    }
    if deps.blocks.is_empty() {
        writeln!(io::stdout(), "Blocks:      -")?;
    } else {
        writeln!(
            io::stdout(),
            "Blocks:      {}",
            format_dep_refs(&deps.blocks, colors)
        )?;
    }
    Ok(())
}

#[derive(Serialize)]
struct DependencyMutationJson<'a> {
    item: &'a WorkItem,
    dependencies: &'a WorkDependencies,
    action: &'a str,
    changed_blockers: &'a [i64],
    status_changed: Option<StatusDelta>,
}

#[derive(Serialize)]
struct StatusDelta {
    from: Status,
    to: Status,
}

pub fn print_dependency_mutation(
    mutation: &DependencyMutation,
    action: &str,
    json: bool,
    colors: Colors,
) -> Result<()> {
    if json {
        return print_json(&DependencyMutationJson {
            item: &mutation.item,
            dependencies: &mutation.dependencies,
            action,
            changed_blockers: &mutation.changed_blockers,
            status_changed: mutation
                .status_changed
                .map(|(from, to)| StatusDelta { from, to }),
        });
    }
    if mutation.changed_blockers.is_empty() {
        writeln!(
            io::stdout(),
            "Dependencies unchanged for #{}.",
            mutation.item.id
        )?;
    } else {
        let ids = mutation
            .changed_blockers
            .iter()
            .map(|id| format!("#{id}"))
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(
            io::stdout(),
            "Dependencies {action} for #{}: {ids}",
            mutation.item.id
        )?;
    }
    if let Some((from, to)) = mutation.status_changed {
        writeln!(
            io::stdout(),
            "Status: {} -> {}",
            colors.status(from, 0),
            colors.status(to, 0)
        )?;
    }
    print_dependencies(&mutation.dependencies, false, colors)
}

fn print_table(items: &[WorkItem], colors: Colors) -> Result<()> {
    writeln!(
        io::stdout(),
        "{}",
        colors.paint(
            format!("{:<7} {:<10} {:<17} TITLE", "ID", "STATUS", "UPDATED"),
            "1"
        )
    )?;
    for item in items {
        writeln!(
            io::stdout(),
            "{:<7} {} {} {}",
            item.id,
            colors.status(item.status, 10),
            colors.paint(
                format!(
                    "{:<17}",
                    item.updated_at
                        .with_timezone(&Local)
                        .format("%Y-%m-%d %H:%M")
                ),
                "2"
            ),
            item.title
        )?;
    }
    Ok(())
}

pub fn print_history(entries: &[HistoryEntry], omitted: usize) -> Result<()> {
    if omitted > 0 {
        let noun = if omitted == 1 { "entry" } else { "entries" };
        writeln!(
            io::stdout(),
            "{omitted} earlier {noun} omitted. Remove --limit to show all."
        )?;
    } else if entries.is_empty() {
        writeln!(io::stdout(), "No history entries.")?;
        return Ok(());
    }
    for entry in entries {
        let session = entry
            .session_id
            .as_deref()
            .map(|session| format!(" (session {session})"))
            .unwrap_or_default();
        writeln!(
            io::stdout(),
            "{}  {:<14} by {}{session}",
            entry
                .occurred_at
                .with_timezone(&Local)
                .format("%Y-%m-%d %H:%M:%S %:z"),
            entry.kind,
            entry.actor
        )?;
        if let Some(note) = &entry.note {
            writeln!(io::stdout(), "  Note: {note}")?;
        }
        if entry.changes != serde_json::json!({}) {
            writeln!(io::stdout(), "  Changes: {}", entry.changes)?;
        }
    }
    Ok(())
}

pub fn format_todo(view: &TodoView) -> String {
    format_todo_colored(view, Colors::default())
}

pub fn format_todo_colored(view: &TodoView, colors: Colors) -> String {
    let mut text = format!(
        "Todo: {} through {} ({}; {} calendar day(s), including today)\n",
        view.window.start, view.window.end, view.window.timezone, view.window.days
    );
    text = colors.paint(text.trim_end(), "1") + "\n";
    if view.actions.is_empty() && view.blocked_waiting.is_empty() && view.finished.is_empty() {
        text.push_str("No scheduled work matches this window.\n");
        return text;
    }
    for (name, rows) in [
        ("Actions", &view.actions),
        ("Blocked / waiting", &view.blocked_waiting),
        ("Done / cancelled", &view.finished),
    ] {
        if rows.is_empty() {
            continue;
        }
        writeln!(text, "\n{}", colors.paint(name, "1")).unwrap();
        writeln!(
            text,
            "{}",
            colors.paint(
                format!(
                    "{:<7} {:<8} {:<8} {:<10} {:<10} {:<16} TITLE",
                    "ID", "PRIORITY", "STATUS", "DUE", "PLANNED", "UPDATED (KST)"
                ),
                "1"
            )
        )
        .unwrap();
        for row in rows {
            let item = &row.item;
            writeln!(
                text,
                "{:<7} {} {} {} {:<10} {} {}{}{}",
                item.id,
                colors.priority(item.schedule.priority, 8),
                colors.status(item.status, 8),
                colors.paint(
                    format!(
                        "{:<10}",
                        item.schedule
                            .due_date
                            .map(|d| d.to_string())
                            .unwrap_or_else(|| "-".into())
                    ),
                    if row.overdue { "31" } else { "0" },
                ),
                item.schedule
                    .planned_date
                    .map(|d| d.to_string())
                    .unwrap_or_else(|| "-".into()),
                colors.paint(
                    item.updated_at
                        .with_timezone(&seoul_offset())
                        .format("%Y-%m-%d %H:%M"),
                    "2"
                ),
                item.title.replace(['\n', '\r', '\t'], " "),
                if row.overdue {
                    colors.paint(" [overdue]", "31")
                } else {
                    String::new()
                },
                if row.carried_over {
                    colors.paint(" [carried over]", "33")
                } else {
                    String::new()
                },
            )
            .unwrap();
        }
    }
    writeln!(
        text,
        "\n{}",
        colors.paint(
            "Updated refers to the local ledger; external status is not refreshed.",
            "2"
        )
    )
    .unwrap();
    text
}

pub fn print_snapshot(snapshot: &crate::db::backup::Snapshot, json: bool) -> anyhow::Result<()> {
    if json {
        return print_json(snapshot);
    }
    writeln!(io::stdout(), "Snapshot: {}", snapshot.path.display())?;
    writeln!(io::stdout(), "Saved at: {}", snapshot.created_at)?;
    writeln!(
        io::stdout(),
        "{} Work Items, {} History Entries, {} bytes; integrity verified",
        snapshot.contents.work_items,
        snapshot.contents.history_entries,
        snapshot.size_bytes
    )?;
    Ok(())
}

pub fn print_snapshots(
    snapshots: &[crate::db::backup::Snapshot],
    json: bool,
) -> anyhow::Result<()> {
    if json {
        return print_json(&snapshots);
    }
    if snapshots.is_empty() {
        writeln!(
            io::stdout(),
            "No snapshots yet. Run work-tracker backup to save one."
        )?;
    }
    for snapshot in snapshots {
        writeln!(
            io::stdout(),
            "{}  {} items  {} history  {} bytes  {}",
            snapshot.created_at.format("%Y-%m-%d %H:%M:%S UTC"),
            snapshot.contents.work_items,
            snapshot.contents.history_entries,
            snapshot.size_bytes,
            snapshot.path.display()
        )?;
    }
    Ok(())
}

pub fn print_recovery(recovery: &crate::db::backup::Recovery, json: bool) -> anyhow::Result<()> {
    if json {
        return print_json(recovery);
    }
    writeln!(
        io::stdout(),
        "Recovered database: {}",
        recovery.database.display()
    )?;
    writeln!(
        io::stdout(),
        "From snapshot: {}",
        recovery.snapshot.display()
    )?;
    writeln!(
        io::stdout(),
        "{} Work Items, {} History Entries; integrity verified",
        recovery.contents.work_items,
        recovery.contents.history_entries
    )?;
    writeln!(
        io::stdout(),
        "Inspect this database with --database PATH, then point clients at it to resume."
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serialized_fields_must_match_the_fields_rendered_in_details() {
        let mut fields: serde_json::Map<String, Value> = item_field_names()
            .map(|name| (name.to_owned(), Value::Null))
            .collect();
        check_item_fields(&Value::Object(fields.clone())).unwrap();
        fields.remove("description");
        fields.insert("unrendered_context".to_owned(), Value::Null);
        let error = check_item_fields(&Value::Object(fields))
            .unwrap_err()
            .to_string();
        assert!(error.contains("missing fields [\"description\"]"));
        assert!(error.contains("unknown fields [\"unrendered_context\"]"));
        assert!(check_item_fields(&Value::Null).is_err());
    }

    #[test]
    fn color_policy_keeps_machine_output_plain_and_allows_explicit_overrides() {
        for terminal in [false, true] {
            for no_color in [false, true] {
                for dumb in [false, true] {
                    assert_eq!(
                        ColorMode::Auto.enabled(false, terminal, no_color, dumb),
                        terminal && !no_color && !dumb
                    );
                    assert!(ColorMode::Always.enabled(false, terminal, no_color, dumb));
                    assert!(!ColorMode::Never.enabled(false, terminal, no_color, dumb));
                    for mode in [ColorMode::Auto, ColorMode::Always, ColorMode::Never] {
                        assert!(!mode.enabled(true, terminal, no_color, dumb));
                    }
                }
            }
        }
    }

    #[test]
    fn actionable_footer_names_the_all_flag_and_agrees_in_number() {
        assert_eq!(
            actionable_footer(1),
            "Showing 1 actionable work item. Use --all to include done and cancelled."
        );
        assert_eq!(
            actionable_footer(10),
            "Showing 10 actionable work items. Use --all to include done and cancelled."
        );
    }
}
