//! A review can be published and read using only the plans tool server.
//!
//! The test makes over a thousand tool calls. Each worker builds its eval
//! context once, and calls that don't depend on each other run concurrently;
//! only the reader's walk down each continuation chain has to be sequential.
//! Done one at a time, the calls took over 240s on macOS CI runners.
mod votes;

use super::{
    plans_complete::{Fixture, PLAN},
    script_mode_config,
};
use anyhow::{ensure, Context, Result};
use futures_util::{future::try_join_all, stream, StreamExt, TryStreamExt};
use harnx_core::{instance::ServerScope, tool::ToolCall};
use harnx_engine::tool::ToolEvalContext;
use harnx_runtime::{
    bash_provider::BashEvalContextSlot,
    config::ConfigLock,
    tool::{build_tool_eval_context, BuildToolEvalContextParams},
};
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::Semaphore;

/// Most tool calls a single `Worker` has in flight at once. The `Worker`
/// enforces it with a semaphore, so it holds however many streams (for
/// example the three judges) are driving the worker. The cap bounds how many
/// requests are in flight on the plans server's shared NATS connection. The
/// streams' `buffered` widths only decide how much work is queued.
const CONCURRENCY: usize = 16;

/// Every note body stays below this many bytes.
const PAGE_BUDGET: usize = 8192;

struct Worker {
    ctx: Arc<ToolEvalContext>,
    // The slot holds only a weak reference to `ctx`.
    _slot: Arc<BashEvalContextSlot>,
    in_flight: Semaphore,
}

impl Worker {
    async fn new(config: &Arc<ConfigLock>, scope: &ServerScope, allowed: &str) -> Self {
        let slot = BashEvalContextSlot::new();
        let mut params = BuildToolEvalContextParams::new(config, scope);
        params.agent_use_tools = Some(allowed);
        params.bash_context_slot = Some(slot.clone());
        let ctx = Arc::new(build_tool_eval_context(params).await);
        slot.set(&ctx);
        Self {
            ctx,
            _slot: slot,
            in_flight: Semaphore::new(CONCURRENCY),
        }
    }

    async fn call(&self, name: &str, args: Value) -> Result<Value> {
        let _permit = self.in_flight.acquire().await?;
        let result = harnx_engine::tool::eval_tool_calls(
            &self.ctx,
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
        ensure!(body.len() < PAGE_BUDGET, "review page exceeds budget");
        self.call("plans_add_note", json!({"plan":PLAN,"id":name,"body":body}))
            .await
            .with_context(|| format!("write note {name}"))?;
        Ok(())
    }

    /// Replace a root note's body, whatever its size.
    async fn replace(&self, name: &str, page: &Value) -> Result<()> {
        self.call(
            "plans_update_note",
            json!({"plan":PLAN,"note_id":name,"replace_body":page.to_string()}),
        )
        .await
        .with_context(|| format!("replace note {name}"))?;
        Ok(())
    }

    async fn read(&self, name: &str) -> Result<Value> {
        let result = self
            .call(
                "plans_get_note",
                json!({"plan":PLAN,"note_id":name,"max_output_bytes":131072,"on_overflow":"error"}),
            )
            .await
            .with_context(|| format!("read note {name}"))?;
        let doc: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().context("note text")?)?;
        ensure!(
            doc["id"] == format!("{PLAN}/notes/{name}"),
            "unexpected note document: {doc}"
        );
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
        let id = |index: usize| {
            if index == 0 {
                root.to_owned()
            } else {
                format!("{root}-r1-{index}")
            }
        };
        let chunks: Vec<_> = rows.chunks(size).collect();
        let mut pages = chunks.iter().enumerate().map(|(index, chunk)| {
            let mut page = if index == 0 {
                header.clone()
            } else {
                json!({})
            };
            page[field] = json!(chunk);
            page["next"] = if index + 1 < chunks.len() {
                json!(id(index + 1))
            } else {
                Value::Null
            };
            (id(index), page)
        });
        let (root_id, root_page) = pages.next().context("root page")?;
        // Page IDs are fixed up front, so continuations can be written in any
        // order. Writing them concurrently is a test-fixture shortcut: real
        // reviewers write tail-first (see
        // packages/pantheon/agents/shared/review-records.md). Only the
        // root-last ordering matters to readers, so they never find a root
        // whose chain is incomplete.
        stream::iter(pages)
            .map(|(id, page)| async move { self.write(&id, page).await })
            .buffer_unordered(CONCURRENCY)
            .try_collect::<()>()
            .await?;
        self.write(&root_id, root_page).await
    }

    async fn read_pages(&self, root: &str, field: &str) -> Result<Vec<Value>> {
        let mut rows = Vec::new();
        for page in self.read_chain(root).await? {
            rows.extend_from_slice(page[field].as_array().context("page entries")?);
        }
        Ok(rows)
    }

