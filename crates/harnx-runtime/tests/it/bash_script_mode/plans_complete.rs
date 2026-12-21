//! Native complete reads through surviving Bash/Python tools. Review orchestration
//! is prompt-driven; these scripts exercise its read-before-publication contract,
//! not the deleted file-backed review helpers or a replacement review validator.
use super::{
    run_bash_script, start_script_server, stdout_block, time_server_config, workspace_binary,
    EnvGuard, TOKEN,
};
use crate::common;
use anyhow::{Context, Result};
use harnx_blob_store::plans::{create_document, ensure_plans_bucket, get_document, parse_note};
use harnx_core::{cid_url::CidUrl, instance::ServerScope, tool::ToolCall};
use harnx_runtime::{
    bash_provider::BashEvalContextSlot,
    config::{ConfigLock, HARNX_NATS_TOKEN_ENV, HARNX_NATS_URL_ENV},
    nats_worker::ToolServerSupervisor,
    tool::{build_tool_eval_context, BuildToolEvalContextParams},
};
use serde_json::{json, Value};
use std::sync::Arc;

pub(super) const PLAN: &str = "cid:plan:pantheon%2Fatlas/script/review";

pub(super) struct Fixture {
    pub(super) config: Arc<ConfigLock>,
    pub(super) scope: ServerScope,
    store: async_nats::jetstream::kv::Store,
    _servers: ToolServerSupervisor,
    _env: EnvGuard,
    _broker: common::NatsServerHandle,
}

impl Fixture {
    pub(super) async fn new() -> Result<Self> {
        let broker = common::spawn_configured_nats_server("max_payload: 1048576\n")
            .await?
            .context("complete-read regressions require nats-server")?;
        let env = EnvGuard::install(&[
            (HARNX_NATS_URL_ENV, broker.url()),
            (HARNX_NATS_TOKEN_ENV, TOKEN),
        ]);
        let client = async_nats::ConnectOptions::new()
            .token(TOKEN.to_string())
            .connect(broker.url())
            .await?;
        assert_eq!(client.server_info().max_payload, 1_048_576);
        let store = ensure_plans_bucket(&async_nats::jetstream::new(client), 1).await?;
        create_document(
            &store,
            &CidUrl::parse(PLAN)?,
            &format!("---\nid: {PLAN}\ntitle: Complete\ncreated_at: '2026-01-01T00:00:00Z'\n---\nPlan body"),
        )
        .await?;
        let mut server =
            time_server_config(&workspace_binary("harnx-plans-tools")?.to_string_lossy());
        server.name = "plans".into();
        let (scope, servers, config) =
            start_script_server(broker.url(), server, "__plans__plans", &["plans_*"]).await?;
        Ok(Self {
            config,
            scope,
            store,
            _servers: servers,
            _env: env,
            _broker: broker,
        })
    }

    async fn put(&self, name: &str, body: &str) -> Result<()> {
        let id = format!("{PLAN}/notes/{name}");
        create_document(
            &self.store,
            &CidUrl::parse(&id)?,
            &format!("---\nid: {id}\ncreated_at: '2026-01-01T00:00:00Z'\n---\n{body}"),
        )
        .await?;
        Ok(())
    }

    async fn published(&self) -> Result<Option<Value>> {
        get_document(
            &self.store,
            &CidUrl::parse(&format!("{PLAN}/notes/derived"))?,
        )
        .await?
        .map(|doc| Ok(serde_json::from_str(&parse_note(&doc.content)?.body)?))
        .transpose()
    }

    async fn run(&self, script: &str) -> Result<Value> {
        run_bash_script(&self.config, &self.scope, script).await
    }

    async fn call(&self, name: &str) -> Result<Value> {
        let slot = BashEvalContextSlot::new();
        let mut params = BuildToolEvalContextParams::new(&self.config, &self.scope);
        params.bash_context_slot = Some(slot.clone());
        let ctx = Arc::new(build_tool_eval_context(params).await);
        slot.set(&ctx);
        Ok(harnx_engine::tool::eval_tool_calls(
            &ctx,
            vec![ToolCall::new(
                name.into(),
                json!({}),
                Some(uuid::Uuid::new_v4().to_string()),
                None,
            )],
            &harnx_core::abort::create_abort_signal(),
        )
        .await?
        .into_iter()
        .next()
        .context("tool result")?
        .output)
    }
}

