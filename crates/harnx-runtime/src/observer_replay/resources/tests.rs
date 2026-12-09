use super::*;
use crate::observer_replay::{EntrySource, GeneratedIds};
use harnx_core::message::MessageRole;

fn descriptor(kind: EntryKind) -> EntryDescriptor {
    EntryDescriptor {
        source: EntrySource::Raw(1),
        kind,
        timestamp: None,
        worker_written: false,
        generated: GeneratedIds {
            message: String::new(),
            runtime_note: String::new(),
            tool_results: Vec::new(),
        },
    }
}

#[test]
fn descriptor_bytes_counts_each_dynamic_identity_variant() {
    let id = || {
        let mut value = String::with_capacity(97);
        value.push_str("identity");
        value
    };
    let message = |id| EntryKind::Message {
        id,
        role: MessageRole::User,
        is_context: false,
        has_cid_attachments: false,
    };
    let variants = [
        (message(Some(id())), id().capacity()),
        (message(None), 0),
        (
            EntryKind::InteractionRequested {
                tool_round_seq: 1,
                interaction_id: id(),
            },
            id().capacity(),
        ),
        (
            EntryKind::InteractionResponse {
                interaction_id: id(),
            },
            id().capacity(),
        ),
        (
            EntryKind::HitlApprovalRequested { tool_call_id: id() },
            id().capacity(),
        ),
        (
            EntryKind::HitlApprovalDecision { tool_call_id: id() },
            id().capacity(),
        ),
        (
            EntryKind::CompactRequest {
                compaction_id: id(),
            },
            id().capacity(),
        ),
        (
            EntryKind::CompactResult {
                compaction_id: id(),
                is_compacted: true,
            },
            id().capacity(),
        ),
        (
            EntryKind::AdmissionClosed {
                invocation_id: id(),
                prompt_id: "prompt".into(),
                closure_id: "closure".into(),
                expected_predecessor: 3,
            },
            id().capacity() + "prompt".len() + "closure".len(),
        ),
        (EntryKind::Clear, 0),
    ];
    for (kind, dynamic) in variants {
        let row = descriptor(kind);
        assert_eq!(
            descriptor_bytes(std::slice::from_ref(&row), 1),
            size_of::<EntryDescriptor>() + dynamic,
            "{:?}",
            row.kind
        );
    }
}

#[test]
fn descriptor_bytes_counts_backing_capacity_and_generated_ids() {
    let mut row = descriptor(EntryKind::Clear);
    row.generated.message = String::with_capacity(97);
    row.generated.message.push_str("message");
    row.generated.runtime_note = String::with_capacity(113);
    row.generated.runtime_note.push_str("note");
    row.generated.tool_results = Vec::with_capacity(5);
    let mut result = String::with_capacity(131);
    result.push_str("result");
    let generated_bytes = row.generated.message.capacity()
        + row.generated.runtime_note.capacity()
        + row.generated.tool_results.capacity() * size_of::<String>()
        + result.capacity();
    row.generated.tool_results.push(result);
    let mut rows = Vec::with_capacity(7);
    rows.push(row);
    assert_eq!(
        descriptor_bytes(&rows, rows.capacity()),
        rows.capacity() * size_of::<EntryDescriptor>() + generated_bytes
    );
    assert_eq!(descriptor_bytes(&[], 0), 0);
}

#[test]
fn descriptor_bytes_counts_optional_tool_ids_and_suspension_vector_capacity() {
    for is_result in [false, true] {
        let mut ids = Vec::with_capacity(7);
        let mut id = String::with_capacity(103);
        id.push_str("call");
        let expected = ids.capacity() * size_of::<Option<String>>() + id.capacity();
        ids.extend([Some(id), None]);
        let kind = if is_result {
            EntryKind::ToolResults {
                result_ids: ids,
                has_surfaces: false,
                has_handoff: false,
            }
        } else {
            EntryKind::ToolCalls { call_ids: ids }
        };
        assert_eq!(
            descriptor_bytes(&[descriptor(kind)], 1),
            size_of::<EntryDescriptor>() + expected
        );
    }
    let mut pending = Vec::with_capacity(9);
    let mut id = String::with_capacity(107);
    id.push_str("interaction");
    let expected = pending.capacity() * size_of::<String>() + id.capacity();
    pending.push(id);
    let row = descriptor(EntryKind::SuspensionReady {
        tool_round_seq: 1,
        pending,
    });
    assert_eq!(
        descriptor_bytes(&[row], 1),
        size_of::<EntryDescriptor>() + expected
    );
}

#[test]
fn serialized_bytes_matches_serde_json_for_escaped_and_nested_values() -> anyhow::Result<()> {
    for value in [
        serde_json::Value::Null,
        serde_json::json!([]),
        serde_json::json!({"escaped": "\"\\\n\r\t\u{0000}雪🕸", "nested": [true, 123, -3.25, null, {"key": "value"}]}),
        serde_json::json!({"large": "large quoted \"雪\" body\n".repeat(20_000)}),
    ] {
        assert_eq!(serialized_bytes(&value)?, serde_json::to_vec(&value)?.len());
    }
    let message = harnx_core::message::Message::new(
        MessageRole::User,
        harnx_core::message::MessageContent::Text("message \"\\\n雪".into()),
    )
    .with_id("message-id");
    assert_eq!(
        serialized_bytes(&message)?,
        serde_json::to_vec(&message)?.len()
    );
    Ok(())
}

#[test]
fn serialized_bytes_propagates_serialization_failure() {
    struct Fails;
    impl serde::Serialize for Fails {
        fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("resource-count-failure"))
        }
    }
    assert_eq!(
        serialized_bytes(&Fails).unwrap_err().to_string(),
        "resource-count-failure"
    );
}
