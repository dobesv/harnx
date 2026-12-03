//! Normalize leaf dispatches and recoverable middleware failures without publication.

use super::{MaterializedToolResult, ToolMiddlewareOutcome};
use crate::tool::{
    materialize_failed_tool_call, materialize_successful_tool_call, work_boundary,
    ApprovedToolCall, InnerToolCallStatus, LeafDispatch, ToolEvaluation, WorkBoundary,
};
use harnx_core::{
    partial_result::{output_with_partial_result, partial_result_of},
    tool::{ToolError, ToolProviderOutput, ToolResult},
};
use serde_json::json;

pub(super) fn finish_middleware(
    approved: &ApprovedToolCall,
    outcome: Result<ToolMiddlewareOutcome, ToolError>,
) -> Result<ToolMiddlewareOutcome, ToolError> {
    match outcome {
        Ok(outcome) => Ok(outcome),
        Err(ToolError::Recoverable(error)) => Ok(ToolMiddlewareOutcome::Completed(
            MaterializedToolResult::new(
                ToolResult::new(
                    approved.call.clone(),
                    output_with_partial_result(
                        json!({"is_error": true, "error": format!("{error:#}")}),
                        partial_result_of(&error),
                    ),
                ),
                InnerToolCallStatus::ToolError,
            ),
        )),
        Err(error @ ToolError::Fatal(_)) => Err(error),
    }
}

/// Materialize a leaf dispatch, then record the result on its trace span
/// (which stays open until here when content capture is on).
pub(in crate::tool) async fn materialize_dispatch_result(
    evaluation: &ToolEvaluation<'_>,
    approved: &ApprovedToolCall,
    leaf: LeafDispatch,
) -> Result<ToolMiddlewareOutcome, ToolError> {
    let LeafDispatch { output, trace } = leaf;
    let outcome = materialize_leaf_output(evaluation, approved, output).await;
    trace.record_outcome(&outcome);
    outcome
}

async fn materialize_leaf_output(
    evaluation: &ToolEvaluation<'_>,
    approved: &ApprovedToolCall,
    output: Result<ToolProviderOutput, ToolError>,
) -> Result<ToolMiddlewareOutcome, ToolError> {
    if let Err(error @ ToolError::Fatal(_)) = output {
        return Err(error);
    }
    work_boundary(
        evaluation.ctx,
        &approved.call,
        evaluation.abort_signal,
        WorkBoundary::Accept,
    )
    .await
    .map_err(ToolError::Fatal)?;
    match output {
        Ok(output) => {
            if let Some(input) = output.input_required {
                // A suspended challenge is not a result: it carries no output
                // and never reaches error normalization. The runtime's
                // durable layer completes its identity; without one it
                // degrades to an error result in finalize_dispatch.
                return Ok(ToolMiddlewareOutcome::ToolInputRequired(input));
            }
            let (result, was_null, image_error_wrapped) =
                materialize_successful_tool_call(evaluation, approved, output)
                    .await
                    .map_err(ToolError::Fatal)?;
            Ok(ToolMiddlewareOutcome::Completed(MaterializedToolResult {
                result,
                status: InnerToolCallStatus::Ok,
                normalized_null: was_null && !evaluation.lossless,
                image_error_wrapped,
            }))
        }
        Err(ToolError::Recoverable(error)) => {
            let result = materialize_failed_tool_call(
                evaluation.ctx,
                approved,
                error,
                evaluation.abort_signal,
            )
            .await
            .map_err(ToolError::Fatal)?;
            Ok(ToolMiddlewareOutcome::Completed(
                MaterializedToolResult::new(result, InnerToolCallStatus::ToolError),
            ))
        }
        Err(error @ ToolError::Fatal(_)) => Err(error),
    }
}
