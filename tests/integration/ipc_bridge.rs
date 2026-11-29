// Copyright (c) 2026 Carsten Hess
// SPDX-License-Identifier: MIT
// See LICENSE in the repository root.

//! Phase A exit-criteria test — the IPC bridge round-trip.
//!
//! Verifies that:
//! 1. AgentEvents convert to serializable form correctly: a responder event
//!    hands its oneshot to the matching sender slot and only there, and a
//!    payload-only event hands over nothing.
//! 2. The approval round-trip works: the sender is extracted, resolved, and
//!    the agent receives the `Approval`.
//!
//! The wire payloads themselves (one sample per variant) are locked exactly
//! by the golden fixtures in `tests/integration/contract_fixtures.rs`, so the
//! per-variant serde tests the review listed are deleted here instead of
//! re-asserting the same shapes (plan 35da667e C1).

use mnemo::provider::ApprovalPreview;
use mnemo::runtime::channels::{
    AgentEvent, Approval, HookKind, SerializableAgentEvent, SerializedEvent,
};

// We can't import from src-tauri (it's a separate crate), so we re-test the
// core logic that the serialized-event channel relies on: into_serializable +
// the approval map pattern. The PendingApprovals bridge this suite was
// written against is gone; the channel contract itself is tested
// here.

#[tokio::test]
async fn text_delta_serializes() {
    let event = AgentEvent::TextDelta("hello".into());
    let SerializedEvent {
        event: serial,
        approval_sender: sender,
        ..
    } = event.into_serializable();
    assert!(sender.is_none());
    match &serial {
        SerializableAgentEvent::TextDelta { text } => assert_eq!(text, "hello"),
        _ => panic!("expected TextDelta"),
    }
    // JSON round-trip (what the frontend receives).
    let json = serde_json::to_string(&serial).unwrap();
    assert!(json.contains("\"kind\":\"text_delta\""));
    assert!(json.contains("hello"));
    let back: SerializableAgentEvent = serde_json::from_str(&json).unwrap();
    match back {
        SerializableAgentEvent::TextDelta { text } => assert_eq!(text, "hello"),
        _ => panic!("expected TextDelta after round-trip"),
    }
}

#[tokio::test]
async fn approval_request_extracts_sender() {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let event = AgentEvent::ApprovalRequest {
        tool_call_id: "call_1".into(),
        tool_name: "file_edit".into(),
        args: serde_json::json!({"path": "a.rs"}),
        preview: Some(ApprovalPreview::Diff {
            path: "a.rs".into(),
            diff: "--- a.rs\n+++ a.rs\n".into(),
        }),
        core_operation: false,
        responder: tx,
    };
    let SerializedEvent {
        event: serial,
        approval_sender: sender,
        ..
    } = event.into_serializable();
    assert!(sender.is_some(), "sender should be extracted");

    // The serializable form has no sender.
    match &serial {
        SerializableAgentEvent::ApprovalRequest {
            tool_call_id,
            tool_name,
            ..
        } => {
            assert_eq!(tool_call_id, "call_1");
            assert_eq!(tool_name, "file_edit");
        }
        _ => panic!("expected ApprovalRequest"),
    }

    // The sender is held separately (in the real adapter, by PendingApprovals).
    // Resolve it.
    sender.unwrap().send(Approval::Approve).unwrap();
    let approval = rx.await.unwrap();
    assert_eq!(approval, Approval::Approve);
}

#[tokio::test]
async fn approval_deny_roundtrip() {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let event = AgentEvent::ApprovalRequest {
        tool_call_id: "call_2".into(),
        tool_name: "shell".into(),
        args: serde_json::json!({"command": "rm -rf /"}),
        preview: None,
        core_operation: false,
        responder: tx,
    };
    let SerializedEvent {
        approval_sender: sender,
        ..
    } = event.into_serializable();
    sender.unwrap().send(Approval::Deny).unwrap();
    assert_eq!(rx.await.unwrap(), Approval::Deny);
}

/// Every event that awaits a responder must project its oneshot into the
/// matching sender slot — and only that slot — so the host's pending maps
/// resolve the right future; a payload-only event must hand over nothing.
///
/// The wire payloads themselves are locked exactly by
/// `contract_fixtures.rs::event_fixtures_match_serde` (one sample per
/// variant), so this test does not repeat self-round-trips: it pins the
/// sender extraction and that the projection keeps the event's variant
/// (plan 35da667e, review C §2.5–2.6).
#[tokio::test]
async fn into_serializable_extracts_the_matching_sender() {
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Slot {
        Approval,
        Question,
        HostTool,
        PolicyHook,
        None,
    }

    let (approval_tx, _approval_rx) = tokio::sync::oneshot::channel();
    let (question_tx, _question_rx) = tokio::sync::oneshot::channel();
    let (host_tool_tx, _host_tool_rx) = tokio::sync::oneshot::channel();
    let (policy_hook_tx, _policy_hook_rx) = tokio::sync::oneshot::channel();

    let rows = vec![
        (
            AgentEvent::ApprovalRequest {
                tool_call_id: "call_1".into(),
                tool_name: "file_edit".into(),
                args: serde_json::json!({"path": "a.rs"}),
                preview: None,
                core_operation: false,
                responder: approval_tx,
            },
            Slot::Approval,
            "approval_request",
        ),
        (
            AgentEvent::UserQuestion {
                question_id: "q_1".into(),
                question: "which file?".into(),
                options: vec![],
                responder: question_tx,
            },
            Slot::Question,
            "user_question",
        ),
        (
            AgentEvent::HostToolCall {
                call_id: "call_2".into(),
                name: "open_url".into(),
                args: serde_json::json!({"url": "https://example.test"}),
                responder: host_tool_tx,
            },
            Slot::HostTool,
            "host_tool_call",
        ),
        (
            AgentEvent::PolicyHook {
                hook_id: "hook_1".into(),
                hook_kind: HookKind::SessionEnd,
                payload: serde_json::json!({}),
                responder: policy_hook_tx,
            },
            Slot::PolicyHook,
            "policy_hook",
        ),
        (
            AgentEvent::TextDelta("no responder here".into()),
            Slot::None,
            "text_delta",
        ),
    ];

    for (event, expected, wire_kind) in rows {
        let SerializedEvent {
            event: serial,
            approval_sender,
            question_sender,
            host_tool_sender,
            policy_hook_sender,
        } = event.into_serializable();
        assert_eq!(
            approval_sender.is_some(),
            expected == Slot::Approval,
            "{wire_kind}: approval sender slot"
        );
        assert_eq!(
            question_sender.is_some(),
            expected == Slot::Question,
            "{wire_kind}: question sender slot"
        );
        assert_eq!(
            host_tool_sender.is_some(),
            expected == Slot::HostTool,
            "{wire_kind}: host-tool sender slot"
        );
        assert_eq!(
            policy_hook_sender.is_some(),
            expected == Slot::PolicyHook,
            "{wire_kind}: policy-hook sender slot"
        );
        assert_eq!(
            serde_json::to_value(&serial).unwrap()["kind"],
            serde_json::json!(wire_kind),
            "{wire_kind}: the projection must keep the event's variant"
        );
    }
}
