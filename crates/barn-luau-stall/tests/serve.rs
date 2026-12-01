//! Fake-peer lifecycle tests: a stall answers over a socket pair, with no barn
//! process, no real listener and no spawned binary.

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder};
use std::io;
use std::io::ErrorKind;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use barn_luau::{Capabilities, Limits, Sandbox};
use barn_luau_stall::bridge::real_clock;
use barn_luau_stall::capabilities_for;
use barn_luau_stall::control::ControlBridge;
use barn_luau_stall::control::ControlCall;
use barn_luau_stall::serve::{MAX_IN_FLIGHT, ServeError, serve, serve_with_pending};
use barn_stall::client::into_parts;
use barn_stall::connect;
use barn_stall::protocol::deny::{
    BAD_FRAME, OVERSIZE_FRAME, OVERSIZE_REPLY, STALL_BUSY, STALL_DRAINING,
};
use barn_stall::{DENIED_CODE, MAX_LINE_BYTES, Outcome, Reply, protocol::DRAIN_DEADLINE_MS};
use serde_json::{Value, json};
use tack_protocol::wire::{PROTOCOL_VERSION, Reply as TackReply, ReplyError as TackReplyError};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::task::JoinHandle;
use tokio::time::Duration;

const FRAMES: &str = include_str!("../../barn-stall/fixtures/frames.jsonl");
const MEMORY_BYTES: usize = 16 * 1024 * 1024;
const CALL_MS: u64 = 1000;
/// Above the 500 ms drain deadline, so the engine cannot time out first.
const DRAIN_CALL_MS: u64 = 2000;
/// Short enough that an unbounded loop reaches the engine's deadline limit.
const LIMIT_CALL_MS: u64 = 100;
const WAIT: Duration = Duration::from_secs(2);
const MAX_ATTEMPTS: u32 = 16;

type BoxError = Box<dyn std::error::Error>;

/// The plugin answers every framed request in the shared fixture with the
/// fixture reply. The engine sees the call's input as the hook payload and
/// its name as a runnable name.
const PLUGIN: &str = r#"
local content = "buy milk"

return {
    name = "fixture",
    PreToolUse = function(payload, ctx)
        local command = payload.command
        if command == "git push" then
            return ctx.deny("push blocked")
        end
        if command == "echo hi" then
            return ctx.drop()
        end
        if command == "rm -rf /tmp/x" then
            error("the stall did not answer")
        end
        if command == "echo loop" then
            while true do end
        end
        return nil
    end,
    PostToolUse = function(payload, ctx)
        if payload.title == "Fix flaky test" then
            return ctx.rewrite({
                title = "Fix flaky test",
                labels = { "bug", "p1" },
            })
        end
        if payload.text == "hi" then
            return ctx.annotate({ chauffeurTriaged = true })
        end
        return nil
    end,
    on = {
        poll = function(ctx)
            return ctx.annotate({ repo = ctx.input.config.repo })
        end,
    },
    tools = {
        read = { name = "read", run = function() return content end },
        notes = { name = "notes", run = function() return content end },
        ["notes.read"] = {
            name = "notes.read",
            run = function() return content end,
        },
    },
}
"#;

/// A tool whose result fills the engine's output budget, making the framed
/// reply longer than one line can carry. The engine charges the two quotes
/// around the string, so the result stops two bytes short of the budget.
const BIG_PLUGIN: &str = r#"
return {
    name = "oversize",
    tools = {
        big = {
            name = "big",
            run = function()
                return string.rep("x", 8 * 1024 * 1024 - 2)
            end,
        },
    },
}
"#;

/// A plugin that declares one control need and uses the capability by a
/// computed context key.
const CONTROL_NEED_PLUGIN: &str = r#"
return {
    name = "control-need",
    needs = { "control.call.navigate" },
    PreToolUse = function(payload, ctx)
        return ctx.rewrite(ctx['con' .. 'trol'].call('navigate', { who = 'x' }))
    end,
    tools = {},
}
"#;

/// The same call from a plugin that declared no control need.
const CONTROL_NO_NEED_PLUGIN: &str = r#"
return {
    name = "control-no-need",
    PreToolUse = function(payload, ctx)
        return ctx.rewrite(ctx['con' .. 'trol'].call('navigate', { who = 'x' }))
    end,
    tools = {},
}
"#;

/// A plugin whose poll handler denies with the cursor it was given, so the
/// reply proves the frame's input reached `ctx.input`.
const POLL_CURSOR_PLUGIN: &str = r#"
return {
    name = "poll-cursor",
    PreToolUse = function(payload, ctx)
        return nil
    end,
    on = {
        poll = function(ctx)
            return ctx.deny(ctx.input.cursor)
        end,
    },
    tools = {},
}
"#;

