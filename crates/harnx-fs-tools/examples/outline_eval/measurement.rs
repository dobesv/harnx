//! Bounded retrieval measurements shared by the example CLI.
use anyhow::{bail, Context, Result};
use harnx_fs_tools::{FsServer, ReadFileParams, ResultStyle};
use harnx_tool_allow::ResolvedAllowlist;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Instant;

// qual:allow(iosp) — The measurement wrapper verifies a tool invocation before counting it.
async fn read(server: &FsServer, path: &str, mut params: Value) -> Result<Value> {
    params["path"] = json!(path);
    let params: ReadFileParams = serde_json::from_value(params)?;
    let result = server.read_file_impl(params, ResultStyle::Script).await?;
    if result.is_error == Some(true) {
        bail!("{result:?}");
    }
    result
        .structured_content
        .context("missing structured result")
}

pub(super) async fn measure(path: &str, selector: &str, max_depth: Option<usize>) -> Result<()> {
    let path = Path::new(path).canonicalize()?;
    let source = std::fs::read_to_string(&path)?;
    let mut allowlist = ResolvedAllowlist::new();
    allowlist.insert_read(&path);
    let server = FsServer::new(allowlist);
    let path = path.to_string_lossy();
    let start = Instant::now();
    let first = read(
        &server,
        &path,
        json!({"view":"outline", "max_depth":max_depth}),
    )
    .await?;
    if first["parse_complete"] != true {
        bail!("Incomplete index for {path}: {}", first["notes"]);
    }
    let cold_us = start.elapsed().as_micros();
    let start = Instant::now();
    let warm = read(
        &server,
        &path,
        json!({"view":"outline", "max_depth":max_depth}),
    )
    .await?;
    let warm_us = start.elapsed().as_micros();
    let (outline, outline_calls) = collect_outline(&server, &path, &first, max_depth).await?;
    let start = Instant::now();
    let mut page = read(&server, &path, json!({"select":selector})).await?;
    let id = page["selected_id"].clone();
    let mut retrieved = page["text"]
        .as_str()
        .context("missing text field")?
        .to_string();
    let mut selection_calls = 1;
    while let Some(offset) = page["next_byte_offset"].as_u64() {
        page = read(&server, &path, json!({"select":id, "byte_offset":offset})).await?;
        retrieved.push_str(page["text"].as_str().context("missing text field")?);
        selection_calls += 1;
    }
    let select_us = start.elapsed().as_micros();
    let output = json!({
        "path":path, "selector":selector, "source_bytes":source.len(), "max_depth":max_depth,
        "outline_bytes":outline.len(), "retrieved_bytes":retrieved.len(),
        "entries":first["total_entries"], "parse_complete":first["parse_complete"],
        "cold_us":cold_us, "warm_us":warm_us, "selection_us":select_us,
        "cold_cache_hit":first["cache_hit"], "warm_cache_hit":warm["cache_hit"],
        "outline_calls":outline_calls, "selection_calls":selection_calls,
        "retrieved_original_substring":source.contains(&retrieved),
        "provider_usage":null,
    });
    println!("{output}");
    Ok(())
}

async fn collect_outline(
    server: &FsServer,
    path: &str,
    first: &Value,
    max_depth: Option<usize>,
) -> Result<(String, usize)> {
    let mut outline = first["text"]
        .as_str()
        .context("missing text field")?
        .to_string();
    let mut outline_calls = 1;
    let mut next = first["next_offset"].as_u64();
    while let Some(offset) = next {
        let page = read(
            server,
            path,
            json!({"view":"outline", "offset":offset, "max_depth":max_depth}),
        )
        .await?;
        outline.push_str(page["text"].as_str().context("missing text field")?);
        outline_calls += 1;
        next = page["next_offset"].as_u64();
    }
    Ok((outline, outline_calls))
}
