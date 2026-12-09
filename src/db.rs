use std::{
    collections::BTreeSet,
    path::Path,
    str::FromStr,
    time::{Duration as StdDuration, Instant},
};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, Local, LocalResult, NaiveTime, TimeZone, Utc};
use rusqlite::{
    Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params, types::Type,
};
use serde_json::{Map, Value, json};

use crate::domain::{
    DependencyRef, HistoryEntry, Priority, Schedule, ScheduleUpdate, Status, WorkDependencies,
    WorkItem, parse_date,
};
use crate::todo::{TodoView, TodoWindow};

pub mod backup;

const RETENTION_DAYS: i64 = 60;
pub const SCHEMA_VERSION: i64 = 5;
const BUSY_TIMEOUT: StdDuration = StdDuration::from_secs(5);

/// SQL list of the statuses that make a Work Item actionable. Keep in sync with
/// `Status::is_actionable`.
const ACTIONABLE_STATUSES: &str = "('pending', 'active', 'waiting', 'blocked')";

/// Shared ordering for the legacy list and Daily View: work that needs attention first,
/// then finished work, most recently updated first within each group.
const STATUS_PRIORITY_ORDER: &str = "CASE status
                 WHEN 'blocked' THEN 0
                 WHEN 'active' THEN 1
                 WHEN 'waiting' THEN 2
                 WHEN 'pending' THEN 3
                 ELSE 4
               END,
               updated_at DESC,
               id DESC";

/// Which Work Items `Tracker::list` returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListFilter {
    /// Only Actionable Work Items: pending, active, waiting, or blocked.
    Actionable,
    /// Only pending or active Work Items with zero unresolved blockers.
    Ready,
    /// Every status, including done and cancelled.
    All,
    /// Exactly one status.
    Status(Status),
}

#[derive(Debug, Clone)]
pub struct StatusTransition {
    pub item: WorkItem,
    pub unblocked: Vec<WorkItem>,
    pub still_blocked: Vec<DependencyRef>,
}

#[derive(Debug, Clone)]
pub struct DependencyMutation {
    pub item: WorkItem,
    pub dependencies: WorkDependencies,
    pub changed_blockers: Vec<i64>,
    pub status_changed: Option<(Status, Status)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkDirectoryFilter<'a> {
    All,
    Exact(&'a str),
    Unknown,
}

/// Fields supplied when creating a Work Item. Directory data is explicit;
/// the persistence layer does not inspect the process working directory.
pub struct NewWorkItem<'a> {
    pub title: &'a str,
    pub description: Option<&'a str>,
    pub status: Status,
    pub schedule: Schedule,
    pub workdir: Option<&'a str>,
}

/// None preserves a field; Some(None) explicitly clears an optional field.
#[derive(Debug, Default)]
pub struct WorkItemUpdate<'a> {
    pub title: Option<&'a str>,
    pub description: Option<Option<&'a str>>,
    pub schedule: ScheduleUpdate,
    pub workdir: Option<Option<&'a str>>,
}

pub struct Tracker {
    connection: Connection,
    session_id: Option<String>,
}

impl Tracker {
    pub fn open(path: &Path) -> Result<Self> {
        let mut connection = Connection::open(path)
            .with_context(|| format!("failed to open database {}", path.display()))?;
        connection.busy_timeout(BUSY_TIMEOUT)?;
        connection.pragma_update(None, "foreign_keys", "ON")?;
        enable_wal(&connection)?;
        // Guard the supported version and inspect columns under the same write
        // lock so concurrent migration cannot change the schema between them.
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 =
            transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            bail!(
                "database schema version {version} is newer than supported version {SCHEMA_VERSION}"
            );
        }
        transaction.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS work_items (
                id            INTEGER PRIMARY KEY AUTOINCREMENT,
                title         TEXT NOT NULL CHECK (length(trim(title)) > 0),
                description   TEXT,
                status        TEXT NOT NULL CHECK (
                    status IN ('pending', 'active', 'waiting', 'blocked', 'done', 'cancelled', 'deleted')
                ),
                created_at    TEXT NOT NULL,
                updated_at    TEXT NOT NULL,
                deleted_at    TEXT,
                purge_after   TEXT,
                CHECK (
                    (status = 'deleted' AND deleted_at IS NOT NULL AND purge_after IS NOT NULL)
                    OR
                    (status != 'deleted' AND deleted_at IS NULL AND purge_after IS NULL)
                )
            );

            CREATE TABLE IF NOT EXISTS history_entries (
                id            INTEGER PRIMARY KEY AUTOINCREMENT,
                work_item_id  INTEGER NOT NULL REFERENCES work_items(id) ON DELETE CASCADE,
                kind          TEXT NOT NULL,
                actor         TEXT NOT NULL CHECK (length(trim(actor)) > 0),
                note          TEXT,
                occurred_at   TEXT NOT NULL,
                changes_json  TEXT NOT NULL,
                session_id    TEXT CHECK (session_id IS NULL OR length(trim(session_id)) > 0)
            );

            CREATE TABLE IF NOT EXISTS work_dependencies (
                blocked_id    INTEGER NOT NULL REFERENCES work_items(id) ON DELETE CASCADE,
                blocker_id    INTEGER NOT NULL REFERENCES work_items(id) ON DELETE CASCADE,
                created_at    TEXT NOT NULL,
                PRIMARY KEY (blocked_id, blocker_id),
                CHECK (blocked_id != blocker_id)
            );

            CREATE INDEX IF NOT EXISTS idx_work_items_status_updated
                ON work_items(status, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_work_items_purge_after
                ON work_items(purge_after) WHERE status = 'deleted';
            CREATE INDEX IF NOT EXISTS idx_history_work_item
                ON history_entries(work_item_id, id);
            CREATE INDEX IF NOT EXISTS idx_work_dependencies_blocker
                ON work_dependencies(blocker_id, blocked_id);
            ",
        )?;

        // Legacy binaries reset user_version to 1. Inspect actual columns under
        // a write lock so repeated and concurrent opens never add them twice.
        let columns = {
            let mut statement = transaction.prepare("PRAGMA table_info(work_items)")?;
            statement
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (name, declaration) in [
            ("planned_date", "TEXT"),
            ("due_date", "TEXT"),
            ("workdir", "TEXT"),
            (
                "priority",
                "TEXT NOT NULL DEFAULT 'normal' CHECK (priority IN ('high', 'normal', 'low'))",
            ),
        ] {
            if !columns.iter().any(|column| column == name) {
                transaction.execute_batch(&format!(
                    "ALTER TABLE work_items ADD COLUMN {name} {declaration}"
                ))?;
            }
        }
        let history_columns = {
            let mut statement = transaction.prepare("PRAGMA table_info(history_entries)")?;
            statement
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        if !history_columns.iter().any(|column| column == "session_id") {
            transaction.execute_batch(
                "ALTER TABLE history_entries ADD COLUMN session_id TEXT
                 CHECK (session_id IS NULL OR length(trim(session_id)) > 0)",
            )?;
        }
        // Created after the migration: legacy ledgers gain the column above.
        transaction.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_history_session
                 ON history_entries(session_id) WHERE session_id IS NOT NULL",
        )?;
        transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        transaction.commit()?;

        let tracker = Self {
            connection,
            session_id: None,
        };
        tracker.purge_expired(Utc::now())?;
        Ok(tracker)
    }

