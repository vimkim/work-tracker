# Session-start brief and hooks

Agent conversations are ephemeral: a new shell, a different Git worktree, `/clear`, or `/compact` wipes or blurs working memory. Work Tracker anchors every Work Item to its Work Directory in one SQLite ledger, and a Claude Code `SessionStart` hook delivers the actionable state of the session's directory when a session starts, is cleared, or is compacted.

| Lifecycle event | What happens | Deterministic recovery |
|---|---|---|
| **Work in progress** | `add`, `status`, `note`, `update` record state + physical `workdir` | Each mutation appends an immutable `History Entry` in the same SQLite transaction |
| **Fresh session, `/clear`, or `/compact`** | `SessionStart` hook triggers on `"startup\|clear\|compact"` | `work-tracker hook session-start` runs `brief` for the hook's `cwd` (`<= 9,000` chars) |
| **Parallel agents & inspection** | Concurrent writers use SQLite WAL (5s busy timeout) | Agents query `--compact --json`; humans view the read-only HTML dashboard over SSH |

## Resume brief

`brief` prints the Actionable Work Items of one exact `Work Directory` (the current directory by default) with each item's latest note, within a character budget:

```bash
work-tracker brief                       # current directory, 9000 characters
work-tracker brief --workdir PATH --max-chars 4000
work-tracker brief --json                # {"context": "...", "shown": N, "omitted": N}
```

Items keep the attention order of `list`. An item that does not fit with its note is shown without it; when items stop fitting, a final line counts the rest. Descriptions are never included.

`hook session-start` runs `brief` for a Claude Code `SessionStart` hook. It reads the hook's JSON from standard input, briefs the hook's `cwd`, and prints `hookSpecificOutput.additionalContext`. It returns an empty context for resumed sessions, for a missing database, and on any error, and it always exits `0`, so a tracker problem never blocks the agent. Errors go to standard error as one line. Register it in `~/.claude/settings.json`:

```json
{
  "hooks": {
    "SessionStart": [
      {
        "matcher": "startup|clear|compact",
        "hooks": [{ "type": "command", "command": "work-tracker hook session-start", "timeout": 10 }]
      }
    ]
  }
}
```

The default budget stays below the 10,000 characters at which Claude Code replaces hook output with a file reference.
