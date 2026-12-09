use std::{
    env,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};

use chrono::NaiveDate;

use crate::domain::{Priority, Schedule, ScheduleUpdate, Status, parse_date};

#[derive(Debug, Parser)]
#[command(
    name = "work-tracker",
    version,
    about = "Track long-running work across human and agent sessions"
)]
pub struct Cli {
    /// SQLite database path. Defaults to the platform user data directory.
    #[arg(long, global = true, env = "WORK_TRACKER_DB")]
    pub database: Option<PathBuf>,

    /// Emit machine-readable JSON.
    #[arg(long, global = true)]
    pub json: bool,

    /// Color human-readable output; JSON is always uncolored.
    #[arg(long, global = true, value_enum, default_value = "auto")]
    pub color: crate::output::ColorMode,

    /// Agent session recorded on every History Entry this run writes. Defaults to
    /// $CODEX_THREAD_ID, then $CLAUDE_CODE_SESSION_ID.
    #[arg(long, global = true, env = "WORK_TRACKER_SESSION_ID")]
    pub session_id: Option<String>,

    #[command(subcommand)]
    pub command: Command,
}

/// Agent harness variables that identify the current session, innermost
/// harness first: a Codex run launched from Claude Code inherits both.
const SESSION_ID_VARIABLES: [&str; 2] = ["CODEX_THREAD_ID", "CLAUDE_CODE_SESSION_ID"];

impl Cli {
    /// The explicit session ID, else the first agent harness session ID set.
    /// Blank values count as unset.
    pub fn resolved_session_id(&self) -> Option<String> {
        resolve_session_id(self.session_id.as_deref(), |name| env::var(name).ok())
    }
}

fn resolve_session_id(
    explicit: Option<&str>,
    lookup: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let non_blank = |value: &str| {
        let value = value.trim();
        (!value.is_empty()).then(|| value.to_owned())
    };
    explicit.and_then(non_blank).or_else(|| {
        SESSION_ID_VARIABLES
            .iter()
            .find_map(|name| lookup(name).as_deref().and_then(non_blank))
    })
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Create a work item.
    Add(AddArgs),
    /// Show one work item, including a soft-deleted item.
    Show(IdArgs),
    /// List actionable work items, or every work item with --all.
    List(ListArgs),
    /// Show items updated today plus every actionable item.
    Today(TodayArgs),
    /// Show scheduled commitments over consecutive calendar days in Asia/Seoul.
    Todo(TodoArgs),
    /// Update a work item's title, description, schedule, or Work Directory.
    Update(UpdateArgs),
    /// Transition a work item's status.
    Status(StatusArgs),
    /// Manage blocking dependencies between work items.
    #[command(visible_alias = "deps")]
    Dep(DepArgs),
    /// Add a context note without changing status.
    Note(NoteArgs),
    /// Soft-delete a work item for the 60-day retention window.
    Delete(DeleteArgs),
    /// Show the immutable history of a work item.
    History(HistoryArgs),
    /// Find work items whose title, description, or notes contain every term.
    Search(SearchArgs),
    /// Print a bounded resume brief of actionable work in one Work Directory.
    Brief(BriefArgs),
    /// Run as an agent hook. Always exits 0 so a tracker failure cannot block the agent.
    Hook(HookArgs),
    /// Print the database path in use.
    Path,
    /// Save a complete SQLite snapshot without changing the ledger.
    Backup(BackupArgs),
    /// List saved snapshots, newest first, and verify their integrity.
    Backups(BackupArgs),
    /// Recover a snapshot into a new database; existing files are never replaced.
    Restore(RestoreArgs),
    /// Host the read-only HTML dashboard.
    Serve(ServeArgs),
    /// Check the database, schema, integrity, backups, and actor without writing.
    Doctor(BackupArgs),
}

#[derive(Debug, Args)]
pub struct BackupArgs {
    /// Snapshot directory. Defaults to backups/ beside the selected database.
    #[arg(long, env = "WORK_TRACKER_BACKUP_DIR")]
    pub directory: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct RestoreArgs {
    /// Snapshot file to recover.
    pub snapshot: PathBuf,

    /// New database path. Inspect it before switching clients to it.
    #[arg(long, required = true)]
    pub to: PathBuf,
}

#[derive(Debug, Args)]
pub struct ActorArgs {
    /// Human or agent identity recorded in history.
    #[arg(long, env = "WORK_TRACKER_ACTOR")]
    pub actor: Option<String>,
}

impl ActorArgs {
    pub fn resolved(&self) -> String {
        self.actor
            .clone()
            .or_else(|| env::var("USER").ok())
            .filter(|actor| !actor.trim().is_empty())
            .unwrap_or_else(|| "unknown".to_owned())
    }
}

#[derive(Debug, Args)]
pub struct AddArgs {
    #[command(flatten)]
    pub schedule: ScheduleArgs,

