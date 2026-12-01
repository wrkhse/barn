//! The shared frames are the contract tack and a stall build against.
//! Every line in `fixtures/frames.jsonl` is read here and round-tripped through
//! its type, so a changed field or tag fails these tests.

use std::collections::BTreeSet;

use barn_stall::{Content, FRAMED_VERSION, Meta, Outcome, Reply, Request, ToolCall};
use serde_json::Value;

const FRAMES: &str = include_str!("../fixtures/frames.jsonl");
const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

fn wires() -> Option<Vec<Value>> {
    FRAMES
        .lines()
        .map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn requests() -> Option<Vec<Request>> {
    wires()?
        .into_iter()
        .step_by(2)
        .map(|wire| serde_json::from_value(wire).ok())
        .collect()
}

fn replies() -> Option<Vec<Reply>> {
    wires()?
        .into_iter()
        .skip(1)
        .step_by(2)
        .map(|wire| serde_json::from_value(wire).ok())
        .collect()
}

/// Every fixture line is a request followed by its reply.
#[test]
fn every_fixture_line_round_trips() {
    let wires = wires().expect("fixture frames");
    assert_eq!(wires.len(), 20);

    for (index, wire) in wires.iter().enumerate() {
        if index % 2 == 0 {
            let req: Request = serde_json::from_value(wire.clone()).expect("req");
            let back = serde_json::to_value(req).expect("serialise");
            assert_eq!(&back, wire);
        } else {
            let rep: Reply = serde_json::from_value(wire.clone()).expect("rep");
            let back = serde_json::to_value(rep).expect("serialise");
            assert_eq!(&back, wire);
        }
    }
}

/// A hook answer names its decision, and repeats the request's id.
#[test]
fn the_denied_call_answers_with_a_deny_reason() {
    let requests = requests().expect("request frames");
    let replies = replies().expect("reply frames");

    let Request::Hook { id, hook, call, .. } = &requests[0] else {
        panic!("the denied frame is a hook request");
    };
    let Reply::Hook {
        id: reply_id,
        outcome,
    } = &replies[0]
    else {
        panic!("the denial is a hook reply");
    };
    let Outcome::Deny { reason } = outcome else {
        panic!("the denial carries a reason");
    };

    assert_eq!(hook, "PreToolUse");
    assert_eq!(call.tool, "bash");
    assert_eq!(call.input, serde_json::json!({"command": "git push"}));
    assert_eq!(reply_id, id);
    assert_eq!(reason.as_str(), "push blocked");
}

/// The rewrite request names a tool and carries trace context and the version.
#[test]
fn the_rewrite_request_carries_trace_context() {
    let requests = requests().expect("request frames");
    let Request::Hook {
        id,
        version,
        call,
        _meta: meta,
        ..
    } = &requests[1]
    else {
        panic!("the rewrite frame is a hook request");
    };

    assert_eq!(*id, 2);
    assert_eq!(*version, FRAMED_VERSION);
    assert_eq!(call.tool, "github");
    assert_eq!(call.name, "create_issue");
    assert_eq!(call.input, serde_json::json!({"title": "Fix flaky test"}));

    let meta = meta.as_ref().expect("the rewrite request carries meta");
    assert_eq!(
        *meta,
        Meta {
            traceparent: Some(TRACEPARENT.to_owned()),
            tracestate: Some("congo=t61rcWkgMzE".to_owned()),
        }
    );
}

/// A trace parent travels alone without a trace state.
#[test]
fn a_hook_with_only_a_traceparent_keeps_it() {
    let requests = requests().expect("request frames");
    let Request::Hook { _meta: meta, .. } = &requests[7] else {
        panic!("the trace-parent frame is a hook request");
    };

    let meta = meta.as_ref().expect("the trace-parent frame carries meta");
    assert_eq!(meta.traceparent.as_deref(), Some(TRACEPARENT));
    assert_eq!(meta.tracestate, None);
}

/// A trace state travels alone without a trace parent.
#[test]
fn a_hook_with_only_a_tracestate_keeps_it() {
    let requests = requests().expect("request frames");
    let Request::Hook { _meta: meta, .. } = &requests[8] else {
        panic!("the trace-state frame is a hook request");
    };

    let meta = meta.as_ref().expect("the trace-state frame carries meta");
    assert_eq!(meta.traceparent, None);
    assert_eq!(meta.tracestate.as_deref(), Some("congo=t61rcWkgMzE"));
}

#[test]
fn the_rewrite_pair_carries_the_replacement_input() {
    let replies = replies().expect("reply frames");
    let Reply::Hook { id, outcome } = &replies[1] else {
        panic!("the rewrite is a hook reply");
    };
    let Outcome::Rewrite { input } = outcome else {
        panic!("the rewrite carries an input");
    };

    assert_eq!(*id, 2);
    let expected = serde_json::json!({
        "title": "Fix flaky test",
        "labels": ["bug", "p1"]
    });
    assert_eq!(input, &expected);
}

#[test]
fn the_allowed_call_answers_with_allow() {
    let requests = requests().expect("request frames");
    let replies = replies().expect("reply frames");

    let Request::Hook { id, hook, .. } = &requests[2] else {
        panic!("the allowed frame is a hook request");
    };
    let Reply::Hook {
        id: reply_id,
        outcome,
    } = &replies[2]
    else {
        panic!("the allowance is a hook reply");
    };

    assert_eq!(hook, "PreToolUse");
    assert_eq!(*id, 3);
    assert_eq!(reply_id, id);
    assert_eq!(outcome, &Outcome::Allow);
}

#[test]
fn the_annotated_call_carries_fields() {
    let requests = requests().expect("request frames");
    let replies = replies().expect("reply frames");

    let Request::Hook { id, hook, .. } = &requests[3] else {
        panic!("the annotated frame is a hook request");
    };
    let Reply::Hook {
        id: reply_id,
        outcome,
    } = &replies[3]
    else {
        panic!("the annotation is a hook reply");
    };
    let Outcome::Annotate { fields } = outcome else {
        panic!("the annotation carries fields");
    };

    assert_eq!(hook, "PostToolUse");
    assert_eq!(*id, 4);
    assert_eq!(reply_id, id);
    let expected = serde_json::json!({"chauffeurTriaged": true});
    assert_eq!(fields, expected.as_object().expect("a JSON object"));
}

#[test]
fn the_dropped_call_answers_with_drop() {
    let requests = requests().expect("request frames");
    let replies = replies().expect("reply frames");

    let Request::Hook { id, hook, .. } = &requests[4] else {
        panic!("the dropped frame is a hook request");
    };
    let Reply::Hook {
        id: reply_id,
        outcome,
    } = &replies[4]
    else {
        panic!("the drop is a hook reply");
    };

    assert_eq!(hook, "PreToolUse");
    assert_eq!(*id, 5);
    assert_eq!(reply_id, id);
    assert_eq!(outcome, &Outcome::Drop);
}

/// A tool request answers with content, not a verdict.
#[test]
fn the_tool_pair_carries_content() {
    let requests = requests().expect("request frames");
    let replies = replies().expect("reply frames");

    let Request::Tool { id, call, .. } = &requests[5] else {
        panic!("the tool frame is a tool request");
    };
    let Reply::Tool {
        id: reply_id,
        content,
    } = &replies[5]
    else {
        panic!("the tool answer is a tool reply");
    };

    assert_eq!(call.tool, "notes");
    assert_eq!(call.name, "read");
    assert_eq!(*id, 6);
    assert_eq!(reply_id, id);
    assert_eq!(
        *content,
        Content {
            kind: "text".to_owned(),
            text: "buy milk".to_owned(),
        }
    );
}

#[test]
fn the_error_pair_names_the_failure() {
    let replies = replies().expect("reply frames");
    let Reply::Error { id, error, message } = &replies[6] else {
        panic!("the failure is an error reply");
    };

    assert_eq!(*id, 7);
    assert_eq!(error, "stall_unavailable");
    assert_eq!(message, "the stall did not answer");
}

/// Absence of trace context and of a session id is valid.
#[test]
fn a_hook_without_meta_or_session_is_valid() {
    let requests = requests().expect("request frames");
    let Request::Hook {
        call, _meta: meta, ..
    } = &requests[0]
    else {
        panic!("the denied frame is a hook request");
    };

    assert_eq!(meta, &None);
    assert_eq!(call.session_id, None);
}

/// A session id travels only when the caller supplied one.
#[test]
fn a_session_id_is_carried_only_when_supplied() {
    let requests = requests().expect("request frames");
    let Request::Hook { call, .. } = &requests[1] else {
        panic!("the rewrite frame is a hook request");
    };
    assert_eq!(call.session_id.as_deref(), Some("sess-42"));

    let Request::Tool { call, .. } = &requests[5] else {
        panic!("the tool frame is a tool request");
    };
    assert_eq!(call.session_id, None);
}

#[test]
fn every_request_carries_the_framed_version() {
    for request in requests().expect("request frames") {
        match request {
            Request::Hook { version, .. } | Request::Tool { version, .. } => {
                assert_eq!(version, FRAMED_VERSION);
            }
            other => panic!("an unexpected request frame: {other:?}"),
        }
    }
}

/// A poll hook carries the source's config and cursor as its input, and its
/// reply repeats the id.
#[test]
fn the_poll_pair_carries_its_input_and_the_same_id() {
    let requests = requests().expect("request frames");
    let replies = replies().expect("reply frames");

    let fields = serde_json::json!({"repo": "x/y"});

    assert_eq!(
        requests[9],
        Request::Hook {
            id: 10,
            version: FRAMED_VERSION,
            hook: "poll".to_owned(),
            call: ToolCall {
                tool: "sourcefed".to_owned(),
                name: "github-issues".to_owned(),
                input: serde_json::json!({"config": {"repo": "x/y"}, "cursor": null}),
                session_id: None,
            },
            _meta: None,
        }
    );
    assert_eq!(
        replies[9],
        Reply::Hook {
            id: 10,
            outcome: Outcome::Annotate {
                fields: fields.as_object().expect("a JSON object").clone(),
            },
        }
    );
}

/// A reply pairs with its request by the id both report.
#[test]
fn every_fixture_pair_agrees_on_its_id() {
    let requests = requests().expect("request frames");
    let replies = replies().expect("reply frames");

    assert_eq!(requests.len(), replies.len());

    for (request, reply) in requests.iter().zip(&replies) {
        assert_eq!(request.id(), reply.id());
    }
}

/// Every outcome variant has a fixture, so a new variant fails this test.
#[test]
fn every_outcome_variant_has_a_fixture() {
    let replies = replies().expect("reply frames");
    let mut seen = BTreeSet::new();

    for reply in &replies {
        let Reply::Hook { outcome, .. } = reply else {
            continue;
        };
        let name = match outcome {
            Outcome::Allow => "allow",
            Outcome::Deny { .. } => "deny",
            Outcome::Rewrite { .. } => "rewrite",
            Outcome::Annotate { .. } => "annotate",
            Outcome::Drop => "drop",
        };
        seen.insert(name);
    }

    let expected = BTreeSet::from(["allow", "annotate", "deny", "drop", "rewrite"]);
    assert_eq!(seen, expected);
}