    async fn read_chain(&self, root: &str) -> Result<Vec<Value>> {
        let mut pages = Vec::new();
        let mut id = root.to_owned();
        let mut seen = std::collections::HashSet::new();
        loop {
            ensure!(seen.insert(id.clone()), "pagination cycle at {id}");
            let page = self.read(&id).await?;
            let next = page["next"].clone();
            pages.push(page);
            match next {
                Value::Null => return Ok(pages),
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

async fn specialist_findings(writer: &Worker, files: &[Value]) -> Result<(Vec<Value>, Vec<Value>)> {
    writer
        .write_pages("changed-files", "files", files, json!({}), 50)
        .await?;
    let batches: Vec<_> = files.chunks(4).cycle().take(300).enumerate().collect();
    // `buffered` keeps the specialists' order, so findings and gaps come back
    // in the order the result pages and gap pages expect.
    let notes: Vec<(Value, Vec<Value>)> = stream::iter(batches)
        .map(|(n, batch)| specialist(writer, n, batch))
        .buffered(CONCURRENCY)
        .try_collect()
        .await?;
    let mut gaps = Vec::new();
    let mut findings = Vec::new();
    for (gap, local) in notes {
        gaps.push(gap);
        findings.extend(local);
    }
    Ok((findings, gaps))
}

/// Publish one specialist's findings note and read it back.
async fn specialist(writer: &Worker, n: usize, batch: &[Value]) -> Result<(Value, Vec<Value>)> {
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
    let findings = note["findings"]
        .as_array()
        .context("specialist findings")?
        .clone();
    Ok((gap, findings))
}

async fn publish_judged_result(
    writer: &Worker,
    findings: &mut [Value],
    gaps: &[Value],
) -> Result<()> {
    let votes: Vec<_> = findings
        .iter()
        .map(|f| json!({"id":f["id"],"vote":"confirm","reason":"verified the failure path"}))
        .collect();
    try_join_all(["minos", "rhadamanthus", "aeacus"].map(|judge| {
        let votes = &votes;
        async move {
            let name = format!("discourse-{judge}");
            writer
                .write_pages(&name, "verdicts", votes, json!({"judge":judge}), 40)
                .await?;
            assert_eq!(&writer.read_pages(&name, "verdicts").await?, votes);
            anyhow::Ok(())
        }
    }))
    .await?;
    votes::check_later_batches(writer, findings, &votes).await?;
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

async fn check_gaps(reader: &Worker, root: &Value, gaps: &[Value]) -> Result<()> {
    assert_eq!(root["state"], "partial");
    assert_eq!(root["total_gaps"], 300);
    let mut reported_gaps = root["gaps"].as_array().context("root gaps")?.clone();
    let next = root["gaps_next"].as_str().context("first gap page")?;
    reported_gaps.extend(reader.read_pages(next, "gaps").await?);
    assert_eq!(reported_gaps, gaps);
    Ok(())
}

async fn check_replacement(writer: &Worker, reader: &Worker, root: Value) -> Result<()> {
    let old_next = root["next"].as_str().context("first continuation ID")?;
    let previous_page = reader.read(old_next).await?;
    let revised = json!({"id":"muse-g1-1-F0","rev":3,"category":"Highlight","path":"src/file-0.rs","evidence":"rechecked the change","impact":"handled correctly","fix":"none","vote":"adjust","reason":"repair verified"});
    writer
        .write("result-r2-1", json!({"findings":[revised],"next":null}))
        .await?;
    assert_eq!(reader.read("review-result").await?, root);
    let clean = json!({"verdict":"APPROVE","summary":"Repaired","state":"complete","total_findings":1,"gaps":[],"findings":[],"next":"result-r2-1"});
    writer.replace("review-result", &clean).await?;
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
    let f = Fixture::new().await?;
    let writer = Worker::new(
        &f.config,
        &f.scope,
        "plans_add_note,plans_update_note,plans_get_note",
    )
    .await;
    let files = changed_files();
    let (mut findings, gaps) = specialist_findings(&writer, &files).await?;
    publish_judged_result(&writer, &mut findings, &gaps).await?;
    let reader_config = script_mode_config(&["plans_get_note"]);
    harnx_runtime::tool_context::refresh_nats_tool_declarations(&reader_config, &f.scope).await;
    let reader = Worker::new(&reader_config, &f.scope, "plans_get_note").await;
    let root = reader.read("review-result").await?;
    assert_eq!(root["verdict"], "REQUEST_CHANGES");
    assert_eq!(root["total_findings"], 1200);
    // Each chain is read one page after another; the three chains run side by side.
    let (read_files, (), read_findings) = tokio::try_join!(
        reader.read_pages("changed-files", "files"),
        check_gaps(&reader, &root, &gaps),
        reader.read_pages("review-result", "findings"),
    )?;
    assert_eq!(read_files, files);
    assert_eq!(read_findings, findings);
    check_replacement(&writer, &reader, root).await
}
