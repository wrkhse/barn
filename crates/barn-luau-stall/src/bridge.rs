//! The bridge from barn's framed contract to the Luau sandbox.

use std::sync::Arc;
use std::time::Instant;

use barn_luau::api::{Invocation, Outcome as EngineOutcome};
use barn_luau::{Clock, EngineError, Sandbox};
use barn_stall::{Content, FRAMED_VERSION, Reply, Request};
use serde_json::{Value, json};

/// The machine name a frame with the wrong contract version gets.
const VERSION_ERROR: &str = "version_mismatch";

/// The name given to an engine variant this bridge does not know yet.
const UNKNOWN_ENGINE_ERROR: &str = "unknown_engine_error";

/// The verdict given to an engine outcome this bridge does not know yet.
const UNKNOWN_ENGINE_OUTCOME: &str = "unknown engine outcome";

/// The machine name a frame with a request type this bridge does not handle gets.
const UNSUPPORTED_REQUEST_ERROR: &str = "unsupported_request";

/// The message on a request type this bridge does not handle.
const UNSUPPORTED_REQUEST_MESSAGE: &str = "this stall does not handle that request type";

/// The hook a source's poll is delivered as.
const POLL_HOOK: &str = "poll";

/// The machine name a poll whose input is over [`MAX_POLL_INPUT_BYTES`] gets.
const INPUT_LIMIT: &str = "input_limit";

/// The most serialised bytes a poll's input may carry: 64 KiB.
const MAX_POLL_INPUT_BYTES: usize = 64 * 1024;

#[derive(Debug)]
struct MonotonicClock {
    origin: Instant,
}

impl Clock for MonotonicClock {
    fn micros(&self) -> u128 {
        self.origin.elapsed().as_micros()
    }
}

/// A monotonic microsecond clock for the sandbox's call deadlines.
#[must_use]
pub fn real_clock() -> Arc<dyn Clock> {
    Arc::new(MonotonicClock {
        origin: Instant::now(),
    })
}

/// Answer one framed request with the verdict or result from `sandbox`.
pub fn handle_request(sandbox: &Sandbox, request: Request) -> Reply {
    match request {
        Request::Hook {
            id,
            version,
            hook,
            call,
            ..
        } => {
            if let Some(reply) = version_reply(id, version) {
                return reply;
            }

            if let Some(reply) = poll_input_refusal(id, &hook, &call.input) {
                return reply;
            }

            let invocation = hook_invocation(hook, &call.tool, call.input);

            // `Sandbox` applies its own `call_deadline_ms` bound: main's
            // `Limits` cap production at 500 ms, while tests inject a longer
            // budget through their own `Limits`.
            match sandbox.hook(&invocation, u64::MAX) {
                Ok(outcome) => Reply::Hook {
                    id,
                    outcome: wire_outcome(outcome),
                },
                Err(error) => error_reply(id, &error),
            }
        }
        Request::Tool { id, version, call } => {
            if let Some(reply) = version_reply(id, version) {
                return reply;
            }

            // `Sandbox` applies its own `call_deadline_ms` bound: main's
            // `Limits` cap production at 500 ms, while tests inject a longer
            // budget through their own `Limits`.
            match sandbox
                .run(&call.name, &call.input, u64::MAX)
                .and_then(decode_tool_content)
            {
                Ok(text) => Reply::Tool {
                    id,
                    content: Content {
                        kind: "text".to_owned(),
                        text,
                    },
                },
                Err(error) => error_reply(id, &error),
            }
        }
        _ => Reply::Error {
            id: request.id(),
            error: UNSUPPORTED_REQUEST_ERROR.to_owned(),
            message: UNSUPPORTED_REQUEST_MESSAGE.to_owned(),
        },
    }
}