    /// Short work item title.
    pub title: String,

    /// Longer context or acceptance detail.
    #[arg(short, long)]
    pub description: Option<String>,

    /// Work Directory; defaults to the command's current directory.
    #[arg(long)]
    pub workdir: Option<PathBuf>,

    /// Initial status.
    #[arg(long, value_enum, default_value_t = Status::Pending)]
    pub status: Status,

    /// Work item IDs that block this item (repeatable or comma-separated).
    #[arg(long = "blocked-by", value_delimiter = ',', value_name = "ID")]
    pub blocked_by: Vec<i64>,

    /// Optional creation context stored in history.
    #[arg(long)]
    pub note: Option<String>,

    #[command(flatten)]
    pub actor: ActorArgs,
}

#[derive(Debug, Args)]
pub struct ScheduleArgs {
    /// Date from which to keep this work visible (YYYY-MM-DD).
    #[arg(long, value_parser = parse_date)]
    pub planned: Option<NaiveDate>,
    /// Completion deadline in Asia/Seoul (YYYY-MM-DD).
    #[arg(long, value_parser = parse_date)]
    pub due: Option<NaiveDate>,
    #[arg(long, value_enum)]
    pub priority: Option<Priority>,
}

impl ScheduleArgs {
    pub fn for_creation(&self) -> Schedule {
        Schedule {
            planned_date: self.planned,
            due_date: self.due,
            priority: self.priority.unwrap_or_default(),
        }
    }
}

#[derive(Debug, Args)]
pub struct TodoArgs {
    /// Include done and cancelled work items scheduled within the horizon.
    #[arg(long, overrides_with = "all")]
    pub all: bool,
    /// Explicit single-day horizon; defaults to today when omitted.
    #[arg(value_parser = ["today"], conflicts_with = "days")]
    pub horizon: Option<String>,
    /// Number of consecutive calendar days, including today.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub days: Option<u32>,
}

#[derive(Debug, Args)]
pub struct IdArgs {
    pub id: i64,
}

#[derive(Debug, Args)]
pub struct HistoryArgs {
    pub id: i64,

    /// Show only the newest N entries, still in chronological order.
    #[arg(long)]
    pub limit: Option<usize>,
}

#[derive(Debug, Args)]
pub struct SearchArgs {
    /// Terms; each must appear in the title, description, or a note. Case-insensitive.
    #[arg(required = true)]
    pub terms: Vec<String>,

    /// Include soft-deleted work items.
    #[arg(long)]
    pub include_deleted: bool,

    /// Maximum number of results.
    #[arg(long, default_value_t = 20)]
    pub limit: usize,
}

#[derive(Debug, Args)]
pub struct BriefArgs {
    /// Work Directory to brief; defaults to the command's current directory.
    #[arg(long)]
    pub workdir: Option<PathBuf>,

    /// Maximum characters in the brief.
    #[arg(long, default_value_t = crate::brief::DEFAULT_MAX_CHARS)]
    pub max_chars: usize,
}

#[derive(Debug, Args)]
pub struct HookArgs {
    #[arg(value_enum)]
    pub event: HookEvent,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum HookEvent {
    /// Claude Code SessionStart: inject the brief for the session's cwd.
    SessionStart,
    /// Claude Code Stop: remind once per session when files changed in a cwd with
    /// actionable work but the session recorded no History Entry.
    Stop,
}

#[derive(Debug, Args)]
pub struct CompactArgs {
    /// With --json, keep only id, status, title, workdir, priority, planned_date,
    /// due_date, and updated_at. Human-readable output is already compact.
    #[arg(long)]
    pub compact: bool,
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Print each item with the same full details as show; JSON is unchanged.
    #[arg(long, conflicts_with = "compact")]
    pub details: bool,

    #[command(flatten)]
    pub compact: CompactArgs,

    /// Show only items associated with this exact Work Directory.
    #[arg(long, conflicts_with_all = ["here", "without_workdir"])]
    pub workdir: Option<PathBuf>,

    /// Show only items associated with the command's current directory.
    #[arg(long, conflicts_with = "without_workdir")]
    pub here: bool,

    /// Show only items with no recorded Work Directory.
    #[arg(long)]
    pub without_workdir: bool,

