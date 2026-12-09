---
status: accepted
date: 2026-12-09
---

# Record the agent session on History Entries

Add a nullable `session_id` column to `history_entries` and fill it on every write. The Actor remains a free-form, human-readable label that many sessions share (`codex-ci`, `$USER`), so it cannot answer "did this session record anything?". That question is needed by an end-of-session record check in a Stop hook and by worker participation, which needs a stable Worker identity.

The CLI resolves the value, not the persistence layer, in the same way it resolves the Work Directory: `--session-id` or `WORK_TRACKER_SESSION_ID`, then `CODEX_THREAD_ID`, then `CLAUDE_CODE_SESSION_ID`, with blank values treated as unset. Codex comes first because a Codex run started from Claude Code inherits both variables, and the innermost harness is the writer. A `Tracker` carries one session for its lifetime, because one CLI process runs in exactly one session; this keeps the existing per-call `actor` signatures unchanged.

The schema version rises to 5. The column is added in place under the same write lock that guards the other additive migrations, and existing entries keep `NULL`, since their session cannot be recovered. Older binaries refuse a version 5 ledger, as with earlier additive migrations, so every installed copy must be upgraded together. The JSON field `session_id` is additive and always present on History Entries (`null` when unknown).