    /// Attributes every History Entry this Tracker writes to an agent session.
    /// Blank values are treated as no session.
    pub fn with_session_id(mut self, session_id: Option<&str>) -> Self {
        self.session_id = session_id
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        self
    }

    #[cfg(test)]
    fn open_in_memory() -> Result<Self> {
        Self::open(Path::new(":memory:"))
    }

    pub fn create(
        &mut self,
        title: &str,
        description: Option<&str>,
        status: Status,
        actor: &str,
        note: Option<&str>,
    ) -> Result<WorkItem> {
        self.create_scheduled(title, description, status, actor, note, Schedule::default())
    }

    pub fn create_scheduled(
        &mut self,
        title: &str,
        description: Option<&str>,
        status: Status,
        actor: &str,
        note: Option<&str>,
        schedule: Schedule,
    ) -> Result<WorkItem> {
        self.create_item(
            NewWorkItem {
                title,
                description,
                status,
                schedule,
                workdir: None,
            },
            actor,
            note,
        )
    }

    pub fn create_item(
        &mut self,
        fields: NewWorkItem<'_>,
        actor: &str,
        note: Option<&str>,
    ) -> Result<WorkItem> {
        self.create_item_with_blockers(fields, &[], actor, note)
    }

    pub fn create_item_with_blockers(
        &mut self,
        fields: NewWorkItem<'_>,
        blockers: &[i64],
        actor: &str,
        note: Option<&str>,
    ) -> Result<WorkItem> {
        let NewWorkItem {
            title,
            description,
            status,
            schedule,
            workdir,
        } = fields;
        schedule.validate()?;
        validate_work_directory(workdir)?;
        let title = normalized_required(title, "title")?;
        let actor = normalized_required(actor, "actor")?;
        if status == Status::Deleted {
            bail!("a work item cannot be created with deleted status");
        }
        let blockers = normalize_blocker_ids(blockers);
        if !blockers.is_empty() && matches!(status, Status::Done | Status::Cancelled) {
            bail!("a {status} work item cannot be created with blockers");
        }
        let description = normalized_optional(description);
        let now = Utc::now();
        let timestamp = timestamp(now);
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut has_unresolved = false;
        for &blocker_id in &blockers {
            let blocker = get_item_from_transaction(&transaction, blocker_id)?
                .with_context(|| format!("work item {blocker_id} not found"))?;
            if blocker.status == Status::Deleted {
                bail!("work item {blocker_id} is deleted and cannot be used as a blocker");
            }
            if blocker.status != Status::Done {
                has_unresolved = true;
            }
        }
        let effective_status = if has_unresolved {
            Status::Blocked
        } else {
            status
        };
        transaction.execute(
            "INSERT INTO work_items
             (title, description, status, created_at, updated_at, deleted_at, purge_after, planned_date, due_date, priority, workdir)
             VALUES (?1, ?2, ?3, ?4, ?4, NULL, NULL, ?5, ?6, ?7, ?8)",
            params![title, description, effective_status.as_str(), timestamp,
                schedule.planned_date.map(|d| d.to_string()), schedule.due_date.map(|d| d.to_string()), schedule.priority.as_str(), workdir],
        )?;
        let id = transaction.last_insert_rowid();
        insert_history(
            &transaction,
            self.session_id.as_deref(),
            id,
            "created",
            actor.clone(),
            normalized_optional(note),
            now,
            &json!({"title": title, "description": description, "status": effective_status,
                "planned_date": schedule.planned_date, "due_date": schedule.due_date, "priority": schedule.priority,
                "workdir": workdir}),
        )?;
        if !blockers.is_empty() {
            for &blocker_id in &blockers {
                transaction.execute(
                    "INSERT INTO work_dependencies (blocked_id, blocker_id, created_at)
                     VALUES (?1, ?2, ?3)",
                    params![id, blocker_id, timestamp],
                )?;
            }
            insert_history(
                &transaction,
                self.session_id.as_deref(),
                id,
                "dependency_added",
                actor,
                None,
                now,
                &json!({"blocked_by_added": blockers}),
            )?;
        }
        transaction.commit()?;
        self.get(id)
    }

    pub fn get(&self, id: i64) -> Result<WorkItem> {
        get_item(&self.connection, id)?.with_context(|| format!("work item {id} not found"))
    }