/// A plugin with an `on` table that has no poll handler.
const ON_NO_POLL_PLUGIN: &str = r#"
return {
    name = "on-no-poll",
    on = {},
    tools = {},
}
"#;

/// The most serialised bytes a poll's input may carry.
const POLL_INPUT_CAP: usize = 64 * 1024;

/// A poll hook frame carrying `input` as its call input.
fn poll_frame(id: u64, input: &Value) -> String {
    json!({
        "type": "hook",
        "id": id,
        "version": 1,
        "hook": "poll",
        "call": { "tool": "sourcefed", "name": "github-issues", "input": input },
    })
    .to_string()
}

fn control_hook(id: u64) -> String {
    json!({
        "type": "hook",
        "id": id,
        "version": 1,
        "hook": "PreToolUse",
        "call": { "tool": "bash", "name": "run", "input": {} },
    })
    .to_string()
}

/// A scratch root created with exclusive, bounded retries and cleaned up on drop.
struct ScratchRoot {
    path: PathBuf,
}

impl ScratchRoot {
    fn new(label: &str) -> io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let pid = std::process::id() % 10_000_000;
        for attempt in 0..MAX_ATTEMPTS {
            let counter = NEXT.fetch_add(1, Ordering::Relaxed) % 10_000_000;
            let path =
                PathBuf::from("/tmp").join(format!("{label}-{pid:07}-{counter:07}-{attempt}"));
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            ErrorKind::AlreadyExists,
            "no free scratch root",
        ))
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct PluginFolder(ScratchRoot);

impl PluginFolder {
    fn new() -> Result<Self, io::Error> {
        Ok(Self(ScratchRoot::new("barn-luau-stall")?))
    }

    fn write(&self, name: &str, body: &str) -> Result<(), io::Error> {
        std::fs::write(self.0.path().join(name), body)
    }

    fn path(&self) -> &Path {
        self.0.path()
    }
}

struct Peer {
    wire: BufReader<UnixStream>,
    task: JoinHandle<Result<(), ServeError>>,
    _folder: PluginFolder,
}

fn peer() -> Result<Peer, BoxError> {
    peer_with(PLUGIN, CALL_MS)
}

fn peer_with(plugin: &str, call_ms: u64) -> Result<Peer, BoxError> {
    let folder = PluginFolder::new()?;
    folder.write("plugin.luau", plugin)?;
    let limits = Limits::new(MEMORY_BYTES, call_ms)?;
    let (bridge, control_rx) = ControlBridge::new();

    // The real stall reads the manifest once, then builds capabilities from
    // its declared needs. Do the same here so conformance tests exercise the
    // registration path rather than a fixture-only copy of it.
    let probe = Sandbox::new(folder.path(), limits, Capabilities::default(), real_clock())?;
    let manifest = probe.manifest()?;
    let needs = manifest
        .get("needs")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "manifest has no needs array"))?;
    let capabilities = capabilities_for(needs, bridge)?;
    let sandbox = Sandbox::new(folder.path(), limits, capabilities, real_clock())?;
    let (client, stall) = UnixStream::pair()?;

    Ok(Peer {
        wire: BufReader::new(client),
        task: tokio::spawn(serve(stall, sandbox, control_rx)),
        _folder: folder,
    })
}

impl Peer {
    async fn send(&mut self, frame: &str) -> Result<(), io::Error> {
        self.wire.write_all(format!("{frame}\n").as_bytes()).await
    }

    async fn read(&mut self) -> Result<String, BoxError> {
        let mut line = String::new();
        let _ = self.wire.read_line(&mut line).await?;

        if !line.ends_with('\n') {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "no reply line").into());
        }
        Ok(line)
    }

    async fn reply(&mut self) -> Result<Reply, BoxError> {
        Ok(serde_json::from_str(&self.read().await?)?)
    }

    async fn json(&mut self) -> Result<Value, BoxError> {
        Ok(serde_json::from_str(&self.read().await?)?)
    }
}

async fn finish(
    task: JoinHandle<Result<(), ServeError>>,
) -> Result<Result<(), ServeError>, BoxError> {
    Ok(tokio::time::timeout(WAIT, task).await??)
}

fn wires() -> Result<Vec<Value>, serde_json::Error> {
    FRAMES.lines().map(serde_json::from_str).collect()
}

