//! A test-only stand-in for a project's stall binary. Cargo builds it for the
//! integration tests; it is not part of barn's release binary set.
//!
//! The fixture completes the `stall.start` handshake on the socket barn names
//! in `BARN_SOCKET`, then answers each `stall.health` request with a null
//! result, answers `stall.drain` the same way and exits, ignores other frames,
//! and exits at the end of the stream. It reads at most `MAX_FRAMES` frames,
//! waits at most `FRAME_TIMEOUT` for each, and stops at a line over
//! `MAX_LINE_BYTES` or without a newline.

use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::process::ExitCode;
use std::time::Duration;

use barn_stall::protocol::method::{STALL_DRAIN, STALL_HEALTH};
use barn_stall::{MAX_LINE_BYTES, from_env};
use serde_json::{Value, json};

/// Bound how many frames the fixture reads before it exits.
const MAX_FRAMES: usize = 1024;

/// Bound how long one frame read waits for bytes from barn.
const FRAME_TIMEOUT: Duration = Duration::from_secs(60);

/// The reply to `frame` and whether the fixture exits after sending it, or
/// `None` for a frame the fixture ignores.
fn reply(frame: &Value) -> Option<(Value, bool)> {
    let exit = match frame.get("method")?.as_str()? {
        STALL_HEALTH => false,
        STALL_DRAIN => true,
        _ => return None,
    };
    let id = frame.get("id").cloned().unwrap_or(Value::Null);

    Some((json!({"jsonrpc":"2.0","id":id,"result":null}), exit))
}

/// Whether `line` is a frame: newline-terminated and within the protocol's
/// `MAX_LINE_BYTES` cap.
const fn is_frame(line: &[u8]) -> bool {
    matches!(line.last(), Some(&b'\n')) && line.len() <= MAX_LINE_BYTES
}

/// The bytes of one complete frame, or `None` at a read error, the end of
/// the stream, or a line that is not a frame. The end of the stream leaves
/// `line` empty, which is not a frame.
fn frame(read: std::io::Result<usize>, line: Vec<u8>) -> Option<Vec<u8>> {
    read.ok()?;
    is_frame(&line).then_some(line)
}

fn main() -> ExitCode {
    let (mut reader, _state) = match from_env(BTreeMap::new()) {
        Ok(connected) => connected,
        Err(error) => {
            eprintln!("stall.start handshake failed: {error}");
            return ExitCode::FAILURE;
        }
    };

    if reader
        .get_mut()
        .set_read_timeout(Some(FRAME_TIMEOUT))
        .is_err()
    {
        eprintln!("could not set a frame read deadline");
        return ExitCode::FAILURE;
    }

    for _ in 0..MAX_FRAMES {
        let mut line = Vec::new();
        let read = reader.read_until(b'\n', &mut line);
        let Some(line) = frame(read, line) else {
            return ExitCode::SUCCESS;
        };

        let Ok(message) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        let Some((answer, exit)) = reply(&message) else {
            continue;
        };

        let Ok(mut text) = serde_json::to_string(&answer) else {
            eprintln!("could not encode the reply");
            return ExitCode::FAILURE;
        };
        text.push('\n');
        if reader.get_mut().write_all(text.as_bytes()).is_err() {
            eprintln!("could not write the reply");
            return ExitCode::FAILURE;
        }

        if exit {
            return ExitCode::SUCCESS;
        }
    }

    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_health_request_gets_a_null_result_and_the_fixture_stays() {
        let frame = json!({"jsonrpc":"2.0","id":7,"method":"stall.health"});

        assert_eq!(
            reply(&frame),
            Some((json!({"jsonrpc":"2.0","id":7,"result":null}), false))
        );
    }

    #[test]
    fn a_drain_request_gets_a_null_result_and_the_fixture_exits() {
        let frame = json!({"jsonrpc":"2.0","id":3,"method":"stall.drain"});

        assert_eq!(
            reply(&frame),
            Some((json!({"jsonrpc":"2.0","id":3,"result":null}), true))
        );
    }

    #[test]
    fn a_request_frame_is_ignored() {
        let frame = json!({"jsonrpc":"2.0","id":4,"method":"request","params":{}});

        assert_eq!(reply(&frame), None);
    }

    #[test]
    fn a_frame_without_a_method_is_ignored() {
        let frame = json!({"jsonrpc":"2.0","id":5,"result":null});

        assert_eq!(reply(&frame), None);
    }

    #[test]
    fn a_newline_terminated_line_at_the_cap_is_a_frame() {
        let mut line = vec![b'x'; MAX_LINE_BYTES];
        line[MAX_LINE_BYTES - 1] = b'\n';

        assert!(is_frame(&line));
    }

    #[test]
    fn a_newline_terminated_line_over_the_cap_is_not_a_frame() {
        let mut line = vec![b'x'; MAX_LINE_BYTES + 1];
        line[MAX_LINE_BYTES] = b'\n';

        assert!(!is_frame(&line));
    }

    #[test]
    fn a_line_without_a_newline_is_not_a_frame() {
        let line = vec![b'x'; MAX_LINE_BYTES];

        assert!(!is_frame(&line));
    }

    #[test]
    fn an_empty_line_is_not_a_frame() {
        assert!(!is_frame(b""));
    }

    #[test]
    fn a_short_newline_terminated_line_is_a_frame() {
        assert!(is_frame(b"{}\n"));
    }

    #[test]
    fn a_complete_read_yields_its_frame() {
        assert_eq!(frame(Ok(3), b"{}\n".to_vec()), Some(b"{}\n".to_vec()));
    }

    #[test]
    fn the_end_of_the_stream_yields_no_frame() {
        assert_eq!(frame(Ok(0), Vec::new()), None);
    }

    #[test]
    fn a_read_error_yields_no_frame() {
        assert_eq!(
            frame(Err(std::io::Error::other("closed")), b"{}\n".to_vec()),
            None
        );
    }

    #[test]
    fn a_line_without_a_newline_yields_no_frame() {
        assert_eq!(frame(Ok(2), b"{}".to_vec()), None);
    }
}
