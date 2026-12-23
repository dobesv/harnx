//! Plans read budgets measure the complete serialized presentation envelope.

use harnx_core::cid_url::{CidUrl, PlanItem};
use harnx_structure::overflow::{line_window, OverflowMode};
use harnx_toolset_server::result_limits::DEFAULT_MAX_RESULT_BYTES;
use rmcp::model::{CallToolResult, ErrorData};
use serde_json::{json, Value};

use super::handlers::OperationContext;
use super::store::{result_document, ResponseResource};

mod preview;

pub(crate) const MAX_RESULT_BYTES: usize = DEFAULT_MAX_RESULT_BYTES;
pub(crate) const ITEM_RESULT_BYTES: usize = 16_384;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ReadOptions {
    pub(crate) max_output_bytes: Option<usize>,
    pub(crate) head_lines: Option<usize>,
    pub(crate) tail_lines: Option<usize>,
    pub(crate) on_overflow: Option<OverflowMode>,
}

impl ReadOptions {
    pub(crate) fn budget(self, default: usize) -> Result<usize, ErrorData> {
        match self.max_output_bytes {
            Some(0) => Err(ErrorData::invalid_params(
                "max_output_bytes must be positive",
                None,
            )),
            budget => Ok(budget.unwrap_or(default)),
        }
    }

    pub(crate) fn mode(self, script: bool) -> Result<OverflowMode, ErrorData> {
        OverflowMode::resolve(
            self.on_overflow,
            self.head_lines.is_some() || self.tail_lines.is_some(),
            script,
        )
        .map_err(|error| ErrorData::invalid_params(error, None))
    }

    pub(crate) fn validate_list(self) -> Result<usize, ErrorData> {
        if self.head_lines.is_some() || self.tail_lines.is_some() {
            return Err(ErrorData::invalid_params(
                "head_lines and tail_lines do not apply to lists; use get_plan, get_task or get_note to select body lines",
                None,
            ));
        }
        self.budget(MAX_RESULT_BYTES)
    }
}

pub(crate) struct ReadDocument {
    pub(crate) subject: &'static str,
    pub(crate) url: CidUrl,
    pub(crate) value: Value,
    pub(crate) resources: Vec<ResponseResource>,
}

pub(crate) async fn bounded_document(
    context: &OperationContext<'_>,
    mut document: ReadDocument,
    options: ReadOptions,
) -> Result<CallToolResult, ErrorData> {
    let default = match &document.url {
        CidUrl::Plan {
            item: PlanItem::Index,
            ..
        } => MAX_RESULT_BYTES,
        _ => ITEM_RESULT_BYTES,
    };
    let budget = options.budget(default)?;
    let mode = options.mode(context.structured_result)?;
    let body = document.value["body"].as_str().unwrap_or_default();
    document.value["body"] = line_window(body, options.head_lines, options.tail_lines).into();
    let result = result_document(
        document.value.clone(),
        document.resources.clone(),
        context.structured_result,
    )?;
    let size = serialized_len(&result);
    if size <= budget {
        return Ok(result);
    }
    let recovery = recovery(&document.url, options, size);
    if mode == OverflowMode::Error {
        return Err(overflow_error(budget, size, &recovery));
    }
    preview::document(document, context.structured_result, mode, budget, recovery).await
}

fn recovery(url: &CidUrl, options: ReadOptions, size: usize) -> String {
    let mut plan = url.clone();
    if let CidUrl::Plan { item, .. } = &mut plan {
        *item = PlanItem::Index;
    }
    let (tool, mut args) = match url {
        CidUrl::Plan {
            item: PlanItem::Task(_),
            ..
        } => (
            "get_task",
            json!({"plan": plan.to_string(), "id": url.to_string()}),
        ),
        CidUrl::Plan {
            item: PlanItem::Note(_),
            ..
        } => (
            "get_note",
            json!({"plan": plan.to_string(), "note_id": url.to_string()}),
        ),
        _ => ("get_plan", json!({"plan": url.to_string()})),
    };
    args["max_output_bytes"] = size.into();
    args["on_overflow"] = "error".into();
    if let Some(head) = options.head_lines {
        args["head_lines"] = head.into();
    }
    if let Some(tail) = options.tail_lines {
        args["tail_lines"] = tail.into();
    }
    format!("To read one section or search, use attachment_read on {url} with view=outline, select or grep. For the whole document, retry {tool} {args} with this larger budget (native transport limits still apply).")
}

pub(crate) fn serialized_len(result: &CallToolResult) -> usize {
    serde_json::to_vec(result).map_or(usize::MAX, |bytes| bytes.len())
}

pub(crate) fn overflow_error(budget: usize, size: usize, recovery: &str) -> ErrorData {
    ErrorData::invalid_params(
        format!("Output overflow: selected response needs {size} serialized envelope bytes; max_output_bytes={budget} (effective budget {budget}). {recovery}"),
        None,
    )
}
