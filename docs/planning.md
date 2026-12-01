# Planning with Todo

The Todo View selects unfinished Work Items by Planned Date or Due Date within a Planning Horizon. The design rationale is in [todo-design.md](todo-design.md) and ADRs [0002](adr/0002-separate-planning-dates-from-deadlines.md) and [0003](adr/0003-todo-all-includes-finished-scheduled-work.md).

```bash
work-tracker add "Prepare benchmark presentation" \
  --planned 2026-10-06 --due 2026-10-07 --priority high
work-tracker todo today
work-tracker todo --days 3
work-tracker todo --days 5 --json
work-tracker todo today --all
work-tracker update 1 --planned 2026-10-08 --note "Work rescheduled; deadline unchanged"
work-tracker update 1 --clear-planned --clear-due --priority normal
```

`todo` alone means today. An N-day `Planning Horizon` includes today and the following `N−1` **calendar days**, including weekends and holidays, using `Asia/Seoul` (KST, UTC+09:00), independent of the server timezone. Dates use `YYYY-MM-DD` with years 0001–9999. Days must be positive and the end date representable. `today` and `--days` cannot be combined.

A `pending`, `active`, `waiting`, or `blocked` item appears when **either** its `Planned Date` or `Due Date` is on or before the window's end. Unfinished past plans carry forward (`Carried-over Work`); missed deadlines remain overdue (`Overdue Work`). Each item appears once. Items without either date stay in the ordinary backlog even when high `Priority`. `--all` also includes `done` and `cancelled` items when either date falls within the window, in a separate `Done / cancelled` section. Finished items do not carry forward or receive overdue markers. Deleted items remain excluded.

`Actions` (`pending`/`active`) and `Blocked / waiting` are separate sections. Within each section, sort by `high`/`normal`/`low` Priority, earliest Due Date, earliest Planned Date, then ID; missing dates sort last. Due today is not overdue. A Planned Date after a Due Date is allowed and does not hide the missed deadline. Reading never reschedules work.

Dates are optional and independent; `normal` is the default Priority. Omitted update flags preserve existing values; `--clear-planned` and `--clear-due` remove dates explicitly. Effective changes include field-level history atomically, and repeated identical updates do not add history. `show` prints scheduling fields. Existing `list` and `today` semantics stay unchanged.

Todo reads the local ledger without contacting GitHub or another service. `UPDATED` means ledger activity, not a live external check. Empty views succeed with an explanatory message. `--json` returns an object with `window` (`start`, `end`, `days`, `timezone`), `actions`, `blocked_waiting`, and `finished` (empty without `--all`). Each row contains the Work Item fields plus `overdue` and `carried_over`; scheduling fields are `planned_date`, `due_date`, and `priority`. Existing Work Item JSON fields and list/today array shapes are preserved with additive scheduling fields.

The companion chezmoi shortcuts `todo-today`, `todo-3days`, and `todo-5days` are symlinks to a `work-todo` wrapper, dispatching by invocation name. The wrapper includes `--all` by default, including for direct `work-todo` invocation. Shortcuts forward `--json`, `--database`, and `--color`, preserve command exit status, and reject horizon overrides. They are installed separately from this Rust binary; the updated wrapper requires a binary supporting `todo --all`.

<details>
<summary>Database upgrade notes (scheduling columns migration)</summary>

Opening an existing ledger adds nullable dates and normal Priority without changing its items, statuses, or history. Migration checks actual columns under a transaction because legacy binaries reset SQLite's version marker. Old field-specific writes preserve the additional columns. Newer unknown schema versions are rejected. Keep a SQLite-consistent backup before upgrading a shared live ledger; ordinary retention housekeeping still applies on open.

</details>