/// The invocation a hook request runs: the call's input is the payload.
///
/// A poll also sees that input as `ctx.input`; every other hook's context
/// carries the tool alone, so `ctx.input` stays unset for them.
fn hook_invocation(hook: String, tool: &str, input: Value) -> Invocation {
    let context = if hook == POLL_HOOK {
        json!({ "tool": tool, "input": input })
    } else {
        json!({ "tool": tool })
    };

    Invocation {
        hook,
        payload: input,
        context,
    }
}

fn decode_tool_content(value: Value) -> Result<String, EngineError> {
    match value {
        Value::String(text) => Ok(text),
        Value::Object(mut result) => {
            let content = result.remove("content").ok_or_else(|| {
                EngineError::InvalidResult("tool result needs content".to_owned())
            })?;

            if content.as_object().is_some_and(serde_json::Map::is_empty) {
                return Ok(String::new());
            }

            let items: Vec<Content> = serde_json::from_value(content).map_err(|error| {
                EngineError::InvalidResult(format!("invalid tool content: {error}"))
            })?;

            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                let Content { kind, text } = item;
                if kind != "text" {
                    return Err(EngineError::InvalidResult(format!(
                        "invalid tool content: kind {kind} is not text"
                    )));
                }
                parts.push(text);
            }

            Ok(parts.join("\n"))
        }
        _ => Err(EngineError::InvalidResult(
            "tool must return a string or a table".to_owned(),
        )),
    }
}

fn version_reply(id: u64, version: u32) -> Option<Reply> {
    (version != FRAMED_VERSION).then(|| Reply::Error {
        id,
        error: VERSION_ERROR.to_owned(),
        message: format!("expected framed version {FRAMED_VERSION}, got {version}"),
    })
}

/// The refusal for a poll whose serialised input is over the cap.
///
/// Only the poll hook is bounded; an input that cannot be serialised counts as
/// over the limit.
fn poll_input_refusal(id: u64, hook: &str, input: &Value) -> Option<Reply> {
    if hook != POLL_HOOK {
        return None;
    }

    let within_cap =
        serde_json::to_vec(input).is_ok_and(|bytes| bytes.len() <= MAX_POLL_INPUT_BYTES);

    (!within_cap).then(|| Reply::Error {
        id,
        error: INPUT_LIMIT.to_owned(),
        message: format!("poll input exceeds {MAX_POLL_INPUT_BYTES} bytes"),
    })
}

fn error_reply(id: u64, error: &EngineError) -> Reply {
    Reply::Error {
        id,
        error: error_name(error).to_owned(),
        message: error.to_string(),
    }
}

const fn error_name(error: &EngineError) -> &'static str {
    match error {
        EngineError::Load(_) => "load",
        EngineError::Script(_) => "script",
        EngineError::Capability { .. } => "capability",
        EngineError::Limit(_) => "limit",
        EngineError::UnknownTool(_) => "unknown_tool",
        EngineError::InvalidResult(_) => "invalid_result",
        EngineError::Poisoned => "poisoned",
        _ => UNKNOWN_ENGINE_ERROR,
    }
}

