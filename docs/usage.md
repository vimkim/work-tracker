# Usage

This guide covers everyday commands and workflows. Terms such as Work Item, Status, History Entry, Work Directory, and Actionable Work Item are defined in [CONTEXT.md](../CONTEXT.md). Run `work-tracker COMMAND --help` for every option.

## What it provides

- Transaction-safe updates from concurrent agents using SQLite WAL mode.
- Stable human-readable commands and machine-readable `--json` output.
- Immutable creation, note, update, status-transition, and deletion history.
- A default `list` that shows only actionable work, with `--all` for the full ledger.
- Automatic `Work Directory` capture, explicit overrides, and exact directory filters.
- A `Daily View` containing everything updated today and every actionable item.
- A `Todo View` for date-based commitments, with carryover, deadlines, and explicit priorities.
- Soft deletion with a 60-day readable `Retention Window` and automatic purge.
- A localhost-only, read-only dashboard suitable for SSH tunneling.
- Verified manual SQLite snapshots, optional daily backups, and recovery to a saved snapshot.

Session-start delivery is covered in [hooks.md](hooks.md), date-based planning in [planning.md](planning.md), backups and health checks in [operations.md](operations.md), and the dashboard in [dashboard.md](dashboard.md).

## Recording work

The database is created automatically at `$XDG_DATA_HOME/work-tracker/work-tracker.db`, or at `~/.local/share/work-tracker/work-tracker.db` when `XDG_DATA_HOME` is unset.

```bash
work-tracker add "Watch company CI" \
  --description "SQL and medium suites are queued" \
  --status waiting \
  --actor codex-ci \
  --note "submitted at PR head abc123"

work-tracker list
work-tracker today
work-tracker show 1
work-tracker note 1 "Runner assigned; results expected in 30 minutes" --actor codex-ci
work-tracker status 1 active --actor codex-ci --note "analyzing failures"
work-tracker history 1
work-tracker status 1 done --actor codex-ci --note "all required checks passed"
```

Use `WORK_TRACKER_ACTOR` to avoid repeating `--actor`:

```bash
export WORK_TRACKER_ACTOR=codex-ci
work-tracker status 1 waiting --note "queued behind 12 builds"
```

If neither is set, the CLI uses the current `USER`, then `unknown` as a last resort.

Every History Entry also records the agent session that wrote it, so a session can later find its own records. The CLI takes the session ID from `--session-id` or `WORK_TRACKER_SESSION_ID`, then `CODEX_THREAD_ID`, then `CLAUDE_CODE_SESSION_ID`; the Codex ID wins because a Codex run started from Claude Code inherits both variables. Outside an agent session the field is `null`. `history --json` returns it as `session_id`, and human-readable history appends `(session ID)` after the Actor. The Actor stays the readable label; the session ID is the machine key.

## Commands