// Uses the same public tools available to note-based review readers. Validate
// each native envelope and JSON page before writing any derived result.
fn collect_then_publish(budget: usize) -> String {
    format!(
        r#"set -euo pipefail
id=findings
all='[]'
while [ -n "$id" ]; do
  doc=$(plans_get_note --plan {PLAN} --note-id "$id" --max-output-bytes {budget} --on-overflow error)
  printf '%s' "$doc" | jq -e --arg expected "{PLAN}/notes/$id" '
    .id == $expected and (.body | type) == "string"' >/dev/null
  page=$(printf '%s' "$doc" | jq -r .body)
  printf '%s' "$page" | jq -e '
    (.findings | type) == "array" and has("next") and
    (.next == null or (.next | type) == "string")' >/dev/null
  rows=$(printf '%s' "$page" | jq -c .findings)
  all=$(jq -cn --argjson previous "$all" --argjson rows "$rows" '$previous + $rows')
  id=$(printf '%s' "$page" | jq -r '.next // empty')
done
body=$(jq -cn --argjson findings "$all" '{{findings:$findings,state:"complete"}}')
plans_add_note --plan {PLAN} --id derived --body "$body" >/dev/null
printf '%s' "$all" | jq -c '{{total:length}}'
"#
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_complete_note_chain_reduces_large_records_before_publication() -> Result<()> {
    let f = Fixture::new().await?;
    // Historical inline evidence exceeds both the new default and the old cap;
    // newly published review pages stay small (covered by review_scale).
    let evidence = "verified evidence\n".repeat(10_000);
    let findings = json!([{"id":"F1","evidence":evidence}]);
    let first = json!({"findings":findings,"next":"findings-r1-1"}).to_string();
    assert!(first.len() > 131_072 && first.len() < 524_288);
    f.put("findings", &first).await?;
    f.put("findings-r1-1", r#"{"findings":[{"id":"F2"}],"next":null}"#)
        .await?;
    let out = f.run(&collect_then_publish(524_288)).await?;
    assert_eq!(out["status"], "ok", "{out}");
    assert_eq!(stdout_block(&out), r#"{"total":2}"#);
    assert!(serde_json::to_vec(&out)?.len() < 16_384);
    let saved = f.published().await?.context("derived note")?;
    assert_eq!(saved["state"], "complete");
    assert_eq!(saved["findings"][0], findings[0]);
    assert_eq!(saved["findings"][1]["id"], "F2");

    // The native Python route gets a dictionary, with the full body string.
    let out = f.run(&format!(r#"python3 - <<'PY'
doc = tools.plans_get_note(plan={PLAN:?}, note_id='findings', max_output_bytes=524288, on_overflow='error')
assert doc['id'] == '{PLAN}/notes/findings'
import json
assert len(json.loads(doc['body'])['findings'][0]['evidence']) == {size}
print('complete')
PY"#, size=evidence.len())).await?;
    assert_eq!(out["status"], "ok", "{out}");
    assert_eq!(stdout_block(&out), "complete");
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_complete_note_chain_read_failures_stop_before_publication() -> Result<()> {
    for (tail, budget, diagnostic) in [
        (Some("x".repeat(20_000)), 16_384, "budget"),
        (
            Some("\"".repeat(600_000)),
            4_194_304,
            "storage/transport size limit",
        ),
        (None, 131_072, "note not found"),
        (Some("{broken JSON".into()), 131_072, ""),
    ] {
        let f = Fixture::new().await?;
        f.put("findings", r#"{"findings":[{"id":"F1"}],"next":"tail"}"#)
            .await?;
        if let Some(body) = tail {
            f.put("tail", &body).await?;
        }
        let out = f.run(&collect_then_publish(budget)).await?;
        assert_ne!(out["status"], "ok", "{out}");
        assert!(out.to_string().contains(diagnostic), "{out}");
        assert!(
            f.published().await?.is_none(),
            "read failure wrote derived note"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_complete_note_chain_rejects_preview_and_malformed_envelopes() -> Result<()> {
    let f = Fixture::new().await?;
    f.put("findings", r#"{"findings":[{"id":"F1"}],"next":"tail"}"#)
        .await?;
    f.put("tail", r#"{"findings":[],"next":null}"#).await?;
    for replacement in [
        json!({"status":"preview","preview":"partial","recovery":"retry"}),
        json!({"id":format!("{PLAN}/notes/wrong"),"body":"{}"}),
        json!({"id":format!("{PLAN}/notes/tail"),"body":{}}),
        Value::Null,
    ] {
        // Let real native reads execute; corrupt only the second page's envelope.
        f.config.write().data.middleware = serde_json::from_value(json!([{
            "name":"read-fault", "match":"^plans_get_note$", "bash":format!(r#"
args=$(tool_input | jq '.arguments')
out=$(next)
if [ "$(printf '%s' "$args" | jq -r .note_id)" = tail ]; then
  out=$(printf '%s' "$out" | jq --argjson doc '{replacement}' '.output.structuredContent = $doc')
fi
respond "$out"
"#)
        }]))?;
        let out = f.run(&collect_then_publish(131_072)).await?;
        assert_ne!(out["status"], "ok", "{out}");
        assert!(f.published().await?.is_none());
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_complete_publication_discovers_previews_then_gets_every_body() -> Result<()> {
    let f = Fixture::new().await?;
    for n in 0..3 {
        f.put(
            &format!("note-{n}"),
            &format!("first-{n}\nfull evidence {n}"),
        )
        .await?;
    }
    let task = format!("{PLAN}/tasks/review");
    create_document(
        &f.store,
        &CidUrl::parse(&task)?,
        &format!("---\nid: {task}\ntitle: Review\nplan: {PLAN}\nstatus: CLOSED\ncreated_at: '2026-01-01T00:00:00Z'\n---\nTask first line\nFull task evidence"),
    ).await?;
    let out = f.run(&format!(r#"python3 - <<'PY'
import json
plan = tools.plans_get_plan(plan={PLAN:?}, max_output_bytes=131072, on_overflow='error')
assert plan['id'] == {PLAN:?} and plan['body'] == 'Plan body'
tasks = tools.plans_list_tasks(plan={PLAN:?}, filter='all', max_output_bytes=131072, on_overflow='error')
assert tasks['next_cursor'] is None and len(tasks['items']) == 1
assert tasks['items'][0]['body'] == 'Task first line'
task = tools.plans_get_task(plan={PLAN:?}, id={task:?}, max_output_bytes=131072, on_overflow='error')
assert task['body'] == 'Task first line\nFull task evidence' and task['status'] == 'CLOSED'
cursor = None
bodies = []
while True:
    page = tools.plans_list_notes(plan={PLAN:?}, cursor=cursor, limit=1, max_output_bytes=131072, on_overflow='error')
    for preview in page['items']:
        assert '\n' not in preview['body']
        doc = tools.plans_get_note(plan={PLAN:?}, note_id=preview['id'], max_output_bytes=131072, on_overflow='error')
        assert doc['id'] == preview['id'] and isinstance(doc['body'], str)
        bodies.append(doc['body'])
    cursor = page['next_cursor']
    if cursor is None:
        break
print(json.dumps(bodies))
PY"#)).await?;
    assert_eq!(out["status"], "ok", "{out}");
    let bodies: Vec<String> = serde_json::from_str(&stdout_block(&out))?;
    assert_eq!(
        bodies,
        (0..3)
            .map(|n| format!("first-{n}\nfull evidence {n}"))
            .collect::<Vec<_>>()
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_complete_intermediate_keeps_independent_final_output_cap() -> Result<()> {
    let f = Fixture::new().await?;
    f.put("large", &"x".repeat(180_000)).await?;
    let script = format!("plans_get_note --plan {PLAN} --note-id large --max-output-bytes 524288 --on-overflow error | jq -r .body");
    let out = f.run(&script).await?;
    assert_eq!(out["status"], "ok", "{out}");
    assert!(out.to_string().len() < 140_000);
    assert!(stdout_block(&out).len() < 180_000);
    assert_eq!(out["stdout_truncated"], true, "{out}");
    // Retain the generic custom-script final envelope regression too.
    let definition = serde_json::from_value(json!({
        "name":"print_large", "description":"Exercise final script-tool output bounding",
        "parameters":{"type":"object"}, "tools":["plans_get_note"], "output":"text", "bash":script
    }))?;
    f.config
        .write()
        .set_script_tool_definitions(&[definition])?;
    f.config
        .write()
        .agent
        .as_mut()
        .unwrap()
        .set_use_tools(Some(vec!["print_large".into()]));
    let out = f.call("print_large").await?;
    assert!(out.get("error").is_none(), "{out}");
    assert_ne!(out["isError"], true, "{out}");
    assert!(serde_json::to_vec(&out)?.len() <= 131_072);
    assert!(out.to_string().contains(&"x".repeat(1000)));
    assert!(!out.to_string().contains(&"x".repeat(180_000)));
    Ok(())
}
