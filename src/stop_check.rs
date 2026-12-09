//! The end-of-session record check run by the Claude Code `Stop` hook.
//!
//! The check is deliberately quiet: it reminds at most once per session, and
//! only when the session changed files or committed in a Work Directory that
//! has Actionable Work Items, yet wrote no History Entry anywhere.

use std::{
    fs,
    io::{BufRead as _, BufReader},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde_json::Value;

/// Environment variable that disables the check, for example in headless `claude -p` runs.
pub const OPT_OUT_VARIABLE: &str = "WORK_TRACKER_STOP_CHECK";

/// Tools whose use means the session changed files.
const EDITING_TOOLS: [&str; 4] = ["Edit", "MultiEdit", "Write", "NotebookEdit"];

/// The fields of the Claude Code `Stop` hook input that the check uses.
#[derive(Debug, Default)]
pub struct StopInput {
    pub session_id: Option<String>,
    pub cwd: Option<PathBuf>,
    pub transcript_path: Option<PathBuf>,
    pub stop_hook_active: bool,
}

impl StopInput {
    pub fn from_json(input: &Value) -> Self {
        let text = |key: &str| {
            input[key]
                .as_str()
                .map(str::trim)
                .filter(|value| !value.is_empty())
        };
        Self {
            session_id: text("session_id").map(str::to_owned),
            cwd: text("cwd").map(PathBuf::from),
            transcript_path: text("transcript_path").map(PathBuf::from),
            stop_hook_active: input["stop_hook_active"].as_bool().unwrap_or(false),
        }
    }
}

/// True when the opt-out variable holds a value that turns the check off.
pub fn opted_out(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

/// The once-per-session marker file, or None when the session ID is not a safe
/// file name.
pub fn marker_path(state_home: &Path, session_id: &str) -> Option<PathBuf> {
    let safe = !session_id.is_empty()
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    safe.then(|| state_home.join("work-tracker/stop").join(session_id))
}

/// Records that the reminder fired for this session.
pub fn write_marker(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    fs::write(path, b"").with_context(|| format!("failed to write {}", path.display()))
}

/// Whether the transcript shows a file-editing tool call or a `git commit`.
pub fn session_changed_files(transcript: &Path) -> Result<bool> {
    let file = fs::File::open(transcript)
        .with_context(|| format!("failed to open transcript {}", transcript.display()))?;
    for line in BufReader::new(file).lines() {
        let line = line?;
        // Skip the parse for the many lines that cannot hold a tool call.
        if !line.contains("\"tool_use\"") {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(content) = record["message"]["content"].as_array() else {
            continue;
        };
        if content
            .iter()
            .filter(|part| part["type"] == "tool_use")
            .any(changes_files)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn changes_files(tool_use: &Value) -> bool {
    let name = tool_use["name"].as_str().unwrap_or_default();
    if EDITING_TOOLS.contains(&name) {
        return true;
    }
    name == "Bash"
        && tool_use["input"]["command"]
            .as_str()
            .is_some_and(is_git_commit)
}

/// Matches `git commit` and `git -C DIR commit`, not `git log` or `git show`.
fn is_git_commit(command: &str) -> bool {
    command.lines().any(|line| {
        let words: Vec<&str> = line.split_whitespace().collect();
        words.iter().enumerate().any(|(index, word)| {
            *word == "git" && {
                let mut rest = words[index + 1..].iter();
                // Skip global options such as `-C DIR` or `-c key=value`.
                loop {
                    match rest.next() {
                        Some(&"-C" | &"-c") => {
                            rest.next();
                        }
                        Some(option) if option.starts_with('-') => {}
                        Some(&"commit") => break true,
                        _ => break false,
                    }
                }
            }
        })
    })
}

/// The user-visible reminder.
pub fn message(workdir: &str, actionable: usize) -> String {
    let noun = if actionable == 1 { "item" } else { "items" };
    format!(
        "Work Tracker: this session changed files in {workdir}, which has {actionable} actionable \
         Work {noun}, but recorded no History Entry. If the work moved any of them, record it with \
         `work-tracker note ID ...` or `work-tracker status ID ...`; if nothing changed, no note is \
         needed. (Shown once per session; set {OPT_OUT_VARIABLE}=off to disable.)"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn git_commit_detection_ignores_other_git_commands() {
        assert!(is_git_commit("git commit -m 'x'"));
        assert!(is_git_commit("cd repo && git add -A && git commit -q -F -"));
        assert!(is_git_commit("git -C /repo commit --amend"));
        assert!(is_git_commit("git -c user.name=x commit"));
        assert!(!is_git_commit("git log --oneline -1"));
        assert!(!is_git_commit("git show HEAD # commit"));
        assert!(!is_git_commit("echo commit"));
    }

    #[test]
    fn marker_path_rejects_unsafe_session_ids() {
        let home = Path::new("/state");
        assert_eq!(
            marker_path(home, "14c46d16-e2ef_x"),
            Some(PathBuf::from("/state/work-tracker/stop/14c46d16-e2ef_x"))
        );
        assert_eq!(marker_path(home, "../escape"), None);
        assert_eq!(marker_path(home, ""), None);
    }

    #[test]
    fn opt_out_accepts_common_false_values() {
        for value in ["0", "off", "FALSE", " no "] {
            assert!(opted_out(Some(value)), "{value}");
        }
        for value in [None, Some("1"), Some("on"), Some("")] {
            assert!(!opted_out(value), "{value:?}");
        }
    }

    #[test]
    fn input_treats_blank_fields_as_missing() {
        let input = StopInput::from_json(&json!({"session_id": " ", "stop_hook_active": true}));
        assert!(input.session_id.is_none());
        assert!(input.stop_hook_active);
    }
}