/// Send the next hook, answer its second control call with `input`, and check
/// the stall rewrites with exactly that value.
async fn assert_next_hook_verdict(peer: &mut Peer, id: u64, input: Value) -> Result<(), BoxError> {
    peer.send(&control_hook(id)).await?;
    assert_eq!(
        serde_json::from_str::<Value>(&peer.read().await?)?,
        json!({
            "kind": "control",
            "id": 1,
            "version": PROTOCOL_VERSION,
            "call": "navigate",
            "input": { "who": "x" },
        })
    );
    let control = TackReply::Control {
        id: 1,
        version: PROTOCOL_VERSION,
        result: input.clone(),
    };
    peer.send(&serde_json::to_string(&control)?).await?;
    assert_eq!(
        peer.reply().await?,
        Reply::Hook {
            id,
            outcome: Outcome::Rewrite { input },
        }
    );
    Ok(())
}

#[tokio::test]
async fn every_fixture_pair_travels_through_serve() {
    let frames = wires().expect("fixture frames");
    assert_eq!(frames.len(), 20);
    let mut peer = peer().expect("a peer");

    for pair in frames.as_chunks::<2>().0 {
        // Pair 7 is the `stall_unavailable` deny for a worker that failed
        // before answering. `handle_request` returns a Reply for every engine
        // outcome and never panics, so this fake peer cannot lose a worker the
        // way barn does when a stall process dies.
        if pair[0]["id"] == 7 {
            continue;
        }

        let frame = serde_json::to_string(&pair[0]).expect("a request line");
        peer.send(&frame).await.expect("send one request");
        let expected: Reply = serde_json::from_value(pair[1].clone()).expect("the fixture reply");

        assert_eq!(
            peer.reply().await.expect("a reply"),
            expected,
            "request {frame}"
        );
    }

    drop(peer.wire);
    let outcome = finish(peer.task).await.expect("serve stops");
    assert!(matches!(outcome, Err(ServeError::Closed)));
}

#[tokio::test]
async fn health_replies_with_the_matching_id() {
    let mut peer = peer().expect("a peer");

    for id in [2, 21] {
        peer.send(&format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"stall.health\"}}"
        ))
        .await
        .expect("send health");

        assert_eq!(
            peer.json().await.expect("a health reply"),
            json!({"jsonrpc": "2.0", "id": id, "result": null})
        );
    }
}

#[tokio::test]
async fn drain_replies_null_and_stops_within_the_deadline() {
    let mut peer = peer().expect("a peer");
    peer.send("{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"stall.drain\"}")
        .await
        .expect("send drain");

    assert_eq!(
        peer.json().await.expect("a drain reply"),
        json!({"jsonrpc": "2.0", "id": 3, "result": null})
    );
    let outcome = tokio::time::timeout(Duration::from_millis(DRAIN_DEADLINE_MS), finish(peer.task))
        .await
        .expect("serve stops within the drain deadline")
        .expect("the serve task joins");
    assert!(outcome.is_ok(), "drain succeeds: {outcome:?}");
}

#[tokio::test]
async fn a_call_at_drain_finishes_or_gets_a_named_deny() {
    let mut peer = peer_with(PLUGIN, DRAIN_CALL_MS).expect("a peer");
    let request = json!({
        "type": "hook",
        "id": 99,
        "version": 1,
        "hook": "PreToolUse",
        "call": {
            "tool": "bash",
            "name": "run",
            "input": {"command": "echo loop"},
        },
    });
    peer.send(&request.to_string())
        .await
        .expect("send the call");
    peer.send("{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"stall.drain\"}")
        .await
        .expect("send drain");

    let reply = peer.reply().await.expect("the call's reply");
    assert_eq!(
        reply,
        Reply::Error {
            id: 99,
            error: STALL_DRAINING.into(),
            message: "in-flight call did not finish before the drain deadline".into(),
        }
    );
    assert_eq!(
        peer.json().await.expect("a drain reply"),
        json!({"jsonrpc": "2.0", "id": 3, "result": null})
    );

    let outcome = tokio::time::timeout(
        Duration::from_millis(DRAIN_DEADLINE_MS.saturating_mul(2)),
        finish(peer.task),
    )
    .await
    .expect("serve stops after the in-flight call")
    .expect("the serve task joins");
    assert!(outcome.is_ok(), "drain succeeds: {outcome:?}");
}

