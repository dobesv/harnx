// SPDX-License-Identifier: MIT OR Apache-2.0

//! The [`Toolset`] face of [`ReviewTools`]: argument parsing and tool-name dispatch.

use super::{specs, ReviewTools, TOOLSET_NAME};
use crate::{
    error::Error,
    plan_source::{PlanSourceError, PlanUrl},
};
use async_trait::async_trait;
use harnx_toolset::{ToolInvocation, ToolInvokeError, ToolSpec, Toolset};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

fn parse<T: DeserializeOwned>(args: Value) -> std::result::Result<T, ToolInvokeError> {
    serde_json::from_value(args)
        .map_err(|error| ToolInvokeError::Recoverable(format!("invalid_request: {error}")))
}

fn tool_error(error: Error) -> ToolInvokeError {
    ToolInvokeError::Recoverable(error.to_string())
}

/// Names the file that can't be read or the size that is over the limit, which the fixed text of an
/// [`Error`] can't.
fn plan_error(error: PlanSourceError) -> ToolInvokeError {
    match error {
        PlanSourceError::InvalidFile { .. } | PlanSourceError::FilesTooLarge { .. } => {
            ToolInvokeError::Recoverable(format!("invalid_request: {error}"))
        }
        error => tool_error(error.into()),
    }
}

/// Refuses a value for `field`, which only the other kind of session gives, with a `message` that
/// says more than the unknown-field error would.
fn refuse_field(
    args: &Value,
    field: &str,
    message: &'static str,
) -> std::result::Result<(), ToolInvokeError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(()),
        Some(_) => Err(tool_error(Error::invalid(message))),
    }
}

/// The tool's own name: `reviews_link` and `link` are the same tool.
fn tool_name(tool: &str) -> &str {
    tool.strip_prefix(TOOLSET_NAME)
        .and_then(|name| name.strip_prefix('_'))
        .unwrap_or(tool)
}

impl ReviewTools {
    /// The plan `link_plan` was asked to link. A standalone session's plan is registered here.
    async fn plan_to_link(&self, args: Value) -> std::result::Result<PlanUrl, ToolInvokeError> {
        match &self.standalone {
            Some(standalone) => {
                refuse_field(&args, "plan_url", "give paths, the plan's files")?;
                let specs::LinkPlanFilesArgs { paths } = parse(args)?;
                self.ready().map_err(tool_error)?;
                standalone.register(&paths).await.map_err(plan_error)
            }
            None => {
                refuse_field(&args, "paths", "paths needs the file store")?;
                let specs::LinkPlanArgs { plan_url } = parse(args)?;
                self.ready().map_err(tool_error)?;
                PlanUrl::parse(&plan_url).map_err(plan_error)
            }
        }
    }
}

#[async_trait]
impl Toolset for ReviewTools {
    fn name(&self) -> &str {
        TOOLSET_NAME
    }

    fn tools(&self) -> Vec<ToolSpec> {
        match self.standalone {
            Some(_) => specs::standalone(),
            None => specs::all(),
        }
    }

    async fn invoke(
        &self,
        tool: &str,
        args: Value,
        cancel: CancellationToken,
    ) -> std::result::Result<Value, ToolInvokeError> {
        // Without a context, only a standalone session is known.
        self.invoke_with_context(ToolInvocation {
            tool: tool.to_owned(),
            args,
            context: Default::default(),
            cancel,
        })
        .await
    }

    async fn invoke_with_context(
        &self,
        invocation: ToolInvocation,
    ) -> std::result::Result<Value, ToolInvokeError> {
        let caller = self.host.caller(&invocation.context)?;
        let result = match tool_name(&invocation.tool) {
            "link" => self.link(caller, parse(invocation.args)?).await,
            "link_plan" => {
                let plan = self.plan_to_link(invocation.args).await?;
                self.link_plan(caller, plan).await
            }
            "reply" => self.reply(&caller, parse(invocation.args)?).await,
            "resolve" => self.resolve(&caller, parse(invocation.args)?).await,
            "feedback" => self.feedback(&caller, parse(invocation.args)?).await,
            _ => {
                return Err(ToolInvokeError::Recoverable(format!(
                    "unknown reviews tool: {}",
                    invocation.tool
                )))
            }
        };
        result.map_err(tool_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_too_large_together_are_named_with_their_total() {
        let error = plan_error(PlanSourceError::FilesTooLarge { size: 75, max: 50 });
        assert_eq!(
            error.to_string(),
            "invalid_request: the plan's files are too large together: those read so far take 75 bytes as JSON, over the 50 byte limit"
        );
    }
}