    /// Show every status, including done and cancelled work items.
    #[arg(long, conflicts_with = "status")]
    pub all: bool,

    /// Show only pending or active work items with zero unresolved blockers.
    #[arg(long, conflicts_with_all = ["all", "status"])]
    pub ready: bool,

    /// Show only this exact status instead of the actionable default.
    #[arg(long, value_enum)]
    pub status: Option<Status>,

    /// Include soft-deleted work items.
    #[arg(long)]
    pub include_deleted: bool,

    /// Maximum number of rows.
    #[arg(long, default_value_t = 100)]
    pub limit: usize,
}

#[derive(Debug, Args)]
pub struct TodayArgs {
    /// Include work items deleted today.
    #[arg(long)]
    pub include_deleted: bool,

    #[command(flatten)]
    pub compact: CompactArgs,
}

#[derive(Debug, Args)]
pub struct UpdateArgs {
    #[command(flatten)]
    pub schedule: ScheduleArgs,

    #[arg(long, conflicts_with = "planned")]
    pub clear_planned: bool,

    #[arg(long, conflicts_with = "due")]
    pub clear_due: bool,

    pub id: i64,

    #[arg(long)]
    pub title: Option<String>,

    #[arg(long, conflicts_with = "clear_description")]
    pub description: Option<String>,

    #[arg(long)]
    pub clear_description: bool,

    /// Assign an existing Work Directory, resolving relative paths and symlinks.
    #[arg(long, conflicts_with = "clear_workdir")]
    pub workdir: Option<PathBuf>,

    /// Remove the Work Directory association.
    #[arg(long)]
    pub clear_workdir: bool,

    /// Optional reason stored in history when a field changes.
    #[arg(long)]
    pub note: Option<String>,

    #[command(flatten)]
    pub actor: ActorArgs,
}

impl UpdateArgs {
    pub fn schedule_update(&self) -> ScheduleUpdate {
        ScheduleUpdate {
            planned_date: if self.clear_planned {
                Some(None)
            } else {
                self.schedule.planned.map(Some)
            },
            due_date: if self.clear_due {
                Some(None)
            } else {
                self.schedule.due.map(Some)
            },
            priority: self.schedule.priority,
        }
    }
}

#[derive(Debug, Args)]
pub struct StatusArgs {
    pub id: i64,

    #[arg(value_enum)]
    pub status: Status,

    /// Optional transition reason stored in history.
    #[arg(long)]
    pub note: Option<String>,

    #[command(flatten)]
    pub actor: ActorArgs,
}

#[derive(Debug, Args)]
pub struct DepArgs {
    #[command(subcommand)]
    pub command: DepCommand,
}

#[derive(Debug, Subcommand)]
pub enum DepCommand {
    /// Add one or more blockers to a work item.
    Add(DepEditArgs),
    /// Remove one or more blockers from a work item.
    #[command(visible_alias = "rm")]
    Remove(DepEditArgs),
    /// List dependencies for a work item.
    #[command(visible_alias = "ls")]
    List(IdArgs),
}

#[derive(Debug, Args)]
pub struct DepEditArgs {
    pub id: i64,

    /// Blocker work item IDs (repeatable or comma-separated).
    #[arg(
        long = "blocked-by",
        required = true,
        value_delimiter = ',',
        value_name = "ID"
    )]
    pub blocked_by: Vec<i64>,

    /// Optional reason stored in history.
    #[arg(long)]
    pub note: Option<String>,

    #[command(flatten)]
    pub actor: ActorArgs,
}

#[derive(Debug, Args)]
pub struct NoteArgs {
    pub id: i64,
    pub message: String,

    #[command(flatten)]
    pub actor: ActorArgs,
}

#[derive(Debug, Args)]
pub struct DeleteArgs {
    pub id: i64,

    /// Optional deletion reason stored in history.
    #[arg(long)]
    pub note: Option<String>,

    #[command(flatten)]
    pub actor: ActorArgs,
}

#[derive(Debug, Args)]
pub struct ServeArgs {
    /// Socket address. Keep the localhost default and use an SSH tunnel.
    #[arg(long, default_value = "127.0.0.1:8787")]
    pub bind: String,

    /// Extra hostname the browser may use, besides localhost and loopback IPs. Repeatable.
    #[arg(long = "allow-host", value_name = "HOSTNAME")]
    pub allow_hosts: Vec<String>,
}