#[tokio::test]
async fn an_oversize_line_is_named() {
    let mut peer = peer().expect("a peer");
    peer.wire
        .write_all(&vec![b'x'; MAX_LINE_BYTES])
        .await
        .expect("write an unbounded line");

    let error = peer.json().await.expect("an oversize error line");
    assert_eq!(
        error,
        json!({
            "jsonrpc": "2.0",
            "id": Value::Null,
            "error": {
                "code": DENIED_CODE,
                "message": "denied",
                "data": {"reason": OVERSIZE_FRAME},
            },
        })
    );

    let outcome = finish(peer.task).await.expect("serve stops");
    assert!(matches!(outcome, Err(ServeError::Oversize)));
}

#[tokio::test]
async fn a_malformed_line_is_named() {
    let mut peer = peer().expect("a peer");
    peer.send("{\"type\":\"unknown\"}")
        .await
        .expect("send an unknown frame");

    let error = peer.json().await.expect("a malformed error line");
    assert_eq!(
        error,
        json!({
            "jsonrpc": "2.0",
            "id": Value::Null,
            "error": {
                "code": DENIED_CODE,
                "message": "denied",
                "data": {"reason": BAD_FRAME},
            },
        })
    );

    let outcome = finish(peer.task).await.expect("serve stops");
    assert!(matches!(outcome, Err(ServeError::Malformed(_))));
}

#[tokio::test]
async fn a_poll_over_serve_runs_on_poll_with_the_frame_input() {
    let mut peer = peer_with(POLL_CURSOR_PLUGIN, CALL_MS).expect("a peer");
    let input = json!({ "config": { "repo": "x/y" }, "cursor": "c1" });
    peer.send(&poll_frame(60, &input))
        .await
        .expect("send the poll");

    assert_eq!(
        peer.reply().await.expect("a reply"),
        Reply::Hook {
            id: 60,
            outcome: Outcome::Deny {
                reason: "c1".into(),
            },
        }
    );
}

#[tokio::test]
async fn a_poll_input_one_byte_over_the_cap_is_refused_as_input_limit_over_serve() {
    let mut peer = peer_with(POLL_CURSOR_PLUGIN, CALL_MS).expect("a peer");
    // `{"pad":""}` is ten bytes, so the padding makes the input one over the cap.
    let pad = POLL_INPUT_CAP.saturating_sub(9);
    let input = json!({ "pad": "x".repeat(pad) });
    assert_eq!(
        serde_json::to_vec(&input)
            .expect("the input serialises")
            .len(),
        POLL_INPUT_CAP.saturating_add(1)
    );
    peer.send(&poll_frame(61, &input))
        .await
        .expect("send the oversize poll");

    assert_eq!(
        peer.reply().await.expect("a reply"),
        Reply::Error {
            id: 61,
            error: "input_limit".into(),
            message: "poll input exceeds 65536 bytes".into(),
        }
    );

    // The refusal is an answer, not a failure: the stall keeps serving.
    peer.send(&control_hook(62))
        .await
        .expect("send a second request");

    assert_eq!(
        peer.reply().await.expect("a second reply"),
        Reply::Hook {
            id: 62,
            outcome: Outcome::Allow,
        }
    );
}

#[tokio::test]
async fn an_on_table_without_poll_is_refused_by_name_over_serve() {
    let mut peer = peer_with(ON_NO_POLL_PLUGIN, CALL_MS).expect("a peer");
    peer.send(&poll_frame(63, &json!({})))
        .await
        .expect("send the poll");

    assert_eq!(
        peer.reply().await.expect("a reply"),
        Reply::Error {
            id: 63,
            error: "invalid_result".into(),
            message: "on has no poll handler".into(),
        }
    );
}

#[tokio::test]
async fn a_poll_hook_with_a_missing_call_is_a_bad_frame_over_serve() {
    let mut peer = peer_with(POLL_CURSOR_PLUGIN, CALL_MS).expect("a peer");
    peer.send(&json!({ "type": "hook", "id": 3, "version": 1, "hook": "poll" }).to_string())
        .await
        .expect("send a poll with no call");

    assert_eq!(
        peer.json().await.expect("a malformed error line"),
        json!({
            "jsonrpc": "2.0",
            "id": Value::Null,
            "error": {
                "code": DENIED_CODE,
                "message": "denied",
                "data": {"reason": BAD_FRAME},
            },
        })
    );

    let outcome = finish(peer.task).await.expect("serve stops");
    assert!(matches!(outcome, Err(ServeError::Malformed(_))));
}

#[tokio::test]
async fn a_closed_peer_is_named() {
    let peer = peer().expect("a peer");
    drop(peer.wire);

    let outcome = finish(peer.task).await.expect("serve stops");
    assert!(matches!(outcome, Err(ServeError::Closed)));
}

