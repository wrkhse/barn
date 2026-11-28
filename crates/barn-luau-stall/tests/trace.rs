//! The trace line is checked through a child process because edition 2024
//! forbids changing environment variables in-process. The child sets
//! `BARN_TEST_TRACE`; the parent reads its stderr. Spawning a process can
//! affect the machine, so the parent test runs in CI only.

use std::process::{Command, Stdio};

const CHILD_MARKER: &str = "BARN_TRACE_CHILD";
const MESSAGE: &str = "probe marker";

#[test]
fn trace_child_emits_one_line() {
    if std::env::var_os(CHILD_MARKER).is_none() {
        return;
    }

    barn_luau_stall::serve::trace(|| MESSAGE.to_owned());
}

fn child_stderr(enabled: bool) -> std::io::Result<String> {
    let exe = std::env::current_exe()?;
    let mut command = Command::new(exe);
    command
        .arg("--exact")
        .arg("--nocapture")
        .arg("trace_child_emits_one_line")
        .env(CHILD_MARKER, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if enabled {
        command.env("BARN_TEST_TRACE", "1");
    } else {
        command.env_remove("BARN_TEST_TRACE");
    }

    let output = command.output()?;
    if !output.status.success() {
        let captured = String::from_utf8_lossy(&output.stderr);
        return Err(std::io::Error::other(format!(
            "the child failed: {captured}"
        )));
    }

    String::from_utf8(output.stderr).map_err(std::io::Error::other)
}

#[test]
fn trace_writes_a_stamped_line_only_when_enabled() {
    if std::env::var_os("CI").is_none() {
        return;
    }

    let stderr = child_stderr(true).expect("the enabled child runs");
    let lines: Vec<&str> = stderr.lines().collect();
    assert_eq!(lines.len(), 1, "the trace line is not stamped: {stderr:?}");
    let line = lines.first().expect("one line");
    let stamped = line.strip_prefix("STALL TRACE ").expect("the trace prefix");
    let timestamp = stamped
        .strip_suffix(" probe marker")
        .expect("the message and its separator");
    let first = timestamp.chars().next().expect("a timestamp is present");
    assert!(
        first.is_ascii_digit(),
        "the timestamp starts with a digit: {first:?}"
    );
    assert!(
        timestamp.chars().all(|c| !c.is_whitespace()),
        "the timestamp is one token: {timestamp:?}"
    );

    let stderr = child_stderr(false).expect("the disabled child runs");
    assert_eq!(stderr, "");
}
