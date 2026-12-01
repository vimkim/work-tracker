<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/hero-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="assets/readme/hero-light.svg">
  <img alt="work-tracker: deterministic pwd-scoped SQLite WAL session memory for humans and AI agents" src="assets/readme/hero-light.svg" width="100%">
</picture>

# Work Tracker

**Deterministic `pwd`-scoped session memory and status ledger for parallel, long-running human and AI-agent workflows.**

`Rust 2024` · `SQLite WAL` · `Zero Daemon` · `MIT License`

[Why](#why-work-tracker) · [Comparison](#comparison-as-of-2026-12-01) · [Real usage](#real-usage) · [Not the right tool](#when-work-tracker-is-not-the-right-tool) · [Install](#install) · [Quick start](#quick-start) · [Docs](#documentation)

</div>

Work Tracker is an explicit, deterministic task-state ledger for humans and coding agents. Agents and people record Work Items, Status transitions, and notes through a CLI; every change appends an immutable History Entry to one SQLite file. When a Claude Code session starts, is cleared, or is compacted, a `SessionStart` hook injects the actionable work of that exact directory into the agent's context. Nothing is guessed, summarized, or retrieved by similarity: the agent sees what was recorded, every time.

---

## Why work-tracker

Most agent-memory tools solve **recall**: they collect what an agent saw and did, and later retrieve the parts that look relevant. Work Tracker solves a different problem: **task state**, meaning what is in progress, what is waiting, and what to do next.

| | Recall tools | Work Tracker (ledger) |
|---|---|---|
| **Who records** | Hooks collect automatically; often an LLM condenses | A human or agent writes explicitly with the CLI |
| **What is remembered** | Facts, observations, conversations | Work Items, Status, notes, and their full history |
| **How it reaches the agent** | Retrieval or a summary chosen by relevance | The harness injects the Actionable Work Items of the session's [Work Directory](docs/usage.md#work-directory-pwd-scoping) |

**Deterministic harness delivery.** The agent does not have to remember to look anything up. `work-tracker hook session-start` runs on `startup`, `clear`, and `compact`, briefs the hook's `cwd` within 9,000 characters, and always exits `0`, so a tracker problem never blocks the session. The same ledger state always produces the same brief. See [docs/hooks.md](docs/hooks.md).

**What the evidence says.** The [agent-memory landscape review](https://github.com/vimkim/my-docs/blob/main/workflow-tools/2026-12-01-agent-memory-landscape.md) (2026-12-01, Korean, section 6) found:

- **Public memory benchmarks measure chat QA, not task state.** LoCoMo, LongMemEval, and BEAM ask factual questions about long human conversations. None measures task state, concurrent writes, tool-use trajectories, or "what is in progress now".
- **Keywords beat vectors on code identifiers.** In claude-mem's own measurement, identifier search reached R@10 of 0.987 with keywords and 0.31 with vectors. In agentmemory's coding fixture, grep beat BM25 (100% vs 93.3%).
- **Harness-injected state survives compaction.** In [Delivery, Not Storage](https://arxiv.org/abs/2607.20972), agents called their memory tools 0 times in 114 turns. Facts the harness injected survived all 138 post-compaction resumes; facts that lived only in the conversation were lost in 106 of 108. [MERIT](https://arxiv.org/abs/2609.05441) found that stores structured at write time recovered updated facts at 0.70–1.00, against 0.30–0.95 for embedding retrieval. (The review read these 2026 studies at abstract level.)

---

## Comparison (as of 2026-12-01)

Each tool below is good at what it was built for. Five of them are recall tools; beads is the closest relative, an issue tracker for agents. Data comes from the [full comparison](https://github.com/vimkim/my-docs/blob/main/workflow-tools/2026-12-01-agent-memory-landscape.md), which read each repository's source code at a pinned commit (without installing or running it). "—" means the review did not cover that point.

| | Work Tracker | [claude-mem](https://github.com/thedotmack/claude-mem) | [agentmemory](https://github.com/rohitg00/agentmemory) | [TencentDB Agent Memory](https://github.com/TencentCloud/tencentdb-agent-memory) | [tigerless agent-memory](https://github.com/tigerless-labs/agent-memory) | [Hermes Agent](https://github.com/NousResearch/hermes-agent) | [beads](https://github.com/gastownhall/beads) |
|---|---|---|---|---|---|---|---|
| **Purpose** | Task-state ledger per Work Directory | LLM summaries of Claude Code tool use, injected next session | Local daemon that records tool use and recalls it with BM25 | API proxy that captures conversations into layered memory | Turns transcripts into 9 kinds of Markdown memory at session boundaries | Agent framework with small memory files, session search, and skills | Dependency-graph issue tracker for AI agents |
| **Capture** | Explicit CLI calls | Automatic (8 hooks), one LLM call per tool event | Automatic (every `PostToolUse`) | Automatic (`ANTHROPIC_BASE_URL` proxy) | Automatic (`SessionStart`, `Stop`, `SessionEnd`, `PreCompact`) | Agent's `memory` tool calls plus a review fork every 10 turns | Explicit (task-ledger commands) |
| **LLM needed** | No | Yes (Haiku by default; uses subscription quota) | Off by default; one call per observation when on | Yes (OpenAI-compatible key) | Yes (Haiku via `claude -p`) | Yes (about 30K tokens per review fork) | Only to summarize items closed 30+ days (Haiku) |
| **Storage** | One SQLite WAL file | SQLite WAL + Chroma (Python sidecar) | Separate Rust engine (iii), in RAM, flushed every 2 s | SQLite + sqlite-vec + FTS5 | Markdown files as source, SQLite index | `MEMORY.md`/`USER.md` (2,200/1,375-char caps), SQLite FTS5 | Dolt SQL |
| **Scope unit** | Exact Work Directory | Git root basename | Git root basename | Team, user, agent, session | Path prefix in the repository | Whole profile | — |
| **Session-start injection** | Brief of the `cwd` (≤ 9,000 chars) | Recent observations (≤ 10,000 chars) | Available, off by default | Persona and index in the system prompt | First 8 KB of `MEMORY.md`, not per `cwd` | Memory-file snapshot in the system prompt | `bd prime` injects usage and memory; the agent queries state with `bd ready` |
| **Audit / history** | Immutable History Entries with Actor | Delete only, no history | Edit in viewer, version chain | Limited | Edit files directly, supersede chain | File edits, `.bak` snapshots, no history | Dolt commit per write, `bd history` |
| **Runtime footprint** | One binary, no daemon | Node + Bun + uv + Python + daemon | Node + Rust engine + 3 ports, 0.2–1 GB RSS | Node + proxy + LLM key | Python 3.12 + uv | Large Python framework | Go + Dolt; `dolt sql-server` daemon for concurrent writes |

Recall and a task ledger can coexist: keep durable facts and preferences in `CLAUDE.md` or a recall tool, and changing task state in Work Tracker.

---

## Real usage

One ledger in daily use for about 16 weeks (2026-08-11 to 2026-12-01), shared by many parallel human and agent sessions:

- **1,154 Work Items** and **10,568 History Entries**.
- **5,963 notes**, averaging 427 characters. The notes are the memory payload: each brief shows an item's latest note.
- **625 of 1,014 completed items** were closed within an hour of creation, so short tasks are tracked too, not only long ones.
- Only one group of duplicates (same normalized title and Work Directory), and none among Actionable Work Items.

---

## When work-tracker is not the right tool

- **You want automatic recall of what agents did.** Work Tracker records only what someone writes. If an agent never calls it, nothing is recorded: in a scan of the author's Claude Code session transcripts for the 14 days before 2026-12-01, 27% of sessions with 50 or more tool calls in directories known to the ledger never called it (not all of them had something worth recording). A recall tool captures without asking.
- **You need semantic search.** `search` is case-insensitive substring matching where every term must appear. There are no embeddings.
- **You need cross-machine sync.** The ledger is one SQLite file on one host. Snapshots can be copied elsewhere, but nothing synchronizes ledgers.
- **You need a team task board.** There are no accounts, assignments, or exclusive claims, and the dashboard is read-only and binds to localhost by default. An Actor attributes a History Entry; it is not an owner.

---

## Install

Rust and [`just`](https://github.com/casey/just) are required.

```bash
git clone https://github.com/vimkim/work-tracker.git
cd work-tracker
just install    # cargo install --path . --locked
```

The database is created automatically at `$XDG_DATA_HOME/work-tracker/work-tracker.db`, or `~/.local/share/work-tracker/work-tracker.db` when `XDG_DATA_HOME` is unset. Set `WORK_TRACKER_DB` or `--database` to use another file.

---

## Quick start

```bash
export WORK_TRACKER_ACTOR=codex-ci   # otherwise --actor, then $USER

work-tracker add "Watch CI" --status waiting --note "submitted at PR head abc123"
work-tracker list                     # Actionable Work Items
work-tracker note 1 "Runner assigned; results in 30 minutes"
work-tracker brief                    # what the next session in this directory will see
work-tracker status 1 done --note "all required checks passed"
work-tracker history 1
work-tracker doctor                   # read-only health check of the ledger and backups
```

Register the session-start hook in `~/.claude/settings.json`:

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

To teach agents when to record work, install the `track-work` skill from [`my-skills`](https://github.com/vimkim/my-skills) (`skills/track-work/`) for Claude Code and Codex:

```bash
npx --yes skills@1.7.0 add vimkim/my-skills --global --skill track-work --agent claude-code codex --yes
```

The skill teaches agents to check the tracker with `doctor`, search for and create a Work Item before long-running work, record meaningful notes and transitions, resume from `brief`, the compact Daily View, and `history --limit`, and preserve the final outcome.

---

## Documentation

- [Usage](docs/usage.md): commands, listing, Work Directory scoping, dependencies, agent and script usage, search, and colors.
- [Session-start brief and hooks](docs/hooks.md): how `brief` and `hook session-start` deliver state.
- [Planning with Todo](docs/planning.md): Planned Dates, Due Dates, Priority, and the Todo View.
- [Backups, recovery, and health checks](docs/operations.md): snapshots, daily backups, restore, `doctor`, and retention.
- [Read-only dashboard](docs/dashboard.md): serving over an SSH tunnel and Host checks.
- Design notes: [Work Directory design](docs/work-directory-design.md) and [Todo design](docs/todo-design.md).
- [Architecture decision records](docs/adr/).
- [CONTEXT.md](CONTEXT.md) for domain terms, and [AGENTS.md](AGENTS.md) for architecture, invariants, and development workflows (`just check`). [CLAUDE.md](CLAUDE.md) is a symlink to the same guidance.