#[tokio::test]
async fn a_call_over_its_deadline_is_named() {
    let mut peer = peer_with(PLUGIN, LIMIT_CALL_MS).expect("a peer");
    peer.send(
        &json!({
            "type": "hook",
            "id": 50,
            "version": 1,
            "hook": "PreToolUse",
            "call": {"tool": "bash", "name": "run", "input": {"command": "echo loop"}},
        })
        .to_string(),
    )
    .await
    .expect("send the call");

    assert_eq!(
        peer.reply().await.expect("a reply"),
        Reply::Error {
            id: 50,
            error: "limit".into(),
            message: "script deadline exceeded".into(),
        }
    );

    drop(peer.wire);
    let outcome = finish(peer.task).await.expect("serve stops");
    assert!(matches!(outcome, Err(ServeError::Closed)));
}

#[tokio::test]
async fn a_peer_closing_mid_line_is_named() {
    let mut peer = peer().expect("a peer");
    peer.wire
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":5,")
        .await
        .expect("write a partial line");

    drop(peer.wire);
    let outcome = finish(peer.task).await.expect("serve stops");
    assert!(matches!(outcome, Err(ServeError::Closed)));
}

#[tokio::test]
async fn health_is_answered_while_a_call_is_in_flight() {
    let mut peer = peer().expect("a peer");
    peer.send(
        &json!({
            "type": "hook",
            "id": 40,
            "version": 1,
            "hook": "PreToolUse",
            "call": {"tool": "bash", "name": "run", "input": {"command": "echo loop"}},
        })
        .to_string(),
    )
    .await
    .expect("send the long call");

    peer.wire
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":41,")
        .await
        .expect("write the first half of health");
    peer.wire
        .write_all(b"\"method\":\"stall.health\"}\n")
        .await
        .expect("write the rest of health");

    let health = tokio::time::timeout(Duration::from_secs(1), peer.json())
        .await
        .expect("health is answered while the call runs")
        .expect("a health reply");
    assert_eq!(health, json!({"jsonrpc": "2.0", "id": 41, "result": null}));

    drop(peer.wire);
    let outcome = finish(peer.task).await.expect("serve stops");
    assert!(matches!(outcome, Err(ServeError::Closed)));
}

#[tokio::test]
async fn a_call_past_the_in_flight_cap_is_busy() {
    let mut peer = peer().expect("a peer");
    let busy_id = u64::try_from(MAX_IN_FLIGHT).expect("the cap fits an id") + 1;

    for id in 1..=busy_id {
        let frame = json!({
            "type": "hook",
            "id": id,
            "version": 1,
            "hook": "PreToolUse",
            "call": {"tool": "bash", "name": "run", "input": {"command": "echo loop"}},
        });
        peer.send(&frame.to_string()).await.expect("send a call");
    }

    assert_eq!(
        peer.reply().await.expect("a reply"),
        Reply::Error {
            id: busy_id,
            error: STALL_BUSY.into(),
            message: "too many in-flight calls".into(),
        }
    );

    drop(peer.wire);
    let outcome = finish(peer.task).await.expect("serve stops");
    assert!(matches!(outcome, Err(ServeError::Closed)));
}

#[tokio::test]
async fn an_oversized_reply_is_denied_and_serving_continues() {
    let mut peer = peer_with(BIG_PLUGIN, CALL_MS).expect("a peer");
    peer.send(
        &json!({
            "type": "tool",
            "id": 60,
            "version": 1,
            "call": {"tool": "notes", "name": "big", "input": {}},
        })
        .to_string(),
    )
    .await
    .expect("send the tool call");

    assert_eq!(
        peer.reply().await.expect("a reply"),
        Reply::Error {
            id: 60,
            error: OVERSIZE_REPLY.into(),
            message: "the reply exceeds MAX_LINE_BYTES".into(),
        }
    );

    peer.send("{\"jsonrpc\":\"2.0\",\"id\":61,\"method\":\"stall.health\"}")
        .await
        .expect("send health after the deny");
    assert_eq!(
        peer.json().await.expect("a health reply"),
        json!({"jsonrpc": "2.0", "id": 61, "result": null})
    );

    drop(peer.wire);
    let outcome = finish(peer.task).await.expect("serve stops");
    assert!(matches!(outcome, Err(ServeError::Closed)));
}

