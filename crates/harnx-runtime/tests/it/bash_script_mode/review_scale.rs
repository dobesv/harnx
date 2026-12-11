//! A review can be published and read using only the plans tool server.
use super::{
    script_mode_config, start_script_server, time_server_config, workspace_binary, EnvGuard, TOKEN,
};
use crate::common;
use anyhow::{ensure, Context, Result};
use harnx_blob_store::plans::{create_document, ensure_plans_bucket};
use harnx_core::{cid_url::CidUrl, instance::ServerScope, tool::ToolCall};
use harnx_runtime::{
    bash_provider::BashEvalContextSlot,
    config::{ConfigLock, HARNX_NATS_TOKEN_ENV, HARNX_NATS_URL_ENV},
    tool::{build_tool_eval_context, BuildToolEvalContextParams},
};
use serde_json::{json, Value};
use std::sync::Arc;

const PLAN: &str = "cid:plan:pantheon%2Fatlas/script/review";

struct Worker<'a> {
    config: Arc<ConfigLock>,
    scope: &'a ServerScope,
    allowed: &'a str,
}

impl Worker<'_> {
    async fn call(&self, name: &str, args: Value) -> Result<Value> {
        let slot = BashEvalContextSlot::new();
        let mut params = BuildToolEvalContextParams::new(&self.config, self.scope);
        params.agent_use_tools = Some(self.allowed);
        params.bash_context_slot = Some(slot.clone());
        let ctx = Arc::new(build_tool_eval_context(params).await);
        slot.set(&ctx);
        let result = harnx_engine::tool::eval_tool_calls(
            &ctx,
            vec![ToolCall::new(
                name.into(),
                args,
                Some(uuid::Uuid::new_v4().to_string()),
                None,
            )],
            &harnx_core::abort::create_abort_signal(),
        )
        .await?
        .into_iter()
        .next()
        .context("tool result")?
        .output;
        ensure!(
            result["isError"] != true && result.get("content").is_some(),
            "{name}: {result}"
        );
        Ok(result)
    }

    async fn write(&self, name: &str, page: Value) -> Result<()> {
        let body = page.to_string();
        ensure!(body.len() < 8192, "review page exceeds budget");
        self.call("plans_add_note", json!({"plan":PLAN,"id":name,"body":body}))
            .await?;
        Ok(())
    }

    async fn read(&self, name: &str) -> Result<Value> {
        let result = self
            .call("plans_get_note", json!({"plan":PLAN,"note_id":name}))
            .await?;
        let doc: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().context("note text")?)?;
        Ok(serde_json::from_str(
            doc["body"].as_str().context("note body")?,
        )?)
    }

    async fn write_pages(
        &self,
        root: &str,
        field: &str,
        rows: &[Value],
        header: Value,
        size: usize,
    ) -> Result<()> {
        if rows.is_empty() {
            let mut page = header;
            page[field] = json!([]);
            page["next"] = Value::Null;
            return self.write(root, page).await;
        }
        let mut next = Value::Null;
        for (index, chunk) in rows.chunks(size).enumerate().rev() {
            let id = if index == 0 {
                root.to_owned()
            } else {
                format!("{root}-r1-{index}")
            };
            let mut page = if index == 0 {
                header.clone()
            } else {
                json!({})
            };
            page[field] = json!(chunk);
            page["next"] = next;
            self.write(&id, page).await?;
            next = json!(id);
        }
        Ok(())
    }

    async fn read_pages(&self, root: &str, field: &str) -> Result<Vec<Value>> {
        let mut rows = Vec::new();
        let mut id = root.to_owned();
        let mut seen = std::collections::HashSet::new();
        loop {
            ensure!(seen.insert(id.clone()), "pagination cycle at {id}");
            let page = self.read(&id).await?;
            rows.extend_from_slice(page[field].as_array().context("page entries")?);
            match &page["next"] {
                Value::Null => return Ok(rows),
                value => id = value.as_str().context("continuation ID")?.to_owned(),
            }
        }
    }
}

fn changed_files() -> Vec<Value> {
    (0..400)
        .map(|i| {
            json!({
                "path": format!("src/file-{i}.rs"),
                "kind": "code",
                "evidence": "added source",
                "group": format!("g{}", i / 20 + 1),
                "label": format!("API / storage {}", i / 20 + 1)
            })
        })
        .collect()
}

async fn specialist_findings(
    writer: &Worker<'_>,
    files: &[Value],
) -> Result<(Vec<Value>, Vec<Value>)> {
    writer
        .write_pages("changed-files", "files", files, json!({}), 50)
        .await?;
    let mut gaps = Vec::new();
    let mut findings = Vec::new();
    for (n, batch) in files.chunks(4).cycle().take(300).enumerate() {
        let group = batch[0]["group"].as_str().context("group ID")?;
        let reviewer = format!("muse-{group}-{}", n + 1);
        let gap = json!({"reviewer":reviewer,"path":batch[0]["path"],"reason":"Platform-specific behavior was not inspected"});
        let local: Vec<_> = batch
            .iter()
            .enumerate()
            .map(|(i, file)| {
                json!({
                    "id": format!("{reviewer}-F{i}"),
                    "path": file["path"],
                    "category": "Blocker",
                    "evidence": "failure case ".repeat(80),
                    "impact": "incorrect result",
                    "fix": "handle the missing case"
                })
            })
            .collect();
        let name = format!("findings-{reviewer}");
        writer
            .write(
                &name,
                json!({"reviewer":reviewer,"findings":local,"gaps":[gap],"next":null}),
            )
            .await?;
        let note = writer.read(&name).await?;
        assert_eq!(note["gaps"], json!([gap]));
        gaps.push(gap);
        findings.extend_from_slice(note["findings"].as_array().context("specialist findings")?);
    }
    Ok((findings, gaps))
}