/// Resolve an assignment to an existing physical directory without trimming
/// significant spaces or replacing unrepresentable path bytes.
pub fn work_directory(path: &Path) -> Result<String> {
    if path.as_os_str().is_empty() {
        bail!("work directory cannot be empty");
    }
    let resolved = path
        .canonicalize()
        .with_context(|| format!("failed to resolve work directory {}", path.display()))?;
    if !resolved.is_dir() {
        bail!("work directory {} is not a directory", path.display());
    }
    resolved
        .to_str()
        .map(str::to_owned)
        .context("work directory must be valid UTF-8")
}

/// Resolve a lookup without requiring its saved directory to still exist.
pub fn work_directory_query(path: &Path) -> Result<String> {
    if path.as_os_str().is_empty() {
        bail!("work directory cannot be empty");
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .context("failed to determine current directory")?
            .join(path)
    };
    let mut ancestor = absolute.as_path();
    let mut suffix = Vec::new();
    let mut resolved = loop {
        match ancestor.canonicalize() {
            Ok(resolved) => break resolved,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                suffix.push(
                    ancestor
                        .components()
                        .next_back()
                        .context("failed to find an existing work directory ancestor")?,
                );
                ancestor = ancestor
                    .parent()
                    .context("failed to find an existing work directory ancestor")?;
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("failed to resolve work directory {}", path.display())
                });
            }
        }
    };
    for component in suffix.into_iter().rev() {
        match component {
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(part) => {
                resolved.push(part);
                // A parent component can bring us back from a missing prefix
                // to an existing symlink. Resolve it before continuing.
                match resolved.canonicalize() {
                    Ok(physical) => resolved = physical,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!("failed to resolve work directory {}", path.display())
                        });
                    }
                }
            }
            _ => {}
        }
    }
    resolved
        .to_str()
        .map(str::to_owned)
        .context("work directory must be valid UTF-8")
}

pub fn database_path(explicit: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return Ok(path);
    }
    if let Some(base) = env::var_os("XDG_DATA_HOME") {
        return Ok(PathBuf::from(base).join("work-tracker/work-tracker.db"));
    }
    if let Some(home) = env::var_os("HOME") {
        return Ok(PathBuf::from(home).join(".local/share/work-tracker/work-tracker.db"));
    }
    Ok(env::current_dir()
        .context("failed to determine current directory")?
        .join("work-tracker.db"))
}

/// `$XDG_STATE_HOME`, else `~/.local/state`.
pub fn state_home() -> Result<PathBuf> {
    if let Some(base) = env::var_os("XDG_STATE_HOME").filter(|base| !base.is_empty()) {
        return Ok(PathBuf::from(base));
    }
    env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".local/state"))
        .context("neither XDG_STATE_HOME nor HOME is set")
}

pub fn prepare_database_path(path: &Path) -> Result<()> {
    if path.as_os_str() == ":memory:" {
        return Ok(());
    }
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create database directory {}", parent.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_id_prefers_explicit_then_innermost_harness() {
        let both = |name: &str| match name {
            "CODEX_THREAD_ID" => Some("codex-thread".to_owned()),
            "CLAUDE_CODE_SESSION_ID" => Some("claude-session".to_owned()),
            _ => None,
        };
        assert_eq!(
            resolve_session_id(Some(" explicit "), both).as_deref(),
            Some("explicit")
        );
        assert_eq!(
            resolve_session_id(None, both).as_deref(),
            Some("codex-thread")
        );
        assert_eq!(
            resolve_session_id(Some("  "), |name| (name == "CLAUDE_CODE_SESSION_ID")
                .then(|| "claude-session".to_owned()))
            .as_deref(),
            Some("claude-session")
        );
        assert_eq!(
            resolve_session_id(None, |name| (name == "CODEX_THREAD_ID").then(String::new)),
            None
        );
    }

    #[test]
    fn list_defaults_to_the_actionable_scope() -> Result<()> {
        let cli = Cli::try_parse_from(["work-tracker", "list"])?;
        let Command::List(args) = cli.command else {
            anyhow::bail!("expected the list command");
        };
        assert!(!args.all);
        assert!(args.status.is_none());
        assert!(!args.include_deleted);
        Ok(())
    }

    #[test]
    fn list_all_conflicts_with_a_status_filter() {
        let error = Cli::try_parse_from(["work-tracker", "list", "--all", "--status", "done"])
            .expect_err("--all and --status must not combine");
        assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn relative_database_filename_needs_no_parent_directory() -> Result<()> {
        prepare_database_path(Path::new("tracker.db"))
    }

    #[test]
    fn nested_database_parent_is_created() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let database = directory.path().join("nested/path/tracker.db");
        prepare_database_path(&database)?;
        assert!(database.parent().context("missing parent")?.is_dir());
        Ok(())
    }
}
