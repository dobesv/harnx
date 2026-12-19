mod controls;
mod dedup;
mod failures;
mod fixture;
mod interactions;
mod parity;
mod runtime_notes;
mod shutdown;

use super::*;
use crate::{
    sse_output::{self, OutputChunk},
    transcript_snapshot::HistorySnapshot,
};
use anyhow::Result;
use bytes::Bytes;
use fixture::*;
use futures_util::StreamExt;
use http_body_util::BodyExt;
use serde_json::Value;

fn response(output: OutputStream) -> crate::AppResponse {
    let stream = crate::serve_shutdown::close_output_on_shutdown(
        output,
        Arc::new(std::sync::Mutex::new(
            crate::ag_ui_lifecycle::LiveStreamGuard::default(),
        )),
        crate::serve_shutdown::ServeShutdown::default(),
        "thread",
        "run",
    );
    sse_output::response(stream, "thread", ()).unwrap()
}

#[derive(Default)]
struct SnapshotParser {
    pending: Vec<u8>,
    events: Vec<Value>,
}
impl SnapshotParser {
    fn push(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        while let Some(end) = self.pending.windows(2).position(|part| part == b"\n\n") {
            let frame: Vec<_> = self.pending.drain(..end + 2).collect();
            if let Some(json) = frame[..end].strip_prefix(b"data: ") {
                self.events.push(serde_json::from_slice(json).unwrap());
            }
        }
    }
}

async fn events(output: OutputStream) -> Result<Vec<Value>> {
    let mut response = response(output);
    let mut parser = SnapshotParser::default();
    while let Some(frame) = response.body_mut().frame().await {
        parser.push(&frame?.into_data().unwrap());
    }
    assert!(parser.pending.is_empty());
    Ok(parser.events)
}

fn normalize_ids(events: &mut [Value]) {
    fn identity(id: &str, ids: &mut std::collections::HashMap<String, String>) -> String {
        if uuid::Uuid::parse_str(id).is_err() {
            return id.into();
        }
        let next = ids.len();
        ids.entry(id.into())
            .or_insert_with(|| format!("id:{next}"))
            .clone()
    }
    fn visit(value: &mut Value, ids: &mut std::collections::HashMap<String, String>) {
        match value {
            Value::String(text) => *text = identity(text, ids),
            Value::Array(items) => {
                for item in items {
                    visit(item, ids);
                }
            }
            Value::Object(object) => {
                let old = std::mem::take(object);
                for (key, mut value) in old {
                    let key = identity(&key, ids);
                    visit(&mut value, ids);
                    object.insert(key, value);
                }
            }
            _ => {}
        }
    }
    let mut ids = std::collections::HashMap::new();
    for event in events {
        visit(event, &mut ids);
    }
}

fn reference(
    raw: &[(u64, SessionLogEntry)],
    features: SnapshotFeatures,
    pending: bool,
) -> Result<Vec<Value>> {
    let snapshot = HistorySnapshot::from_entries(raw, &Default::default(), pending)?;
    let attachments = crate::ag_ui::message_attachment_snapshot_events(&snapshot.messages, raw);
    let controls = crate::ag_ui::control_snapshot_events(raw, None);
    Ok(snapshot
        .events_for(features)
        .into_iter()
        .chain(attachments)
        .chain(controls)
        .map(|event| serde_json::to_value(event).unwrap())
        .collect())
}