    /// Reject incomplete output, including when a query returns no Work Items.
    /// Inspect the live schema rather than relying on its version or a column list.
    pub fn check_work_item_output_fields<'a>(
        &self,
        fields: impl IntoIterator<Item = &'a str>,
    ) -> Result<()> {
        let mut statement = self.connection.prepare("PRAGMA table_xinfo(work_items)")?;
        let columns = statement
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?;
        let fields: BTreeSet<_> = fields.into_iter().map(str::to_owned).collect();
        if columns != fields {
            let missing: Vec<_> = columns.difference(&fields).cloned().collect();
            let unknown: Vec<_> = fields.difference(&columns).cloned().collect();
            bail!(
                "Work Item output does not match SQLite work_items schema: missing columns {missing:?}; unknown fields {unknown:?}"
            );
        }
        Ok(())
    }

    pub fn list(
        &self,
        filter: ListFilter,
        include_deleted: bool,
        limit: usize,
    ) -> Result<Vec<WorkItem>> {
        self.list_in_directory(filter, WorkDirectoryFilter::All, include_deleted, limit)
    }

    pub fn list_in_directory(
        &self,
        filter: ListFilter,
        directory: WorkDirectoryFilter<'_>,
        include_deleted: bool,
        limit: usize,
    ) -> Result<Vec<WorkItem>> {
        let (workdir, unknown_only) = match directory {
            WorkDirectoryFilter::All => (None, false),
            WorkDirectoryFilter::Exact(path) => (Some(path), false),
            WorkDirectoryFilter::Unknown => (None, true),
        };
        let (status, actionable_only, ready_only) = match filter {
            ListFilter::Actionable => (None, true, false),
            ListFilter::Ready => (None, false, true),
            ListFilter::All => (None, false, false),
            ListFilter::Status(status) => (Some(status.as_str()), false, false),
        };
        let include_deleted = include_deleted || filter == ListFilter::Status(Status::Deleted);
        let mut statement = self.connection.prepare(&format!(
            "SELECT id, title, description, status, created_at, updated_at, deleted_at, purge_after, planned_date, due_date, priority, workdir
             FROM work_items
             WHERE (?1 IS NULL OR status = ?1)
               AND (NOT ?2 OR status IN {ACTIONABLE_STATUSES})
               AND (?3 OR status != 'deleted')
               AND (?5 IS NULL OR workdir = ?5)
               AND (NOT ?6 OR workdir IS NULL)
               AND (NOT ?7 OR (
                   status IN ('pending', 'active')
                   AND NOT EXISTS (
                       SELECT 1
                       FROM work_dependencies d
                       JOIN work_items b ON b.id = d.blocker_id
                       WHERE d.blocked_id = work_items.id
                         AND b.status != 'done'
                   )
               ))
             ORDER BY {STATUS_PRIORITY_ORDER}
             LIMIT ?4"
        ))?;
        let rows = statement.query_map(
            params![
                status,
                actionable_only,
                include_deleted,
                limit as i64,
                workdir,
                unknown_only,
                ready_only
            ],
            row_to_item,
        )?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn daily_view(&self, include_deleted: bool) -> Result<Vec<WorkItem>> {
        let (start, end) = local_day_bounds(Utc::now())?;
        let mut statement = self.connection.prepare(&format!(
            "SELECT id, title, description, status, created_at, updated_at, deleted_at, purge_after, planned_date, due_date, priority, workdir
             FROM work_items
             WHERE (updated_at >= ?1 AND updated_at < ?2
                    OR status IN {ACTIONABLE_STATUSES})
               AND (?3 OR status != 'deleted')
             ORDER BY {STATUS_PRIORITY_ORDER}"
        ))?;
        let rows = statement.query_map(
            params![timestamp(start), timestamp(end), include_deleted],
            row_to_item,
        )?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn todo_view(&self, window: TodoWindow, all: bool) -> Result<TodoView> {
        let mut statement = self.connection.prepare(&format!(
            "SELECT id, title, description, status, created_at, updated_at, deleted_at, purge_after,
                    planned_date, due_date, priority, workdir
             FROM work_items WHERE (status IN {ACTIONABLE_STATUSES}
                                   OR (?2 AND status IN ('done', 'cancelled')))
             AND (planned_date <= ?1 OR due_date <= ?1)"
        ))?;
        let items = statement
            .query_map(params![window.end.to_string(), all], row_to_item)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(TodoView::new(window, items, all))
    }

    pub fn update(
        &mut self,
        id: i64,
        title: Option<&str>,
        description: Option<Option<&str>>,
        actor: &str,
        note: Option<&str>,
    ) -> Result<WorkItem> {
        self.update_scheduled(
            id,
            title,
            description,
            actor,
            note,
            ScheduleUpdate::default(),
        )
    }

    pub fn update_scheduled(
        &mut self,
        id: i64,
        title: Option<&str>,
        description: Option<Option<&str>>,
        actor: &str,
        note: Option<&str>,
        schedule: ScheduleUpdate,
    ) -> Result<WorkItem> {
        self.update_item(
            id,
            WorkItemUpdate {
                title,
                description,
                schedule,
                workdir: None,
            },
            actor,
            note,
        )
    }

    pub fn update_item(
        &mut self,
        id: i64,
        fields: WorkItemUpdate<'_>,
        actor: &str,
        note: Option<&str>,
    ) -> Result<WorkItem> {
        let WorkItemUpdate {
            title,
            description,
            schedule,
            workdir,
        } = fields;
        let actor = normalized_required(actor, "actor")?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = get_item_from_transaction(&transaction, id)?
            .with_context(|| format!("work item {id} not found"))?;
        ensure_mutable(&current)?;

        let new_title = match title {
            Some(value) => normalized_required(value, "title")?,
            None => current.title.clone(),
        };
        let new_description = match description {
            Some(value) => normalized_optional(value),
            None => current.description.clone(),
        };

        let new_schedule = schedule.apply(current.schedule);
        new_schedule.validate()?;
        let new_workdir = workdir
            .map(|value| value.map(str::to_owned))
            .unwrap_or_else(|| current.workdir.clone());
        validate_work_directory(new_workdir.as_deref())?;
        let mut changes = Map::new();
        for (field, before, after) in [
            ("workdir", json!(current.workdir), json!(new_workdir)),
            (
                "planned_date",
                json!(current.schedule.planned_date),
                json!(new_schedule.planned_date),
            ),
            (
                "due_date",
                json!(current.schedule.due_date),
                json!(new_schedule.due_date),
            ),
            (
                "priority",
                json!(current.schedule.priority),
                json!(new_schedule.priority),
            ),
        ] {
            if before != after {
                changes.insert(field.into(), json!({"from": before, "to": after}));
            }
        }
        if new_title != current.title {
            changes.insert(
                "title".into(),
                json!({"from": current.title, "to": new_title}),
            );
        }
        if new_description != current.description {
            changes.insert(
                "description".into(),
                json!({"from": current.description, "to": new_description}),
            );
        }
        if changes.is_empty() {
            transaction.commit()?;
            return Ok(current);
        }

        let now = Utc::now();
        transaction.execute(
            "UPDATE work_items
             SET title = ?1, description = ?2, updated_at = ?3,
                 planned_date = ?5, due_date = ?6, priority = ?7, workdir = ?8
             WHERE id = ?4",
            params![
                new_title,
                new_description,
                timestamp(now),
                id,
                new_schedule.planned_date.map(|d| d.to_string()),
                new_schedule.due_date.map(|d| d.to_string()),
                new_schedule.priority.as_str(),
                new_workdir
            ],
        )?;
        insert_history(
            &transaction,
            self.session_id.as_deref(),
            id,
            "updated",
            actor,
            normalized_optional(note),
            now,
            &Value::Object(changes),
        )?;
        transaction.commit()?;
        self.get(id)
    }

    pub fn set_status(
        &mut self,
        id: i64,
        status: Status,
        actor: &str,
        note: Option<&str>,
    ) -> Result<WorkItem> {
        Ok(self.set_status_with_effects(id, status, actor, note)?.item)
    }

    pub fn set_status_with_effects(
        &mut self,
        id: i64,
        status: Status,
        actor: &str,
        note: Option<&str>,
    ) -> Result<StatusTransition> {
        let actor = normalized_required(actor, "actor")?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = get_item_from_transaction(&transaction, id)?
            .with_context(|| format!("work item {id} not found"))?;
        if current.status == status {
            transaction.commit()?;
            return Ok(StatusTransition {
                item: current,
                unblocked: Vec::new(),
                still_blocked: Vec::new(),
            });
        }
        ensure_mutable(&current)?;

        let now = Utc::now();
        let now_text = timestamp(now);
        let (deleted_at, purge_after, kind) = if status == Status::Deleted {
            let purge_after = now + Duration::days(RETENTION_DAYS);
            (
                Some(now_text.clone()),
                Some(timestamp(purge_after)),
                "deleted",
            )
        } else {
            (None, None, "status_changed")
        };
        transaction.execute(
            "UPDATE work_items
             SET status = ?1, updated_at = ?2, deleted_at = ?3, purge_after = ?4
             WHERE id = ?5",
            params![status.as_str(), now_text, deleted_at, purge_after, id],
        )?;
        insert_history(
            &transaction,
            self.session_id.as_deref(),
            id,
            kind,
            actor.clone(),
            normalized_optional(note),
            now,
            &json!({"status": {"from": current.status, "to": status}}),
        )?;

        let mut unblocked_ids = Vec::new();
        let mut still_blocked = Vec::new();
        if status == Status::Done {
            let mut statement = transaction.prepare(
                "SELECT w.id
                 FROM work_dependencies d
                 JOIN work_items w ON w.id = d.blocked_id
                 WHERE d.blocker_id = ?1
                   AND w.status = 'blocked'
                   AND NOT EXISTS (
                       SELECT 1
                       FROM work_dependencies d2
                       JOIN work_items b ON b.id = d2.blocker_id
                       WHERE d2.blocked_id = w.id
                         AND b.status != 'done'
                   )
                 ORDER BY w.id ASC",
            )?;
            unblocked_ids = statement
                .query_map(params![id], |row| row.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for &dependent_id in &unblocked_ids {
                transaction.execute(
                    "UPDATE work_items SET status = 'pending', updated_at = ?1 WHERE id = ?2",
                    params![now_text, dependent_id],
                )?;
                insert_history(
                    &transaction,
                    self.session_id.as_deref(),
                    dependent_id,
                    "unblocked",
                    actor.clone(),
                    Some(format!("Unblocked: blocker #{id} done")),
                    now,
                    &json!({
                        "status": {"from": Status::Blocked, "to": Status::Pending},
                        "reason": "dependencies_resolved",
                        "resolved_by": id,
                    }),
                )?;
            }
        } else if matches!(status, Status::Cancelled | Status::Deleted) {
            still_blocked = load_actionable_dependents(&transaction, id)?;
        }

        let item = get_item_from_transaction(&transaction, id)?
            .with_context(|| format!("work item {id} not found"))?;
        let mut unblocked = Vec::with_capacity(unblocked_ids.len());
        for dependent_id in unblocked_ids {
            if let Some(dependent) = get_item_from_transaction(&transaction, dependent_id)? {
                unblocked.push(dependent);
            }
        }
        transaction.commit()?;
        Ok(StatusTransition {
            item,
            unblocked,
            still_blocked,
        })
    }

    pub fn add_dependencies(
        &mut self,
        id: i64,
        blockers: &[i64],
        actor: &str,
        note: Option<&str>,
    ) -> Result<DependencyMutation> {
        let blockers = normalize_blocker_ids(blockers);
        if blockers.is_empty() {
            bail!("at least one blocker ID is required");
        }
        let actor = normalized_required(actor, "actor")?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = get_item_from_transaction(&transaction, id)?
            .with_context(|| format!("work item {id} not found"))?;
        ensure_mutable(&current)?;
        if matches!(current.status, Status::Done | Status::Cancelled) {
            bail!(
                "work item {id} is {} and cannot be blocked by dependencies",
                current.status
            );
        }

        let mut existing = existing_blocker_ids(&transaction, id)?;
        let mut new_blockers = Vec::new();
        let mut has_new_unresolved = false;
        for &blocker_id in &blockers {
            if blocker_id == id {
                bail!("work item {id} cannot depend on itself");
            }
            let blocker = get_item_from_transaction(&transaction, blocker_id)?
                .with_context(|| format!("work item {blocker_id} not found"))?;
            if blocker.status == Status::Deleted {
                bail!("work item {blocker_id} is deleted and cannot be used as a blocker");
            }
            if existing.insert(blocker_id) {
                new_blockers.push(blocker_id);
                if blocker.status != Status::Done {
                    has_new_unresolved = true;
                }
            }
        }

        if new_blockers.is_empty() {
            let dependencies = load_dependencies(&transaction, id, &current)?;
            transaction.commit()?;
            return Ok(DependencyMutation {
                item: current,
                dependencies,
                changed_blockers: Vec::new(),
                status_changed: None,
            });
        }

        for &blocker_id in &new_blockers {
            if has_dependency_path(&transaction, blocker_id, id)? {
                bail!("dependency cycle: work item {id} already blocks {blocker_id}");
            }
        }

        let now = Utc::now();
        let now_text = timestamp(now);
        for &blocker_id in &new_blockers {
            transaction.execute(
                "INSERT INTO work_dependencies (blocked_id, blocker_id, created_at)
                 VALUES (?1, ?2, ?3)",
                params![id, blocker_id, now_text],
            )?;
        }

        let status_changed = if has_new_unresolved && current.status != Status::Blocked {
            transaction.execute(
                "UPDATE work_items SET status = 'blocked', updated_at = ?1 WHERE id = ?2",
                params![now_text, id],
            )?;
            Some((current.status, Status::Blocked))
        } else {
            transaction.execute(
                "UPDATE work_items SET updated_at = ?1 WHERE id = ?2",
                params![now_text, id],
            )?;
            None
        };

        let mut changes = Map::new();
        changes.insert("blocked_by_added".into(), json!(new_blockers));
        if let Some((from, to)) = status_changed {
            changes.insert("status".into(), json!({"from": from, "to": to}));
        }
        insert_history(
            &transaction,
            self.session_id.as_deref(),
            id,
            "dependency_added",
            actor,
            normalized_optional(note),
            now,
            &Value::Object(changes),
        )?;

        let item = get_item_from_transaction(&transaction, id)?
            .with_context(|| format!("work item {id} not found"))?;
        let dependencies = load_dependencies(&transaction, id, &item)?;
        transaction.commit()?;
        Ok(DependencyMutation {
            item,
            dependencies,
            changed_blockers: new_blockers,
            status_changed,
        })
    }

    pub fn remove_dependencies(
        &mut self,
        id: i64,
        blockers: &[i64],
        actor: &str,
        note: Option<&str>,
    ) -> Result<DependencyMutation> {
        let blockers = normalize_blocker_ids(blockers);
        if blockers.is_empty() {
            bail!("at least one blocker ID is required");
        }
        let actor = normalized_required(actor, "actor")?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = get_item_from_transaction(&transaction, id)?
            .with_context(|| format!("work item {id} not found"))?;
        ensure_mutable(&current)?;

        let existing = existing_blocker_ids(&transaction, id)?;
        let removed_blockers: Vec<i64> = blockers
            .into_iter()
            .filter(|blocker_id| existing.contains(blocker_id))
            .collect();
        if removed_blockers.is_empty() {
            let dependencies = load_dependencies(&transaction, id, &current)?;
            transaction.commit()?;
            return Ok(DependencyMutation {
                item: current,
                dependencies,
                changed_blockers: Vec::new(),
                status_changed: None,
            });
        }

        let unresolved_before = count_unresolved_blockers(&transaction, id)?;
        for &blocker_id in &removed_blockers {
            transaction.execute(
                "DELETE FROM work_dependencies WHERE blocked_id = ?1 AND blocker_id = ?2",
                params![id, blocker_id],
            )?;
        }
        let unresolved_after = count_unresolved_blockers(&transaction, id)?;

        let now = Utc::now();
        let now_text = timestamp(now);
        insert_history(
            &transaction,
            self.session_id.as_deref(),
            id,
            "dependency_removed",
            actor.clone(),
            normalized_optional(note),
            now,
            &json!({"blocked_by_removed": removed_blockers}),
        )?;

        let status_changed = if current.status == Status::Blocked
            && unresolved_before > 0
            && unresolved_after == 0
        {
            transaction.execute(
                "UPDATE work_items SET status = 'pending', updated_at = ?1 WHERE id = ?2",
                params![now_text, id],
            )?;
            let unblock_note = format_removed_unblock_note(&removed_blockers);
            insert_history(
                &transaction,
                self.session_id.as_deref(),
                id,
                "unblocked",
                actor,
                Some(unblock_note),
                now,
                &json!({
                    "status": {"from": Status::Blocked, "to": Status::Pending},
                    "reason": "dependencies_resolved",
                    "removed_blockers": removed_blockers,
                }),
            )?;
            Some((Status::Blocked, Status::Pending))
        } else {
            transaction.execute(
                "UPDATE work_items SET updated_at = ?1 WHERE id = ?2",
                params![now_text, id],
            )?;
            None
        };

        let item = get_item_from_transaction(&transaction, id)?
            .with_context(|| format!("work item {id} not found"))?;
        let dependencies = load_dependencies(&transaction, id, &item)?;
        transaction.commit()?;
        Ok(DependencyMutation {
            item,
            dependencies,
            changed_blockers: removed_blockers,
            status_changed,
        })
    }

    pub fn dependencies(&self, id: i64) -> Result<WorkDependencies> {
        let item = self.get(id)?;
        load_dependencies(&self.connection, id, &item)
    }

    pub fn add_note(&mut self, id: i64, message: &str, actor: &str) -> Result<HistoryEntry> {
        let actor = normalized_required(actor, "actor")?;
        let message = normalized_required(message, "message")?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = get_item_from_transaction(&transaction, id)?
            .with_context(|| format!("work item {id} not found"))?;
        ensure_mutable(&current)?;
        let now = Utc::now();
        insert_history(
            &transaction,
            self.session_id.as_deref(),
            id,
            "noted",
            actor,
            Some(message),
            now,
            &json!({}),
        )?;
        transaction.execute(
            "UPDATE work_items SET updated_at = ?1 WHERE id = ?2",
            params![timestamp(now), id],
        )?;
        let history_id = transaction.last_insert_rowid();
        transaction.commit()?;
        self.history(id)?
            .into_iter()
            .find(|entry| entry.id == history_id)
            .context("new history entry not found")
    }

    pub fn history(&self, id: i64) -> Result<Vec<HistoryEntry>> {
        self.get(id)?;
        let mut statement = self.connection.prepare(
            "SELECT id, work_item_id, kind, actor, note, occurred_at, changes_json, session_id
             FROM history_entries
             WHERE work_item_id = ?1
             ORDER BY id",
        )?;
        let rows = statement.query_map(params![id], row_to_history)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Work Items whose title, description, or any note contains every term,
    /// case-insensitively. A plain scan is fast at this ledger's size and,
    /// unlike FTS5 word tokens, matches Korean words with attached particles.
    pub fn search(
        &self,
        terms: &[&str],
        include_deleted: bool,
        limit: usize,
    ) -> Result<Vec<SearchHit>> {
        if terms.is_empty() {
            bail!("search query must contain at least one term");
        }
        let patterns: Vec<String> = terms.iter().map(|term| like_pattern(term)).collect();
        let conditions: Vec<String> = (0..patterns.len())
            .map(|index| {
                let p = index + 3;
                format!(
                    "(title LIKE ?{p} ESCAPE '\\' OR description LIKE ?{p} ESCAPE '\\'
                      OR EXISTS (SELECT 1 FROM history_entries h
                                 WHERE h.work_item_id = work_items.id
                                   AND h.note LIKE ?{p} ESCAPE '\\'))"
                )
            })
            .collect();
        let mut statement = self.connection.prepare(&format!(
            "SELECT id, title, description, status, created_at, updated_at, deleted_at, purge_after, planned_date, due_date, priority, workdir
             FROM work_items
             WHERE (?1 OR status != 'deleted') AND {}
             ORDER BY {STATUS_PRIORITY_ORDER}
             LIMIT ?2",
            conditions.join(" AND ")
        ))?;
        let mut values: Vec<&dyn rusqlite::ToSql> = vec![&include_deleted];
        let limit = limit as i64;
        values.push(&limit);
        values.extend(
            patterns
                .iter()
                .map(|pattern| pattern as &dyn rusqlite::ToSql),
        );
        let items = statement
            .query_map(values.as_slice(), row_to_item)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        items
            .into_iter()
            .map(|item| {
                let (matched_in, text) = self.first_match(&item, terms[0], &patterns[0])?;
                Ok(SearchHit {
                    snippet: snippet(&text, terms[0]),
                    matched_in,
                    item,
                })
            })
            .collect()
    }

    fn first_match(
        &self,
        item: &WorkItem,
        term: &str,
        pattern: &str,
    ) -> Result<(&'static str, String)> {
        if contains_folded(&item.title, term) {
            return Ok(("title", item.title.clone()));
        }
        if let Some(description) = item
            .description
            .as_deref()
            .filter(|d| contains_folded(d, term))
        {
            return Ok(("description", description.to_owned()));
        }
        let note: Option<String> = self
            .connection
            .query_row(
                "SELECT note FROM history_entries
                 WHERE work_item_id = ?1 AND note LIKE ?2 ESCAPE '\\'
                 ORDER BY id DESC LIMIT 1",
                params![item.id, pattern],
                |row| row.get(0),
            )
            .optional()?;
        // The first term may match only through LIKE's ASCII folding; fall back to the title.
        Ok(note.map_or_else(|| ("title", item.title.clone()), |note| ("note", note)))
    }

    /// The newest note on a Work Item, the usual answer to "where did this stop?".
    pub fn latest_note(&self, id: i64) -> Result<Option<String>> {
        self.connection
            .query_row(
                "SELECT note FROM history_entries
                 WHERE work_item_id = ?1 AND note IS NOT NULL AND note != ''
                 ORDER BY id DESC
                 LIMIT 1",
                params![id],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    /// Whether any History Entry, on any Work Item, was written by this agent session.
    pub fn session_has_history(&self, session_id: &str) -> Result<bool> {
        self.connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM history_entries WHERE session_id = ?1)",
                params![session_id],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }

    pub fn purge_expired(&self, now: DateTime<Utc>) -> Result<usize> {
        self.connection
            .execute(
                "DELETE FROM work_items
                 WHERE status = 'deleted' AND purge_after <= ?1",
                params![timestamp(now)],
            )
            .map_err(Into::into)
    }
}

fn normalize_blocker_ids(blockers: &[i64]) -> Vec<i64> {
    blockers
        .iter()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn existing_blocker_ids(transaction: &Transaction<'_>, id: i64) -> Result<BTreeSet<i64>> {
    let mut statement =
        transaction.prepare("SELECT blocker_id FROM work_dependencies WHERE blocked_id = ?1")?;
    let rows = statement.query_map(params![id], |row| row.get::<_, i64>(0))?;
    rows.collect::<rusqlite::Result<BTreeSet<_>>>()
        .map_err(Into::into)
}

fn count_unresolved_blockers(transaction: &Transaction<'_>, id: i64) -> Result<usize> {
    let count: i64 = transaction.query_row(
        "SELECT count(*)
         FROM work_dependencies d
         JOIN work_items b ON b.id = d.blocker_id
         WHERE d.blocked_id = ?1
           AND b.status != 'done'",
        params![id],
        |row| row.get(0),
    )?;
    Ok(count as usize)
}

fn has_dependency_path(
    transaction: &Transaction<'_>,
    start_blocked: i64,
    target_blocker: i64,
) -> Result<bool> {
    let exists: bool = transaction.query_row(
        "WITH RECURSIVE chain(node_id) AS (
             SELECT ?1
             UNION
             SELECT d.blocker_id
             FROM work_dependencies d
             JOIN chain c ON d.blocked_id = c.node_id
         )
         SELECT EXISTS(SELECT 1 FROM chain WHERE node_id = ?2)",
        params![start_blocked, target_blocker],
        |row| row.get(0),
    )?;
    Ok(exists)
}

fn load_actionable_dependents(
    transaction: &Transaction<'_>,
    blocker_id: i64,
) -> Result<Vec<DependencyRef>> {
    load_dependency_refs(
        transaction,
        &format!(
            "SELECT w.id, w.status, w.title
             FROM work_dependencies d
             JOIN work_items w ON w.id = d.blocked_id
             WHERE d.blocker_id = ?1
               AND w.status IN {ACTIONABLE_STATUSES}
             ORDER BY w.id ASC"
        ),
        blocker_id,
    )
}

fn load_dependencies(
    connection: &Connection,
    id: i64,
    item: &WorkItem,
) -> Result<WorkDependencies> {
    let blocked_by = load_dependency_refs(
        connection,
        "SELECT w.id, w.status, w.title
         FROM work_dependencies d
         JOIN work_items w ON w.id = d.blocker_id
         WHERE d.blocked_id = ?1
         ORDER BY w.id ASC",
        id,
    )?;
    let blocks = load_dependency_refs(
        connection,
        "SELECT w.id, w.status, w.title
         FROM work_dependencies d
         JOIN work_items w ON w.id = d.blocked_id
         WHERE d.blocker_id = ?1
         ORDER BY w.id ASC",
        id,
    )?;
    let unresolved_blockers = blocked_by
        .iter()
        .filter(|dep| dep.status != Status::Done)
        .count();
    let ready = matches!(item.status, Status::Pending | Status::Active) && unresolved_blockers == 0;
    Ok(WorkDependencies {
        work_item_id: id,
        status: item.status,
        ready,
        unresolved_blockers,
        blocked_by,
        blocks,
    })
}

fn load_dependency_refs(connection: &Connection, sql: &str, id: i64) -> Result<Vec<DependencyRef>> {
    let mut statement = connection.prepare(sql)?;
    let rows = statement.query_map(params![id], row_to_dependency_ref)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

fn row_to_dependency_ref(row: &Row<'_>) -> rusqlite::Result<DependencyRef> {
    let status: String = row.get(1)?;
    Ok(DependencyRef {
        id: row.get(0)?,
        status: Status::from_str(&status).map_err(|error| {
            conversion_error(
                1,
                std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string()),
            )
        })?,
        title: row.get(2)?,
    })
}

fn format_removed_unblock_note(removed_blockers: &[i64]) -> String {
    let ids: Vec<String> = removed_blockers
        .iter()
        .map(|blocker| format!("#{blocker}"))
        .collect();
    if ids.len() == 1 {
        format!("Unblocked: removed blocker {}", ids[0])
    } else {
        format!("Unblocked: removed blockers {}", ids.join(", "))
    }
}

fn enable_wal(connection: &Connection) -> Result<()> {
    let started = Instant::now();
    loop {
        let remaining = BUSY_TIMEOUT.saturating_sub(started.elapsed());
        connection.busy_timeout(remaining)?;
        match connection.pragma_update(None, "journal_mode", "WAL") {
            Ok(()) => {
                connection.busy_timeout(BUSY_TIMEOUT)?;
                return Ok(());
            }
            Err(rusqlite::Error::SqliteFailure(error, _))
                if error.code == rusqlite::ErrorCode::DatabaseBusy
                    && started.elapsed() < BUSY_TIMEOUT =>
            {
                // SQLite can bypass its busy handler to avoid a deadlock while
                // enabling WAL. Retry the statement after it releases its lock.
                // https://www.sqlite.org/c3ref/busy_handler.html
                std::thread::sleep(
                    StdDuration::from_millis(10)
                        .min(BUSY_TIMEOUT.saturating_sub(started.elapsed())),
                );
            }
            Err(error) => return Err(error).context("failed to enable SQLite WAL"),
        }
    }
}

fn ensure_mutable(item: &WorkItem) -> Result<()> {
    if item.status == Status::Deleted {
        bail!(
            "work item {} is deleted and cannot be modified during retention",
            item.id
        );
    }
    Ok(())
}

fn validate_work_directory(workdir: Option<&str>) -> Result<()> {
    if let Some(path) = workdir
        && (path.is_empty() || !Path::new(path).is_absolute())
    {
        bail!("work directory must be a nonempty absolute path");
    }
    Ok(())
}

fn normalized_required(value: &str, field: &str) -> Result<String> {
    let value = value.trim();
    if value.is_empty() {
        bail!("{field} cannot be empty");
    }
    Ok(value.to_owned())
}

fn normalized_optional(value: Option<&str>) -> Option<String> {
    value.and_then(|value| {
        let value = value.trim();
        (!value.is_empty()).then(|| value.to_owned())
    })
}

fn timestamp(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn local_day_bounds(now: DateTime<Utc>) -> Result<(DateTime<Utc>, DateTime<Utc>)> {
    let local_date = now.with_timezone(&Local).date_naive();
    let start_naive = local_date.and_time(NaiveTime::MIN);
    let end_naive = local_date
        .succ_opt()
        .context("failed to determine next local day")?
        .and_time(NaiveTime::MIN);
    let start = local_datetime(start_naive)?;
    let end = local_datetime(end_naive)?;
    Ok((start.with_timezone(&Utc), end.with_timezone(&Utc)))
}

fn local_datetime(value: chrono::NaiveDateTime) -> Result<DateTime<Local>> {
    match Local.from_local_datetime(&value) {
        LocalResult::Single(value) | LocalResult::Ambiguous(value, _) => Ok(value),
        LocalResult::None => bail!("local time {value} does not exist"),
    }
}

#[allow(clippy::too_many_arguments)]
fn insert_history(
    transaction: &Transaction<'_>,
    session_id: Option<&str>,
    work_item_id: i64,
    kind: &str,
    actor: String,
    note: Option<String>,
    occurred_at: DateTime<Utc>,
    changes: &Value,
) -> Result<()> {
    transaction.execute(
        "INSERT INTO history_entries
         (work_item_id, kind, actor, note, occurred_at, changes_json, session_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            work_item_id,
            kind,
            actor,
            note,
            timestamp(occurred_at),
            serde_json::to_string(changes)?,
            session_id
        ],
    )?;
    Ok(())
}

fn get_item(connection: &Connection, id: i64) -> Result<Option<WorkItem>> {
    connection
        .query_row(
            "SELECT id, title, description, status, created_at, updated_at, deleted_at, purge_after, planned_date, due_date, priority, workdir
             FROM work_items WHERE id = ?1",
            params![id],
            row_to_item,
        )
        .optional()
        .map_err(Into::into)
}

fn get_item_from_transaction(transaction: &Transaction<'_>, id: i64) -> Result<Option<WorkItem>> {
    transaction
        .query_row(
            "SELECT id, title, description, status, created_at, updated_at, deleted_at, purge_after, planned_date, due_date, priority, workdir
             FROM work_items WHERE id = ?1",
            params![id],
            row_to_item,
        )
        .optional()
        .map_err(Into::into)
}

/// One search result: the item, where the first term matched, and text around it.
#[derive(Debug)]
pub struct SearchHit {
    pub item: WorkItem,
    pub matched_in: &'static str,
    pub snippet: String,
}

fn like_pattern(term: &str) -> String {
    let escaped = term
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

fn find_folded(text: &[char], term: &[char]) -> Option<usize> {
    let fold = |c: &char| c.to_lowercase().collect::<String>();
    (0..=text.len().checked_sub(term.len())?).find(|&start| {
        text[start..start + term.len()]
            .iter()
            .map(fold)
            .eq(term.iter().map(fold))
    })
}

fn contains_folded(text: &str, term: &str) -> bool {
    let text: Vec<char> = text.chars().collect();
    let term: Vec<char> = term.chars().collect();
    find_folded(&text, &term).is_some()
}

const SNIPPET_CONTEXT: usize = 60;

/// One line of up to about 120 characters centred on the first match.
fn snippet(text: &str, term: &str) -> String {
    let text: Vec<char> = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .collect();
    let term: Vec<char> = term.chars().collect();
    let at = find_folded(&text, &term).unwrap_or(0);
    let start = at.saturating_sub(SNIPPET_CONTEXT);
    let end = (at + term.len() + SNIPPET_CONTEXT).min(text.len());
    let mut result = String::new();
    if start > 0 {
        result.push_str("...");
    }
    result.extend(&text[start..end]);
    if end < text.len() {
        result.push_str("...");
    }
    result
}

fn row_to_item(row: &Row<'_>) -> rusqlite::Result<WorkItem> {
    let status: String = row.get(3)?;
    Ok(WorkItem {
        id: row.get(0)?,
        title: row.get(1)?,
        description: row.get(2)?,
        workdir: row.get(11)?,
        status: Status::from_str(&status).map_err(|error| {
            conversion_error(
                3,
                std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string()),
            )
        })?,
        created_at: datetime_column(row, 4)?,
        updated_at: datetime_column(row, 5)?,
        deleted_at: optional_datetime_column(row, 6)?,
        purge_after: optional_datetime_column(row, 7)?,
        schedule: Schedule {
            planned_date: date_column(row, 8)?,
            due_date: date_column(row, 9)?,
            priority: Priority::from_str(&row.get::<_, String>(10)?).map_err(|error| {
                conversion_error(
                    10,
                    std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string()),
                )
            })?,
        },
    })
}

fn date_column(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<chrono::NaiveDate>> {
    let value: Option<String> = row.get(index)?;
    value
        .map(|value| {
            parse_date(&value).map_err(|error| {
                conversion_error(
                    index,
                    std::io::Error::new(std::io::ErrorKind::InvalidData, error),
                )
            })
        })
        .transpose()
}

fn row_to_history(row: &Row<'_>) -> rusqlite::Result<HistoryEntry> {
    let changes_json: String = row.get(6)?;
    Ok(HistoryEntry {
        id: row.get(0)?,
        work_item_id: row.get(1)?,
        kind: row.get(2)?,
        actor: row.get(3)?,
        session_id: row.get(7)?,
        note: row.get(4)?,
        occurred_at: datetime_column(row, 5)?,
        changes: serde_json::from_str(&changes_json).map_err(|error| conversion_error(6, error))?,
    })
}

fn datetime_column(row: &Row<'_>, index: usize) -> rusqlite::Result<DateTime<Utc>> {
    let value: String = row.get(index)?;
    DateTime::parse_from_rfc3339(&value)
        .map(|value| value.with_timezone(&Utc))
        .map_err(|error| conversion_error(index, error))
}

fn optional_datetime_column(
    row: &Row<'_>,
    index: usize,
) -> rusqlite::Result<Option<DateTime<Utc>>> {
    let value: Option<String> = row.get(index)?;
    value
        .map(|value| {
            DateTime::parse_from_rfc3339(&value)
                .map(|value| value.with_timezone(&Utc))
                .map_err(|error| conversion_error(index, error))
        })
        .transpose()
}

fn conversion_error(
    index: usize,
    error: impl std::error::Error + Send + Sync + 'static,
) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(index, Type::Text, Box::new(error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_records_history_and_keeps_deleted_item() -> Result<()> {
        let mut tracker = Tracker::open_in_memory()?;
        let item = tracker.create(
            "Watch CI",
            Some("Wait for the queued suite"),
            Status::Pending,
            "agent-a",
            None,
        )?;
        tracker.set_status(item.id, Status::Waiting, "agent-a", Some("CI queued"))?;
        let deleted = tracker.set_status(item.id, Status::Deleted, "human", Some("obsolete"))?;

        assert_eq!(deleted.status, Status::Deleted);
        assert_eq!(tracker.history(item.id)?.len(), 3);
        assert!(deleted.purge_after.is_some());
        assert!(tracker.list(ListFilter::All, false, 100)?.is_empty());
        assert_eq!(tracker.list(ListFilter::All, true, 100)?.len(), 1);
        Ok(())
    }

    #[test]
    fn repeated_status_is_idempotent() -> Result<()> {
        let mut tracker = Tracker::open_in_memory()?;
        let item = tracker.create("Compile", None, Status::Active, "agent-a", None)?;
        tracker.set_status(item.id, Status::Active, "agent-b", None)?;
        assert_eq!(tracker.history(item.id)?.len(), 1);
        Ok(())
    }

    #[test]
    fn purging_removes_item_and_history_after_retention() -> Result<()> {
        let mut tracker = Tracker::open_in_memory()?;
        let item = tracker.create("Old work", None, Status::Pending, "human", None)?;
        let deleted = tracker.set_status(item.id, Status::Deleted, "human", None)?;
        let purge_time = deleted.purge_after.context("missing purge time")? + Duration::seconds(1);

        assert_eq!(tracker.purge_expired(purge_time - Duration::days(1))?, 0);
        assert_eq!(tracker.purge_expired(purge_time)?, 1);
        assert!(tracker.get(item.id).is_err());
        Ok(())
    }

    #[test]
    fn update_records_only_real_changes() -> Result<()> {
        let mut tracker = Tracker::open_in_memory()?;
        let item = tracker.create("Original", None, Status::Pending, "human", None)?;
        tracker.update(
            item.id,
            Some("Changed"),
            Some(Some("details")),
            "agent-a",
            Some("clarified"),
        )?;
        tracker.update(
            item.id,
            Some("Changed"),
            Some(Some("details")),
            "agent-b",
            None,
        )?;

        let history = tracker.history(item.id)?;
        assert_eq!(history.len(), 2);
        assert_eq!(history[1].actor, "agent-a");
        assert_eq!(history[1].note.as_deref(), Some("clarified"));
        Ok(())
    }

    #[test]
    fn note_preserves_context_without_changing_status() -> Result<()> {
        let mut tracker = Tracker::open_in_memory()?;
        let item = tracker.create("Wait for CI", None, Status::Waiting, "agent-a", None)?;
        tracker.add_note(item.id, "Queue position 12", "agent-b")?;

        let current = tracker.get(item.id)?;
        let history = tracker.history(item.id)?;
        assert_eq!(current.status, Status::Waiting);
        assert_eq!(history.len(), 2);
        assert_eq!(history[1].kind, "noted");
        assert_eq!(history[1].note.as_deref(), Some("Queue position 12"));
        Ok(())
    }

    #[test]
    fn daily_view_includes_stale_actionable_and_excludes_stale_done() -> Result<()> {
        let mut tracker = Tracker::open_in_memory()?;
        let actionable = tracker.create("Still blocked", None, Status::Blocked, "agent", None)?;
        let done = tracker.create("Old result", None, Status::Done, "agent", None)?;
        let old = "2020-01-01T00:00:00.000Z";
        tracker.connection.execute(
            "UPDATE work_items SET updated_at = ?1 WHERE id IN (?2, ?3)",
            params![old, actionable.id, done.id],
        )?;

        let items = tracker.daily_view(false)?;
        assert!(items.iter().any(|item| item.id == actionable.id));
        assert!(!items.iter().any(|item| item.id == done.id));
        Ok(())
    }

    #[test]
    fn list_shows_actionable_items_by_default_and_everything_with_all() -> Result<()> {
        let mut tracker = Tracker::open_in_memory()?;
        for status in [
            Status::Pending,
            Status::Active,
            Status::Waiting,
            Status::Blocked,
            Status::Done,
            Status::Cancelled,
        ] {
            tracker.create(&format!("{status} work"), None, status, "agent", None)?;
        }
        let removed = tracker.create("Removed work", None, Status::Pending, "agent", None)?;
        tracker.set_status(removed.id, Status::Deleted, "agent", None)?;

        let actionable = tracker.list(ListFilter::Actionable, false, 100)?;
        assert_eq!(actionable.len(), 4);
        assert!(actionable.iter().all(|item| item.status.is_actionable()));

        assert_eq!(tracker.list(ListFilter::All, false, 100)?.len(), 6);
        assert_eq!(tracker.list(ListFilter::All, true, 100)?.len(), 7);

        let done = tracker.list(ListFilter::Status(Status::Done), false, 100)?;
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].status, Status::Done);

        let deleted = tracker.list(ListFilter::Status(Status::Deleted), false, 100)?;
        assert_eq!(deleted.len(), 1);
        assert_eq!(deleted[0].id, removed.id);
        Ok(())
    }

    #[test]
    fn list_orders_by_status_priority_then_recency() -> Result<()> {
        let mut tracker = Tracker::open_in_memory()?;
        let done = tracker.create("Finished", None, Status::Done, "agent", None)?;
        let older_pending =
            tracker.create("Older pending", None, Status::Pending, "agent", None)?;
        let newer_pending =
            tracker.create("Newer pending", None, Status::Pending, "agent", None)?;
        let waiting = tracker.create("Waiting", None, Status::Waiting, "agent", None)?;
        let active = tracker.create("Active", None, Status::Active, "agent", None)?;
        let blocked = tracker.create("Blocked", None, Status::Blocked, "agent", None)?;
        let cancelled = tracker.create("Abandoned", None, Status::Cancelled, "agent", None)?;
        for (item, day) in [
            (&blocked, 1),
            (&active, 2),
            (&waiting, 3),
            (&older_pending, 4),
            (&newer_pending, 5),
            (&cancelled, 7),
            (&done, 8),
        ] {
            tracker.connection.execute(
                "UPDATE work_items SET updated_at = ?1 WHERE id = ?2",
                params![format!("2026-01-0{day}T00:00:00.000Z"), item.id],
            )?;
        }

        let ids = |items: Vec<WorkItem>| items.into_iter().map(|item| item.id).collect::<Vec<_>>();
        assert_eq!(
            ids(tracker.list(ListFilter::All, false, 100)?),
            vec![
                blocked.id,
                active.id,
                waiting.id,
                newer_pending.id,
                older_pending.id,
                done.id,
                cancelled.id
            ]
        );
        assert_eq!(
            ids(tracker.list(ListFilter::Actionable, false, 100)?),
            vec![
                blocked.id,
                active.id,
                waiting.id,
                newer_pending.id,
                older_pending.id
            ]
        );
        Ok(())
    }

    #[test]
    fn concurrent_connections_do_not_lose_creations() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("tracker.db");
        Tracker::open(&path)?;

        let handles = (0..16)
            .map(|index| {
                let path = path.clone();
                std::thread::spawn(move || -> Result<()> {
                    let mut tracker = Tracker::open(&path)?;
                    tracker.create(
                        &format!("Parallel work {index}"),
                        None,
                        Status::Pending,
                        &format!("agent-{index}"),
                        None,
                    )?;
                    Ok(())
                })
            })
            .collect::<Vec<_>>();
        for handle in handles {
            handle.join().expect("writer thread panicked")?;
        }

        let tracker = Tracker::open(&path)?;
        assert_eq!(tracker.list(ListFilter::All, false, 100)?.len(), 16);
        Ok(())
    }

    #[test]
    fn deleting_twice_is_idempotent() -> Result<()> {
        let mut tracker = Tracker::open_in_memory()?;
        let item = tracker.create("Disposable", None, Status::Pending, "agent", None)?;
        tracker.set_status(item.id, Status::Deleted, "agent", None)?;
        tracker.set_status(item.id, Status::Deleted, "agent", None)?;
        assert_eq!(tracker.history(item.id)?.len(), 2);
        Ok(())
    }
}