| Command | Purpose |
|---|---|
| `add` | Create a Work Item and capture its Work Directory; initially `pending` unless selected otherwise (`--blocked-by` sets `blocked`) |
| `show ID` | Show one item, including a soft-deleted item |
| `list` | List actionable items; `--ready` filters to unblocked `pending`/`active`, `--all` adds done and cancelled, `--status` selects one status |
| `today` | Show items updated today plus all actionable items |
| `todo [today]` / `todo --days N` | Show commitments through N calendar days, including today ([planning.md](planning.md)) |
| `update ID` | Change title, description, planned/due dates, priority, or Work Directory |
| `status ID STATUS` | Apply an idempotent status transition (auto-unblocks downstream `blocked` items when `done`) |
| `dep add\|remove\|list` | Add, remove, or inspect Work Item dependencies (`--blocked-by`; aliases `rm`, `ls`) |
| `note ID MESSAGE` | Preserve context without changing status |
| `delete ID` | Soft-delete an item for 60 days |
| `history ID` | Show the complete immutable history; `--limit N` keeps the newest N |
| `search TERM...` | Find items whose title, description, or notes contain every term |
| `brief` | Print a bounded resume brief for one Work Directory ([hooks.md](hooks.md)) |
| `hook session-start` | Emit the brief as a Claude Code SessionStart hook; always exits 0 |
| `hook stop` | Remind once per session when files changed but nothing was recorded ([hooks.md](hooks.md#end-of-session-record-check)); always exits 0 |
| `path` | Show the SQLite database path |
| `backup` | Save a complete, verified SQLite snapshot |
| `backups` | List and verify snapshots, newest first |
| `restore SNAPSHOT --to PATH` | Recover a snapshot into a new database |
| `serve` | Host the read-only dashboard ([dashboard.md](dashboard.md)) |
| `doctor` | Check the database, schema, integrity, backups, and actor without writing ([operations.md](operations.md#health-check-doctor)) |

The statuses are `pending`, `active`, `waiting`, `blocked`, `done`, `cancelled`, and `deleted`. The first four are actionable: they are what `list` shows by default ([ADR 0001](adr/0001-list-shows-actionable-work-by-default.md)), and they remain in the `Daily View` even when they were not updated today.

Run `work-tracker COMMAND --help` for all options.

## Core workflows

### Listing work and schema verification

`list` answers "what is still open" and `today` answers "what happened today":

```bash
work-tracker list                 # actionable items only
work-tracker list --all           # every item, including done and cancelled
work-tracker list --status done   # exactly one status
work-tracker list --details       # show-style details for each selected item
work-tracker today                # actionable items plus anything updated today
```

Both views order work by attention first: `blocked`, `active`, `waiting`, `pending`, then finished work, most recently updated first within each group. `--all` and `--status` cannot be combined. The human-readable `list` output ends with a footer that names `--all` whenever finished items are hidden; `--json` output is always a plain array. Deleted items stay hidden from every list unless you pass `--include-deleted` or `--status deleted`.

`list --details` prints each selected Work Item using the same formatter as `show ID`, with a blank line between items. Existing filters, ordering, limits, and the actionable footer still apply. `--details --json` produces the same JSON as `--json` alone; plain `list` keeps its compact table.

`show` and `list --details` display every column in SQLite's `work_items` table, including `deleted_at` and unset fields (`-`; an unset Work Directory is `unknown`). Detailed timestamps preserve fractional seconds and show the local UTC offset. History Entries remain available through `history ID`.

Before `show`, `list --details`, or `list --json` prints anything, a runtime check compares the live SQLite columns with the detail fields. Each returned item's serialized fields must also match. Missing or unknown fields cause exit status `1` with a diagnostic on standard error, rather than silently returning incomplete details. The schema check runs even when the list is empty. JSON field names, null values, and the list array shape are preserved.

### Work Directory (`pwd` scoping)

The design contract is [work-directory-design.md](work-directory-design.md); the decision is [ADR 0004](adr/0004-associate-work-with-physical-directories.md).

`add` automatically records the directory where the command runs. An agent running the command elsewhere can supply its project or worktree explicitly:

```bash
work-tracker add "Investigate failure"
work-tracker add "Watch CI" --workdir /path/to/project-worktree
work-tracker list --here --json
work-tracker list --workdir /path/to/project-worktree --json
work-tracker update 1 --workdir /path/to/another-worktree --note "Work moved"
work-tracker list --without-workdir
work-tracker update 1 --clear-workdir
```

Assignments require an existing directory. Paths are stored as absolute physical paths: relative arguments resolve from the command's current directory and symlink aliases share an association. Significant spaces are preserved; paths must be valid UTF-8. The CLI records its actual working directory, including a subdirectory, without discovering a Git root.

Plain `list` stays global. `--here`, `--workdir PATH`, and `--without-workdir` are mutually exclusive directory selectors; combine any one with existing status, deletion, and limit options. Matching is exact, so a parent directory does not include its descendants. Directory selection happens before the limit. Daily and Todo Views retain their global selection rules.

Existing items start with an unknown directory and remain visible globally. Assign them with `update --workdir`, or clear an association with `--clear-workdir`. Effective changes record the old and new value in history; repeating the same assignment or clear adds no history. Creation records its directory in the creation entry. Deleted items remain immutable.

Removing a worktree preserves its saved association. `list --workdir` accepts the saved absolute path even after removal; for missing paths, it resolves an existing ancestor and normalizes the remaining components. Use the saved physical path when a symlink alias has also been removed. Directory reads never move or rewrite an association.

`show` and the dashboard display Work Directory. Work Item JSON adds the stable `workdir` field, a string or `null`, across commands and views; compact human `list`/Today/Todo columns retain their existing layout.

<details>
<summary>Schema v3 upgrade notes for Work Directory</summary>

The directory migration upgrades SQLite's schema version to 3 while preserving existing fields and history. Version-2 binaries reject an upgraded ledger; all clients of that ledger need the new binary. Older field-specific writes that permit access preserve the additional column.

</details>

### Dependencies and automatic unblock

The decision is recorded in [ADR 0006](adr/0006-model-work-item-dependencies-as-a-dag.md).

Work Items can declare directed acyclic blocking relationships without running a background daemon:

```bash
work-tracker add "Deploy release" --blocked-by 3,4
work-tracker dep add 1 --blocked-by 3 --blocked-by 4 --note "Needs build and QA"
work-tracker dep list 1 --json
work-tracker list --ready --json
work-tracker dep remove 1 --blocked-by 4
```

- Adding an unresolved blocker (`status != done`) automatically transitions an actionable Work Item to `blocked`. Self-dependencies and cycles are rejected.
- Only `done` satisfies a blocker. When the last unresolved blocker becomes `done` (or is removed via `dep remove`), a `blocked` item automatically transitions to `pending` and records a structured `unblocked` History Entry (`reason: "dependencies_resolved"`).
- Cancelling or deleting a blocker keeps downstream items `blocked` and surfaces them in human status output so an agent or human can decide explicitly.
- `list --ready` returns only `pending` or `active` Work Items that have zero unresolved blockers, allowing polling or reconnecting agents to discover runnable work without maintaining in-memory wait loops.
- `show`, `brief`, and the read-only HTML dashboard display `Blocked by` and `Blocks` relationships while keeping `WorkItem` JSON fields unchanged.

### Agent and script usage

Every command accepts global options before or after the subcommand:

```bash
work-tracker --json today
work-tracker show 1 --json
work-tracker --database /srv/work-tracker/team.db list --json
```

`WORK_TRACKER_DB` selects the shared database without repeating `--database`. Successful commands exit with status `0`. Command validation uses exit status `2`; runtime and lookup errors use exit status `1` and emit `{"error":"..."}` to standard error when `--json` is enabled.

To keep agent context small, read an index first and fetch details only for the items you need:

```bash
work-tracker today --compact --json     # index: no descriptions
work-tracker list --here --compact --json
work-tracker show 42 --json             # full item
work-tracker history 42 --limit 10      # newest 10 entries, oldest first
```

`--compact` keeps `id`, `status`, `title`, `workdir`, `priority`, `planned_date`, `due_date`, and `updated_at`, and is still a plain array. It affects JSON only and cannot be combined with `list --details`. `history --limit N` keeps the newest `N` entries in chronological order; the human-readable form starts with a line counting the omitted entries.

For multiple agents, point every process at the same database file on the same Linux host. SQLite serializes writes, waits up to five seconds for a busy writer, and keeps reads responsive through WAL mode. Do not put the database on a filesystem that does not support SQLite locking semantics.

#### Searching past work

```bash
work-tracker search timeout medium       # every term must match
work-tracker search 트래커 --json
work-tracker search PROJ-1234 --include-deleted --limit 50
```

Each term must appear, case-insensitively, in the item's title, description, or any note. Matching is by substring, so Korean words match with attached particles. Done and cancelled items are included; deleted items need `--include-deleted`. Results use the attention order of `list` and default to 20. `--json` returns the `--compact` fields plus `matched_in` (`title`, `description`, or `note`) and a one-line `snippet` around the first term.

### Terminal colors

Human-readable Todo, list, today, and item output uses color automatically when stdout is a terminal. Headers are bold; active/done statuses are green, waiting is yellow, blocked and overdue dates/labels are red, high Priority is bold magenta, and carryover labels are yellow. Timestamps and secondary text are dim. Labels remain readable without color.

Pipes and redirected output stay plain. A nonempty `NO_COLOR` or `TERM=dumb` disables automatic color. Use the global `--color auto|always|never` option to override detection; an explicit `always` overrides those environment settings. JSON output is always uncolored, including when `--color always` is given.

```bash
work-tracker todo --color never
work-tracker list --color always | less -R
```

The companion Todo shortcuts also accept `--color` once their separately managed wrapper is updated.