#[tokio::test]
async fn a_declared_control_need_returns_the_exact_tack_result() {
    let mut peer = peer_with(CONTROL_NEED_PLUGIN, CALL_MS).expect("a peer");
    peer.send(&control_hook(70)).await.expect("send the hook");

    let request: Value = serde_json::from_str(&peer.read().await.expect("a control request line"))
        .expect("a JSON frame");
    assert_eq!(
        request,
        json!({
            "kind": "control",
            "id": 0,
            "version": PROTOCOL_VERSION,
            "call": "navigate",
            "input": { "who": "x" },
        })
    );

    let reply = TackReply::Control {
        id: 0,
        version: PROTOCOL_VERSION,
        result: json!({ "url": "https://example.test/x" }),
    };
    peer.send(&serde_json::to_string(&reply).expect("a control reply"))
        .await
        .expect("send the control reply");

    assert_eq!(
        peer.reply().await.expect("the verdict"),
        Reply::Hook {
            id: 70,
            outcome: Outcome::Rewrite {
                input: json!({ "url": "https://example.test/x" }),
            },
        }
    );

    drop(peer.wire);
    let outcome = finish(peer.task).await.expect("serve stops");
    assert!(matches!(outcome, Err(ServeError::Closed)));
}

#[tokio::test]
async fn an_undeclared_control_need_is_named_without_a_frame() {
    let mut peer = peer_with(CONTROL_NO_NEED_PLUGIN, CALL_MS).expect("a peer");
    peer.send(&control_hook(71)).await.expect("send the hook");

    assert_eq!(
        peer.reply().await.expect("the verdict"),
        Reply::Error {
            id: 71,
            error: "capability".into(),
            message: "capability control.call: no declared control need for navigate".into(),
        }
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), peer.read())
            .await
            .is_err(),
        "an undeclared need must not write a control frame"
    );

    drop(peer.wire);
    let outcome = finish(peer.task).await.expect("serve stops");
    assert!(matches!(outcome, Err(ServeError::Closed)));
}

#[tokio::test]
async fn a_named_tack_control_error_becomes_the_hook_error() {
    let mut peer = peer_with(CONTROL_NEED_PLUGIN, CALL_MS).expect("a peer");
    peer.send(&control_hook(72)).await.expect("send the hook");

    let request: Value = serde_json::from_str(&peer.read().await.expect("a control request line"))
        .expect("a JSON frame");
    assert_eq!(
        request,
        json!({
            "kind": "control",
            "id": 0,
            "version": PROTOCOL_VERSION,
            "call": "navigate",
            "input": { "who": "x" },
        })
    );

    let reply = TackReply::Error {
        id: 0,
        version: PROTOCOL_VERSION,
        error: TackReplyError::DaemonError,
        message: "navigate refused".to_owned(),
    };
    peer.send(&serde_json::to_string(&reply).expect("a control error"))
        .await
        .expect("send the control error");

    assert_eq!(
        peer.reply().await.expect("the verdict"),
        Reply::Error {
            id: 72,
            error: "capability".into(),
            message: "capability control.call: daemon_error: navigate refused".into(),
        }
    );

    drop(peer.wire);
    let outcome = finish(peer.task).await.expect("serve stops");
    assert!(matches!(outcome, Err(ServeError::Closed)));
}

#[tokio::test]
async fn a_control_reply_after_timeout_is_skipped_and_the_next_hook_is_served() {
    let mut peer = peer_with(CONTROL_NEED_PLUGIN, CALL_MS).expect("a peer");
    peer.send(&control_hook(73)).await.expect("send the hook");

    // The peer reads the request but does not answer, so the control call
    // reaches its deadline (CONTROL_TIMEOUT, below this hook's own budget).
    assert_eq!(
        serde_json::from_str::<Value>(&peer.read().await.expect("a control request line"))
            .expect("a JSON frame"),
        json!({
            "kind": "control",
            "id": 0,
            "version": PROTOCOL_VERSION,
            "call": "navigate",
            "input": { "who": "x" },
        })
    );

    assert_eq!(
        tokio::time::timeout(WAIT, peer.reply())
            .await
            .expect("the control call times out with a verdict")
            .expect("a verdict"),
        Reply::Error {
            id: 73,
            error: "capability".into(),
            message: "capability control.call: control call timed out".into(),
        }
    );

    // The peer's answer arrives after the pending call was already cleared.
    let late = TackReply::Control {
        id: 0,
        version: PROTOCOL_VERSION,
        result: json!({ "url": "https://example.test/late" }),
    };
    peer.send(&serde_json::to_string(&late).expect("a late control reply"))
        .await
        .expect("send the late control reply");

    // A real hook after that stale line still gets its exact verdict.
    peer.send(&control_hook(74))
        .await
        .expect("send the next hook");
    assert_eq!(
        serde_json::from_str::<Value>(&peer.read().await.expect("a control request line"))
            .expect("a JSON frame"),
        json!({
            "kind": "control",
            "id": 1,
            "version": PROTOCOL_VERSION,
            "call": "navigate",
            "input": { "who": "x" },
        })
    );
    let next = TackReply::Control {
        id: 1,
        version: PROTOCOL_VERSION,
        result: json!({ "url": "https://example.test/next" }),
    };
    peer.send(&serde_json::to_string(&next).expect("a control reply"))
        .await
        .expect("send the control reply");

    assert_eq!(
        peer.reply().await.expect("the next verdict"),
        Reply::Hook {
            id: 74,
            outcome: Outcome::Rewrite {
                input: json!({ "url": "https://example.test/next" }),
            },
        }
    );

    drop(peer.wire);
    let outcome = finish(peer.task).await.expect("serve stops");
    assert!(matches!(outcome, Err(ServeError::Closed)));
}

