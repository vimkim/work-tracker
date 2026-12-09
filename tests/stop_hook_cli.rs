use std::{
    fs,
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

use serde_json::{Value, json};
use tempfile::TempDir;

const SESSION: &str = "11111111-2222-3333-4444-555555555555";

struct Fixture {
    temp: TempDir,
    database: PathBuf,
    workdir: PathBuf,
    state: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let database = temp.path().join("tracker.db");
        let workdir = temp.path().join("project");
        let state = temp.path().join("state");
        fs::create_dir_all(&workdir).unwrap();
        Self {
            temp,
            database,
            workdir,
            state,
        }
    }

    /// The CLI with every session source cleared, so setup writes carry no session.
    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_work-tracker"));
        command
            .arg("--database")
            .arg(&self.database)
            .env("NO_COLOR", "1")
            .env("WORK_TRACKER_ACTOR", "stop-test")
            .env("XDG_STATE_HOME", &self.state)
            .env_remove("WORK_TRACKER_SESSION_ID")
            .env_remove("CODEX_THREAD_ID")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("WORK_TRACKER_STOP_CHECK");
        command
    }

    fn cli(&self, args: &[&str]) -> Output {
        let output = self.command().args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        output
    }

    fn add_actionable_item(&self) {
        let mut args = vec!["add", "Ongoing work", "--workdir"];
        args.push(self.workdir.to_str().unwrap());
        self.cli(&args);
    }

    /// A transcript holding one assistant tool call.
    fn transcript(&self, tool: &str, input: Value) -> PathBuf {
        let path = self.temp.path().join(format!("{tool}.jsonl"));
        let lines = [
            json!({"type": "user", "message": {"role": "user", "content": "go"}}),
            json!({"type": "assistant", "message": {"role": "assistant", "content": [
                {"type": "text", "text": "working"},
                {"type": "tool_use", "id": "t1", "name": tool, "input": input}
            ]}}),
        ];
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        fs::write(&path, text).unwrap();
        path
    }

    fn edit_transcript(&self) -> PathBuf {
        self.transcript(
            "Edit",
            json!({"file_path": "/x", "old_string": "a", "new_string": "b"}),
        )
    }

    fn stop_input(&self, transcript: &Path) -> Value {
        json!({
            "session_id": SESSION,
            "transcript_path": transcript,
            "cwd": self.workdir,
            "hook_event_name": "Stop",
            "stop_hook_active": false,
        })
    }

    fn hook(&self, input: &Value, env: &[(&str, &str)]) -> String {
        let mut command = self.command();
        command
            .args(["hook", "stop"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (name, value) in env {
            command.env(name, value);
        }
        let mut child = command.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "hook must always exit 0: {output:?}"
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn marker(&self) -> PathBuf {
        self.state.join("work-tracker/stop").join(SESSION)
    }
}

#[test]
fn reminds_once_when_an_editing_session_recorded_nothing() {
    let fixture = Fixture::new();
    fixture.add_actionable_item();
    let input = fixture.stop_input(&fixture.edit_transcript());

    let first = fixture.hook(&input, &[]);
    let message: Value = serde_json::from_str(&first).unwrap();
    let text = message["systemMessage"].as_str().unwrap();
    assert!(text.contains("1 actionable Work item"), "{text}");
    assert!(text.contains(fixture.workdir.to_str().unwrap()), "{text}");
    assert!(fixture.marker().exists());

    assert_eq!(
        fixture.hook(&input, &[]),
        "",
        "fires at most once per session"
    );
}

#[test]
fn a_git_commit_counts_as_changing_files() {
    let fixture = Fixture::new();
    fixture.add_actionable_item();
    let transcript = fixture.transcript(
        "Bash",
        json!({"command": "git -C repo commit -m 'x'", "description": "Commit"}),
    );
    assert!(
        fixture
            .hook(&fixture.stop_input(&transcript), &[])
            .contains("systemMessage")
    );
}

#[test]
fn stays_silent_once_the_session_wrote_history() {
    let fixture = Fixture::new();
    fixture.add_actionable_item();
    let note = fixture
        .command()
        .args(["note", "1", "progress"])
        .env("CLAUDE_CODE_SESSION_ID", SESSION)
        .output()
        .unwrap();
    assert!(note.status.success(), "{note:?}");

    let input = fixture.stop_input(&fixture.edit_transcript());
    assert_eq!(fixture.hook(&input, &[]), "");
    assert!(!fixture.marker().exists());
}

#[test]
fn stays_silent_without_edits_actionable_work_or_when_disabled() {
    let fixture = Fixture::new();
    let edits = fixture.edit_transcript();

    // No actionable Work Item in the cwd.
    assert_eq!(fixture.hook(&fixture.stop_input(&edits), &[]), "");

    fixture.add_actionable_item();
    // Read-only session.
    let read_only = fixture.transcript("Bash", json!({"command": "git log --oneline"}));
    assert_eq!(fixture.hook(&fixture.stop_input(&read_only), &[]), "");
    // A Stop hook already continued this turn.
    let mut active = fixture.stop_input(&edits);
    active["stop_hook_active"] = json!(true);
    assert_eq!(fixture.hook(&active, &[]), "");
    // Opted out, as for headless `claude -p` runs.
    let input = fixture.stop_input(&edits);
    assert_eq!(
        fixture.hook(&input, &[("WORK_TRACKER_STOP_CHECK", "off")]),
        ""
    );

    // None of the silent paths consumed the once-per-session marker.
    assert!(!fixture.marker().exists());
    assert!(fixture.hook(&input, &[]).contains("systemMessage"));
}

#[test]
fn bad_input_never_blocks_the_session() {
    let fixture = Fixture::new();
    fixture.add_actionable_item();
    let mut command = fixture.command();
    let output = command
        .args(["hook", "stop"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child.stdin.take().unwrap().write_all(b"not json")?;
            child.wait_with_output()
        })
        .unwrap();
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());

    // A missing transcript is an error reported on stderr, not a block.
    let input = fixture.stop_input(&fixture.temp.path().join("missing.jsonl"));
    assert_eq!(fixture.hook(&input, &[]), "");
}