async fn publish_judged_result(
    writer: &Worker<'_>,
    findings: &mut [Value],
    gaps: &[Value],
) -> Result<()> {
    let votes: Vec<_> = findings
        .iter()
        .map(|f| json!({"id":f["id"],"vote":"confirm","reason":"verified the failure path"}))
        .collect();
    for judge in ["minos", "rhadamanthus", "aeacus"] {
        let name = format!("discourse-{judge}");
        writer
            .write_pages(&name, "verdicts", &votes, json!({"judge":judge}), 40)
            .await?;
        assert_eq!(writer.read_pages(&name, "verdicts").await?, votes);
    }
    for finding in findings.iter_mut() {
        finding["vote"] = json!("confirm");
        finding["reason"] = json!("All three Judges verified the failure path");
    }
    assert!(serde_json::to_vec(findings)?.len() > 1_048_576);
    writer
        .write_pages("result-gaps-r1", "gaps", &gaps[1..], json!({}), 30)
        .await?;
    let header = json!({
        "summary": "Confirmed blockers",
        "verdict": "REQUEST_CHANGES",
        "state": "partial",
        "total_findings": findings.len(),
        "gaps": &gaps[..1],
        "total_gaps": gaps.len(),
        "gaps_next": "result-gaps-r1"
    });
    writer
        .write_pages("review-result", "findings", findings, header, 6)
        .await?;

    Ok(())
}

async fn check_gaps(reader: &Worker<'_>, root: &Value, gaps: &[Value]) -> Result<()> {
    assert_eq!(root["state"], "partial");
    assert_eq!(root["total_gaps"], 300);
    let mut reported_gaps = root["gaps"].as_array().context("root gaps")?.clone();
    let next = root["gaps_next"].as_str().context("first gap page")?;
    reported_gaps.extend(reader.read_pages(next, "gaps").await?);
    assert_eq!(reported_gaps, gaps);
    Ok(())
}

async fn check_replacement(writer: &Worker<'_>, reader: &Worker<'_>, root: Value) -> Result<()> {
    let old_next = root["next"].as_str().context("first continuation ID")?;
    let previous_page = reader.read(old_next).await?;
    let revised = json!({"id":"muse-g1-1-F0","category":"Highlight","path":"src/file-0.rs","evidence":"rechecked the change","impact":"handled correctly","fix":"none","vote":"adjust","reason":"repair verified"});
    writer
        .write("result-r2-1", json!({"findings":[revised],"next":null}))
        .await?;
    assert_eq!(reader.read("review-result").await?, root);
    let clean = json!({"verdict":"APPROVE","summary":"Repaired","state":"complete","total_findings":1,"gaps":[],"findings":[],"next":"result-r2-1"});
    writer
        .call(
            "plans_update_note",
            json!({"plan":PLAN,"note_id":"review-result","replace_body":clean.to_string()}),
        )
        .await?;
    assert_eq!(reader.read("review-result").await?, clean);
    assert_eq!(
        reader.read_pages("review-result", "findings").await?,
        vec![revised]
    );
    assert_eq!(reader.read(old_next).await?, previous_page);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_review_result_can_be_read_from_the_plan_alone() -> Result<()> {
    let broker = common::spawn_configured_nats_server("max_payload: 1048576\n")
        .await?
        .context("review regression requires nats-server")?;
    let _env = EnvGuard::install(&[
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
        &format!("---\nid: {PLAN}\ntitle: Review\ncreated_at: '2026-01-01T00:00:00Z'\n---\nReview"),
    )
    .await?;
    let mut server = time_server_config(&workspace_binary("harnx-plans-tools")?.to_string_lossy());
    server.name = "plans".into();
    let (scope, _supervisor, config) =
        start_script_server(broker.url(), server, "__plans__plans", &["plans_*"]).await?;
    let writer = Worker {
        config,
        scope: &scope,
        allowed: "plans_add_note,plans_update_note,plans_get_note",
    };
    let files = changed_files();
    let (mut findings, gaps) = specialist_findings(&writer, &files).await?;
    publish_judged_result(&writer, &mut findings, &gaps).await?;
    let reader_config = script_mode_config(&["plans_get_note"]);
    harnx_runtime::tool_context::refresh_nats_tool_declarations(&reader_config, &scope).await;
    let reader = Worker {
        config: reader_config,
        allowed: "plans_get_note",
        ..writer
    };
    let root = reader.read("review-result").await?;
    assert_eq!(reader.read_pages("changed-files", "files").await?, files);
    check_gaps(&reader, &root, &gaps).await?;
    assert_eq!(root["verdict"], "REQUEST_CHANGES");
    assert_eq!(root["total_findings"], 1200);
    assert_eq!(
        reader.read_pages("review-result", "findings").await?,
        findings
    );
    check_replacement(&writer, &reader, root).await
}