#[tokio::test]
async fn a_late_control_envelope_with_another_id_is_skipped_and_the_next_hook_is_served() {
    let mut peer = peer_with(CONTROL_NEED_PLUGIN, CALL_MS).expect("a peer");
    peer.send(&control_hook(75)).await.expect("send the hook");

    assert_eq!(
        serde_json::from_str::<Value>(&peer.read().await.expect("a control request line"))
            .expect("a JSON frame"),
        json!({
            "kind": "control",
            "id": 0,
            "version": PROTOCOL_VERSION,
            "call": "navigate",
            "input": { "who": "x" },
        })
    );
    let first = TackReply::Control {
        id: 0,
        version: PROTOCOL_VERSION,
        result: json!({ "url": "https://example.test/first" }),
    };
    peer.send(&serde_json::to_string(&first).expect("a control reply"))
        .await
        .expect("send the control reply");
    assert_eq!(
        peer.reply().await.expect("the verdict"),
        Reply::Hook {
            id: 75,
            outcome: Outcome::Rewrite {
                input: json!({ "url": "https://example.test/first" }),
            },
        }
    );

    // A second control envelope whose id no pending call is waiting for.
    let stray = TackReply::Control {
        id: 42,
        version: PROTOCOL_VERSION,
        result: json!({ "url": "https://example.test/stray" }),
    };
    peer.send(&serde_json::to_string(&stray).expect("a stray control line"))
        .await
        .expect("send the stray control line");

    let rewrite = json!({ "url": "https://example.test/second" });
    assert_next_hook_verdict(&mut peer, 76, rewrite)
        .await
        .expect("the next hook verdict");

    drop(peer.wire);
    let outcome = finish(peer.task).await.expect("serve stops");
    assert!(matches!(outcome, Err(ServeError::Closed)));
}

/// Build the serving sandbox exactly as `peer_with` does: probe the manifest,
/// then grant the capabilities the plugin declared needs for.
fn serving_fixture() -> Result<
    (
        PluginFolder,
        Sandbox,
        tokio::sync::mpsc::UnboundedReceiver<ControlCall>,
    ),
    BoxError,
> {
    let folder = PluginFolder::new()?;
    folder.write("plugin.luau", PLUGIN)?;
    let limits = Limits::new(MEMORY_BYTES, CALL_MS)?;
    let (bridge, control_rx) = ControlBridge::new();
    let probe = Sandbox::new(folder.path(), limits, Capabilities::default(), real_clock())?;
    let manifest = probe.manifest()?;
    let needs = manifest
        .get("needs")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "manifest has no needs array"))?;
    let capabilities = capabilities_for(needs, bridge)?;
    let sandbox = Sandbox::new(folder.path(), limits, capabilities, real_clock())?;
    Ok((folder, sandbox, control_rx))
}