fn wire_outcome(outcome: EngineOutcome) -> barn_stall::Outcome {
    match outcome {
        EngineOutcome::Allow => barn_stall::Outcome::Allow,
        EngineOutcome::Deny { reason } => barn_stall::Outcome::Deny { reason },
        EngineOutcome::Rewrite { payload } => barn_stall::Outcome::Rewrite { input: payload },
        EngineOutcome::Annotate { fields } => barn_stall::Outcome::Annotate { fields },
        EngineOutcome::Drop => barn_stall::Outcome::Drop,
        _ => barn_stall::Outcome::Deny {
            reason: UNKNOWN_ENGINE_OUTCOME.to_owned(),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use barn_luau::api::Outcome as EngineOutcome;
    use barn_luau::{Capabilities, EngineError, LimitCause, Limits, LoadCause, Sandbox};
    use barn_stall::{Content, FRAMED_VERSION, Outcome, Reply, Request, ToolCall};
    use serde_json::{Map, Value, json};

    use super::*;

    const DEFAULT_MEMORY_BYTES: usize = 16 * 1024 * 1024;
    const DEFAULT_DEADLINE_MS: u64 = 100;
    const PLUGIN: &str = "return { name = 'bridge-test', tools = {} }";
    const HOOK_PLUGIN: &str = "return { name = 'bridge-hooks', PreToolUse = function(payload, ctx) return ctx.deny(ctx.tool .. ':' .. payload.command) end, tools = {} }";
    const TOOL_PLUGIN: &str = "return { name = 'bridge-tools', tools = { run = { name = 'run', run = function(input, ctx) return 'hello ' .. input.who end } } }";
    const PANIC_HOOK_PLUGIN: &str = "return { name = 'bridge-hook-version', PreToolUse = function() error('the hook must not run') end, tools = {} }";
    const GUARD_STATUS_PLUGIN: &str = "return { name = 'bridge-guard', tools = { guard_status = { name = 'guard_status', run = function(input, ctx) return { content = { { kind = 'text', text = 'guard_status: daemon ok' } } } end } } }";
    const TWO_ITEMS_PLUGIN: &str = "return { name = 'bridge-two', tools = { run = { name = 'run', run = function(input, ctx) return { content = { { kind = 'text', text = 'first' }, { kind = 'text', text = 'second' } } } end } } }";
    const NON_TEXT_PLUGIN: &str = "return { name = 'bridge-non-text', tools = { run = { name = 'run', run = function(input, ctx) return { content = { { kind = 'markdown', text = '# heading' } } } end } } }";
    const STRING_PLUGIN: &str = "return { name = 'bridge-string', tools = { run = { name = 'run', run = function(input, ctx) return 'plain text' end } } }";
    const EMPTY_CONTENT_PLUGIN: &str = "return { name = 'bridge-empty', tools = { run = { name = 'run', run = function(input, ctx) return { content = {} } end } } }";
    const MISSING_CONTENT_PLUGIN: &str = "return { name = 'bridge-missing', tools = { run = { name = 'run', run = function(input, ctx) return { other = 'value' } end } } }";
    const NUMBER_PLUGIN: &str = "return { name = 'bridge-number', tools = { run = { name = 'run', run = function(input, ctx) return 42 end } } }";
    const NON_STRING_TEXT_PLUGIN: &str = "return { name = 'bridge-non-string-text', tools = { run = { name = 'run', run = function(input, ctx) return { content = { { kind = 'text', text = 42 } } } end } } }";

    const POLL_PLUGIN: &str = "return { name = 'bridge-poll', on = { poll = function(ctx) return ctx.annotate({ repo = ctx.input.config.repo }) end }, tools = {} }";
    const ALLOW_POLL_PLUGIN: &str = "return { name = 'bridge-poll-allow', on = { poll = function(ctx) return ctx.allow() end }, tools = {} }";
    const TOP_LEVEL_POLL_PLUGIN: &str = "return { name = 'bridge-top-poll', poll = function(payload, ctx) return ctx.allow() end, tools = {} }";
    const ON_NO_POLL_PLUGIN: &str = "return { name = 'bridge-on-empty', on = {}, tools = {} }";
    const ON_NUMBER_PLUGIN: &str = "return { name = 'bridge-on-number', on = 7, tools = {} }";
    const POLL_NUMBER_PLUGIN: &str =
        "return { name = 'bridge-poll-number', on = { poll = 7 }, tools = {} }";
    const ON_AND_HOOK_PLUGIN: &str = "return { name = 'bridge-on-hooks', on = { poll = function(ctx) return ctx.allow() end }, PreToolUse = function(payload, ctx) return ctx.deny(ctx.tool .. ':' .. payload.command) end, tools = {} }";
    const NIL_HOOK_PLUGIN: &str = "return { name = 'bridge-nil-hook', PreToolUse = function(payload, ctx) return nil end, tools = {} }";
    const INPUT_PROBE_PLUGIN: &str = "return { name = 'bridge-input-probe', PreToolUse = function(payload, ctx) return ctx.deny(tostring(ctx.input == nil)) end, tools = {} }";

    /// The serialised bytes of a poll input around its padding: `{"pad":""}`.
    const POLL_INPUT_ENVELOPE: &str = "{\"pad\":\"\"}";

    /// The smallest poll input length the cap refuses.
    const OVER_CAP: usize = MAX_POLL_INPUT_BYTES + 1;

    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct Scratch {
        root: PathBuf,
    }

    impl Scratch {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "barn-luau-bridge-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&root).expect("create scratch folder");

            Self { root }
        }

        fn write(&self, name: &str, contents: &str) {
            std::fs::write(self.root.join(name), contents).expect("write plugin fixture");
        }

        fn path(&self) -> &Path {
            &self.root
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn tool_call() -> ToolCall {
        ToolCall {
            tool: "shell".to_owned(),
            name: "run".to_owned(),
            input: json!({ "command": "echo hi" }),
            session_id: None,
        }
    }

    fn fields() -> Map<String, Value> {
        std::iter::once(("chauffeurTriaged".to_owned(), json!(true))).collect()
    }

    fn fixture_sandbox(scratch: &Scratch, plugin: &str) -> Sandbox {
        scratch.write("plugin.luau", plugin);
        let limits = Limits::new(DEFAULT_MEMORY_BYTES, DEFAULT_DEADLINE_MS).expect("valid limits");

        Sandbox::new(
            scratch.path(),
            limits,
            Capabilities::default(),
            real_clock(),
        )
        .expect("fixture loads")
    }

    fn tool_request(id: u64, name: &str) -> Request {
        Request::Tool {
            id,
            version: FRAMED_VERSION,
            call: ToolCall {
                tool: "shell".to_owned(),
                name: name.to_owned(),
                input: json!({}),
                session_id: None,
            },
        }
    }

    /// A hook request for the `sourcefed` tool carrying `input` as its call input.
    fn hook_request(id: u64, hook: &str, input: Value) -> Request {
        Request::Hook {
            id,
            version: FRAMED_VERSION,
            hook: hook.to_owned(),
            call: ToolCall {
                tool: "sourcefed".to_owned(),
                name: "github-issues".to_owned(),
                input,
                session_id: None,
            },
            _meta: None,
        }
    }

    /// Load `plugin` in a fresh folder and answer `request` with it.
    fn answer(plugin: &str, request: Request) -> Reply {
        let scratch = Scratch::new();
        let sandbox = fixture_sandbox(&scratch, plugin);

        handle_request(&sandbox, request)
    }

    /// An input whose serialised JSON is exactly `len` bytes.
    fn poll_input(len: usize) -> Value {
        let pad = len
            .checked_sub(POLL_INPUT_ENVELOPE.len())
            .expect("the length fits the envelope");
        let input = json!({ "pad": "x".repeat(pad) });
        let bytes = serde_json::to_vec(&input).expect("the input serialises");

        assert_eq!(bytes.len(), len);

        input
    }

    fn invalid_result(id: u64, message: &str) -> Reply {
        Reply::Error {
            id,
            error: "invalid_result".to_owned(),
            message: message.to_owned(),
        }
    }

    fn input_limit(id: u64) -> Reply {
        Reply::Error {
            id,
            error: "input_limit".to_owned(),
            message: "poll input exceeds 65536 bytes".to_owned(),
        }
    }

    #[test]
    fn allow_maps_to_allow() {
        assert_eq!(wire_outcome(EngineOutcome::Allow), Outcome::Allow);
    }

    #[test]
    fn deny_maps_its_reason_unchanged() {
        let deny = EngineOutcome::Deny {
            reason: "push blocked".to_owned(),
        };

        assert_eq!(
            wire_outcome(deny),
            Outcome::Deny {
                reason: "push blocked".to_owned()
            }
        );
    }

    #[test]
    fn rewrite_renames_payload_to_input() {
        let payload = json!({ "command": "git push --dry-run" });
        let rewrite = EngineOutcome::Rewrite {
            payload: payload.clone(),
        };

        assert_eq!(wire_outcome(rewrite), Outcome::Rewrite { input: payload });
    }

    #[test]
    fn annotate_keeps_its_fields() {
        let annotate = EngineOutcome::Annotate { fields: fields() };

        assert_eq!(
            wire_outcome(annotate),
            Outcome::Annotate { fields: fields() }
        );
    }

    #[test]
    fn drop_maps_to_drop() {
        assert_eq!(wire_outcome(EngineOutcome::Drop), Outcome::Drop);
    }

    #[test]
    fn a_load_error_has_its_own_name() {
        let error = EngineError::Load(LoadCause::Message("load fail".to_owned()));

        assert_eq!(error_name(&error), "load");
        assert_eq!(
            error_reply(1, &error),
            Reply::Error {
                id: 1,
                error: "load".to_owned(),
                message: "load fail".to_owned(),
            }
        );
    }

    #[test]
    fn a_script_error_has_its_own_name() {
        let error = EngineError::Script("script fail".to_owned());

        assert_eq!(error_name(&error), "script");
        assert_eq!(
            error_reply(2, &error),
            Reply::Error {
                id: 2,
                error: "script".to_owned(),
                message: "script fail".to_owned(),
            }
        );
    }

    #[test]
    fn a_capability_error_has_its_own_name() {
        let error = EngineError::Capability {
            name: "lookup".to_owned(),
            reason: "not found".to_owned(),
        };

        assert_eq!(error_name(&error), "capability");
        assert_eq!(
            error_reply(3, &error),
            Reply::Error {
                id: 3,
                error: "capability".to_owned(),
                message: "capability lookup: not found".to_owned(),
            }
        );
    }

    #[test]
    fn a_limit_error_has_its_own_name() {
        let error = EngineError::Limit(LimitCause::Deadline);

        assert_eq!(error_name(&error), "limit");
        assert_eq!(
            error_reply(4, &error),
            Reply::Error {
                id: 4,
                error: "limit".to_owned(),
                message: "script deadline exceeded".to_owned(),
            }
        );
    }

    #[test]
    fn an_unknown_tool_error_has_its_own_name() {
        let error = EngineError::UnknownTool("nope".to_owned());

        assert_eq!(error_name(&error), "unknown_tool");
        assert_eq!(
            error_reply(5, &error),
            Reply::Error {
                id: 5,
                error: "unknown_tool".to_owned(),
                message: "unknown tool: nope".to_owned(),
            }
        );
    }

    #[test]
    fn an_invalid_result_error_has_its_own_name() {
        let error = EngineError::InvalidResult("bad result".to_owned());

        assert_eq!(error_name(&error), "invalid_result");
        assert_eq!(
            error_reply(6, &error),
            Reply::Error {
                id: 6,
                error: "invalid_result".to_owned(),
                message: "bad result".to_owned(),
            }
        );
    }

    #[test]
    fn a_poisoned_error_has_its_own_name() {
        let error = EngineError::Poisoned;

        assert_eq!(error_name(&error), "poisoned");
        assert_eq!(
            error_reply(7, &error),
            Reply::Error {
                id: 7,
                error: "poisoned".to_owned(),
                message: "engine call lock poisoned".to_owned(),
            }
        );
    }

    #[test]
    fn a_wrong_version_is_answered_before_the_sandbox_runs() {
        let scratch = Scratch::new();
        scratch.write("plugin.luau", PLUGIN);
        let limits = Limits::new(DEFAULT_MEMORY_BYTES, DEFAULT_DEADLINE_MS).expect("valid limits");
        let sandbox = Sandbox::new(
            scratch.path(),
            limits,
            Capabilities::default(),
            real_clock(),
        )
        .expect("fixture loads");
        let request = Request::Tool {
            id: 8,
            version: FRAMED_VERSION.wrapping_add(1),
            call: tool_call(),
        };

        assert_eq!(
            handle_request(&sandbox, request),
            Reply::Error {
                id: 8,
                error: "version_mismatch".to_owned(),
                message: "expected framed version 1, got 2".to_owned(),
            }
        );
    }

    #[test]
    fn the_real_clock_advances_in_microseconds() {
        let clock = real_clock();
        let start = Instant::now();
        let earlier = clock.micros();

        while start.elapsed() < Duration::from_millis(5) {
            std::hint::spin_loop();
        }

        let later = clock.micros();
        let wall_micros = start.elapsed().as_micros();

        assert!(later > earlier, "a busy wait must advance the clock");
        // The wall bracket starts before the first clock read and ends after
        // the last, so scheduler preemption between the reads is counted on
        // both sides. The clock shares its source with Instant, so its
        // microsecond delta tracks the measured wall delta. A generous 4x
        // band tolerates jitter, but a zero, millisecond or nanosecond clock
        // reporting micros cannot land inside it.
        let clock_delta = later.saturating_sub(earlier);
        let lower = wall_micros / 4;
        let upper = wall_micros.saturating_mul(4);
        assert!(
            (lower..=upper).contains(&clock_delta),
            "a {wall_micros} us busy wait must advance the clock within {lower}..={upper} micros, got {clock_delta}"
        );
    }

    #[test]
    fn a_hook_request_maps_the_verdict_from_the_plugin() {
        let scratch = Scratch::new();
        let sandbox = fixture_sandbox(&scratch, HOOK_PLUGIN);
        let request = Request::Hook {
            id: 10,
            version: FRAMED_VERSION,
            hook: "PreToolUse".to_owned(),
            call: tool_call(),
            _meta: None,
        };

        assert_eq!(
            handle_request(&sandbox, request),
            Reply::Hook {
                id: 10,
                outcome: Outcome::Deny {
                    reason: "shell:echo hi".to_owned(),
                },
            }
        );
    }

    #[test]
    fn a_tool_request_maps_the_runnable_result_to_text_content() {
        let scratch = Scratch::new();
        let sandbox = fixture_sandbox(&scratch, TOOL_PLUGIN);
        let request = Request::Tool {
            id: 11,
            version: FRAMED_VERSION,
            call: ToolCall {
                tool: "shell".to_owned(),
                name: "run".to_owned(),
                input: json!({ "who": "world" }),
                session_id: None,
            },
        };

        assert_eq!(
            handle_request(&sandbox, request),
            Reply::Tool {
                id: 11,
                content: Content {
                    kind: "text".to_owned(),
                    text: "hello world".to_owned(),
                },
            }
        );
    }

    #[test]
    fn a_hook_with_a_wrong_version_is_answered_before_the_sandbox_runs() {
        let scratch = Scratch::new();
        let sandbox = fixture_sandbox(&scratch, PANIC_HOOK_PLUGIN);
        let request = Request::Hook {
            id: 12,
            version: FRAMED_VERSION.wrapping_add(1),
            hook: "PreToolUse".to_owned(),
            call: tool_call(),
            _meta: None,
        };

        assert_eq!(
            handle_request(&sandbox, request),
            Reply::Error {
                id: 12,
                error: "version_mismatch".to_owned(),
                message: "expected framed version 1, got 2".to_owned(),
            }
        );
    }

    #[test]
    fn a_guard_status_content_table_yields_its_exact_text() {
        let scratch = Scratch::new();
        let sandbox = fixture_sandbox(&scratch, GUARD_STATUS_PLUGIN);
        let request = tool_request(20, "guard_status");

        assert_eq!(
            handle_request(&sandbox, request),
            Reply::Tool {
                id: 20,
                content: Content {
                    kind: "text".to_owned(),
                    text: "guard_status: daemon ok".to_owned(),
                },
            }
        );
    }

    #[test]
    fn two_text_items_join_in_order_with_a_newline() {
        let scratch = Scratch::new();
        let sandbox = fixture_sandbox(&scratch, TWO_ITEMS_PLUGIN);
        let request = tool_request(21, "run");

        assert_eq!(
            handle_request(&sandbox, request),
            Reply::Tool {
                id: 21,
                content: Content {
                    kind: "text".to_owned(),
                    text: "first\nsecond".to_owned(),
                },
            }
        );
    }

    #[test]
    fn a_non_text_kind_is_rejected_without_stringifying_the_table() {
        let scratch = Scratch::new();
        let sandbox = fixture_sandbox(&scratch, NON_TEXT_PLUGIN);
        let request = tool_request(22, "run");

        assert_eq!(
            handle_request(&sandbox, request),
            Reply::Error {
                id: 22,
                error: "invalid_result".to_owned(),
                message: "invalid tool content: kind markdown is not text".to_owned(),
            }
        );
    }

    #[test]
    fn a_plain_string_result_is_the_text() {
        let scratch = Scratch::new();
        let sandbox = fixture_sandbox(&scratch, STRING_PLUGIN);
        let request = tool_request(23, "run");

        assert_eq!(
            handle_request(&sandbox, request),
            Reply::Tool {
                id: 23,
                content: Content {
                    kind: "text".to_owned(),
                    text: "plain text".to_owned(),
                },
            }
        );
    }

    #[test]
    fn an_empty_content_list_yields_empty_text() {
        let scratch = Scratch::new();
        let sandbox = fixture_sandbox(&scratch, EMPTY_CONTENT_PLUGIN);
        let request = tool_request(24, "run");

        assert_eq!(
            handle_request(&sandbox, request),
            Reply::Tool {
                id: 24,
                content: Content {
                    kind: "text".to_owned(),
                    text: String::new(),
                },
            }
        );
    }

    #[test]
    fn missing_content_and_a_non_table_result_are_invalid() {
        let missing = Scratch::new();
        let sandbox = fixture_sandbox(&missing, MISSING_CONTENT_PLUGIN);
        let request = tool_request(25, "run");

        assert_eq!(
            handle_request(&sandbox, request),
            Reply::Error {
                id: 25,
                error: "invalid_result".to_owned(),
                message: "tool result needs content".to_owned(),
            }
        );

        let number = Scratch::new();
        let sandbox = fixture_sandbox(&number, NUMBER_PLUGIN);
        let request = tool_request(26, "run");

        assert_eq!(
            handle_request(&sandbox, request),
            Reply::Error {
                id: 26,
                error: "invalid_result".to_owned(),
                message: "tool must return a string or a table".to_owned(),
            }
        );
    }

    #[test]
    fn a_non_string_text_is_rejected_by_deserialization() {
        let scratch = Scratch::new();
        let sandbox = fixture_sandbox(&scratch, NON_STRING_TEXT_PLUGIN);
        let request = tool_request(27, "run");

        assert!(matches!(
            handle_request(&sandbox, request),
            Reply::Error { error, .. } if error == "invalid_result"
        ));
    }

    #[test]
    fn a_poll_request_runs_on_poll_and_sees_the_input_on_ctx() {
        let input = json!({ "config": { "repo": "x/y" }, "cursor": null });
        let expected = std::iter::once(("repo".to_owned(), json!("x/y"))).collect();

        assert_eq!(
            answer(POLL_PLUGIN, hook_request(30, "poll", input)),
            Reply::Hook {
                id: 30,
                outcome: Outcome::Annotate { fields: expected },
            }
        );
    }

    #[test]
    fn an_on_table_without_poll_is_refused_by_name() {
        assert_eq!(
            answer(ON_NO_POLL_PLUGIN, hook_request(31, "poll", json!({}))),
            invalid_result(31, "on has no poll handler")
        );
    }

    #[test]
    fn an_on_that_is_not_a_table_is_refused_by_name() {
        assert_eq!(
            answer(ON_NUMBER_PLUGIN, hook_request(32, "poll", json!({}))),
            invalid_result(32, "on must be a table")
        );
    }

    #[test]
    fn an_on_poll_that_is_not_a_function_is_refused_by_name() {
        assert_eq!(
            answer(POLL_NUMBER_PLUGIN, hook_request(33, "poll", json!({}))),
            invalid_result(33, "on.poll must be a function")
        );
    }

    #[test]
    fn a_top_level_hook_still_runs_beside_an_on_table() {
        let request = hook_request(34, "PreToolUse", json!({ "command": "echo hi" }));

        assert_eq!(
            answer(ON_AND_HOOK_PLUGIN, request),
            Reply::Hook {
                id: 34,
                outcome: Outcome::Deny {
                    reason: "sourcefed:echo hi".to_owned(),
                },
            }
        );
    }

    #[test]
    fn a_hook_named_on_is_refused_as_reserved() {
        assert_eq!(
            answer(POLL_PLUGIN, hook_request(35, "on", json!({}))),
            invalid_result(35, "reserved hook name: on")
        );
    }

    #[test]
    fn a_poll_input_exactly_at_the_cap_is_run() {
        let request = hook_request(36, "poll", poll_input(MAX_POLL_INPUT_BYTES));

        assert_eq!(
            answer(ALLOW_POLL_PLUGIN, request),
            Reply::Hook {
                id: 36,
                outcome: Outcome::Allow,
            }
        );
    }

    #[test]
    fn a_poll_input_one_byte_over_the_cap_is_refused() {
        let request = hook_request(37, "poll", poll_input(OVER_CAP));

        assert_eq!(answer(ALLOW_POLL_PLUGIN, request), input_limit(37));
    }

    #[test]
    fn the_input_cap_does_not_apply_to_other_hooks() {
        let request = hook_request(38, "PreToolUse", poll_input(OVER_CAP));

        assert_eq!(
            answer(NIL_HOOK_PLUGIN, request),
            Reply::Hook {
                id: 38,
                outcome: Outcome::Allow,
            }
        );
    }

    #[test]
    fn the_version_is_checked_before_the_poll_input_cap() {
        let request = Request::Hook {
            id: 39,
            version: FRAMED_VERSION.wrapping_add(1),
            hook: "poll".to_owned(),
            call: ToolCall {
                tool: "sourcefed".to_owned(),
                name: "github-issues".to_owned(),
                input: poll_input(OVER_CAP),
                session_id: None,
            },
            _meta: None,
        };

        assert_eq!(
            answer(ALLOW_POLL_PLUGIN, request),
            Reply::Error {
                id: 39,
                error: "version_mismatch".to_owned(),
                message: "expected framed version 1, got 2".to_owned(),
            }
        );
    }

    #[test]
    fn a_non_poll_handler_does_not_see_the_input_on_ctx() {
        let request = hook_request(40, "PreToolUse", json!({ "command": "echo hi" }));

        assert_eq!(
            answer(INPUT_PROBE_PLUGIN, request),
            Reply::Hook {
                id: 40,
                outcome: Outcome::Deny {
                    reason: "true".to_owned(),
                },
            }
        );
    }

    #[test]
    fn a_poll_to_a_plugin_without_poll_is_refused_by_name() {
        assert_eq!(
            answer(PLUGIN, hook_request(41, "poll", json!({}))),
            invalid_result(41, "plugin has no poll handler")
        );
    }

    #[test]
    fn a_top_level_poll_is_refused_as_not_under_on() {
        assert_eq!(
            answer(TOP_LEVEL_POLL_PLUGIN, hook_request(42, "poll", json!({}))),
            invalid_result(42, "poll must be under on")
        );
    }

    #[test]
    fn unknown_engine_names_are_stable() {
        assert_eq!(UNKNOWN_ENGINE_ERROR, "unknown_engine_error");
        assert_eq!(UNKNOWN_ENGINE_OUTCOME, "unknown engine outcome");
    }
}