#[tokio::test]
async fn a_reply_and_a_hook_frame_in_one_host_write_are_both_served() {
    let (folder, sandbox, control_rx) = serving_fixture().expect("the serving fixture");

    let socket_path = folder.path().join("stall.sock");
    let state = folder.path().to_string_lossy().into_owned();
    let listener = tokio::net::UnixListener::bind(&socket_path).expect("bind the socket");

    // The host answers `stall.start` and writes a hook frame in the same
    // write, so the frame is already in the kernel buffer when `connect` reads
    // the reply through its BufReader.
    let host = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept the stall");
        let mut reader = BufReader::new(&mut stream);
        let mut request = String::new();
        let _ = reader
            .read_line(&mut request)
            .await
            .expect("read the stall.start request");
        let request: Value = serde_json::from_str(&request).map_err(io::Error::other)?;
        assert_eq!(
            request["method"],
            json!("stall.start"),
            "not a start request"
        );
        let stream = reader.into_inner();

        let reply = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "state": state },
        })
        .to_string();
        let frame = FRAMES.lines().next().expect("the first fixture frame");
        let both = format!("{reply}\n{frame}\n");
        stream.write_all(both.as_bytes()).await?;

        let mut reply_reader = BufReader::new(stream);
        let mut line = String::new();
        let _ = tokio::time::timeout(WAIT, reply_reader.read_line(&mut line))
            .await
            .map_err(|_| io::Error::other("timed out waiting for the served reply"))??;
        Ok::<String, io::Error>(line)
    });

    let stall_socket = socket_path.clone();
    let (reader, _) =
        tokio::task::spawn_blocking(move || connect(&stall_socket, "token", BTreeMap::new()))
            .await
            .expect("the stall connects")
            .expect("the handshake succeeds");
    let (socket, pending) = into_parts(reader);
    let frame = FRAMES.lines().next().expect("the first fixture frame");
    assert_eq!(pending, format!("{frame}\n").as_bytes());
    socket.set_nonblocking(true).expect("set nonblocking");
    let stream = tokio::net::UnixStream::from_std(socket).expect("an async stream");
    let serve_task = tokio::spawn(serve_with_pending(stream, pending, sandbox, control_rx));

    let line = host
        .await
        .expect("the host task joins")
        .expect("a served reply");
    assert_eq!(
        line,
        "{\"type\":\"hook\",\"id\":1,\"outcome\":{\"deny\":{\"reason\":\"push blocked\"}}}\n"
    );
    serve_task.abort();
}

#[tokio::test]
async fn a_split_frame_is_served_from_buffered_bytes_then_the_socket() {
    let (folder, sandbox, control_rx) = serving_fixture().expect("the serving fixture");

    let socket_path = folder.path().join("stall.sock");
    let state = folder.path().to_string_lossy().into_owned();
    let listener = tokio::net::UnixListener::bind(&socket_path).expect("bind the socket");
    let (release, released) = tokio::sync::oneshot::channel::<()>();

    let frame = FRAMES.lines().next().expect("the first fixture frame");
    let midpoint = frame.len() / 2;
    let (first, second) = frame.split_at(midpoint);

    // The host writes only the first half of the frame with the reply, then
    // waits until `into_parts` has captured it before writing the second half.
    let host = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept the stall");
        let mut reader = BufReader::new(&mut stream);
        let mut request = String::new();
        let _ = reader
            .read_line(&mut request)
            .await
            .expect("read the stall.start request");
        let request: Value = serde_json::from_str(&request).map_err(io::Error::other)?;
        assert_eq!(
            request["method"],
            json!("stall.start"),
            "not a start request"
        );
        let stream = reader.into_inner();

        let reply = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "state": state },
        })
        .to_string();
        assert_eq!(format!("{first}{second}"), frame);

        stream
            .write_all(format!("{reply}\n{first}").as_bytes())
            .await?;
        released
            .await
            .expect("the host is released after the handshake");
        stream.write_all(format!("{second}\n").as_bytes()).await?;

        let mut reply_reader = BufReader::new(stream);
        let mut line = String::new();
        let _ = tokio::time::timeout(WAIT, reply_reader.read_line(&mut line))
            .await
            .map_err(|_| io::Error::other("timed out waiting for the served reply"))??;
        Ok::<String, io::Error>(line)
    });

    let stall_socket = socket_path.clone();
    let (reader, _) =
        tokio::task::spawn_blocking(move || connect(&stall_socket, "token", BTreeMap::new()))
            .await
            .expect("the stall connects")
            .expect("the handshake succeeds");
    let (socket, pending) = into_parts(reader);
    assert_eq!(pending, first.as_bytes());
    release.send(()).expect("the host waits for the handshake");
    socket.set_nonblocking(true).expect("set nonblocking");
    let stream = tokio::net::UnixStream::from_std(socket).expect("an async stream");
    let serve_task = tokio::spawn(serve_with_pending(stream, pending, sandbox, control_rx));

    let line = host
        .await
        .expect("the host task joins")
        .expect("a served reply");
    assert_eq!(
        line,
        "{\"type\":\"hook\",\"id\":1,\"outcome\":{\"deny\":{\"reason\":\"push blocked\"}}}\n"
    );
    serve_task.abort();
}
