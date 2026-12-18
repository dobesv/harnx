// SPDX-License-Identifier: MIT OR Apache-2.0

//! The [`Toolset`] face of [`ReviewTools`]: argument parsing and tool-name dispatch.

use super::{caller::caller, ReviewTools, TOOLSET_NAME};
use crate::error::Error;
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

#[async_trait]
impl Toolset for ReviewTools {
    fn name(&self) -> &str {
        TOOLSET_NAME
    }

    fn tools(&self) -> Vec<ToolSpec> {
        super::specs::all()
    }

    async fn invoke(
        &self,
        _tool: &str,
        _args: Value,
        _cancel: CancellationToken,
    ) -> std::result::Result<Value, ToolInvokeError> {
        Err(ToolInvokeError::Recoverable(
            "session_unattested: reviews tools need the calling harnx session; call them from a harnx agent turn".into(),
        ))
    }

    async fn invoke_with_context(
        &self,
        invocation: ToolInvocation,
    ) -> std::result::Result<Value, ToolInvokeError> {
        let caller = caller(&invocation.context)?;
        let result = match invocation.tool.as_str() {
            "link" => self.link(caller, parse(invocation.args)?).await,
            "link_plan" => self.link_plan(caller, parse(invocation.args)?).await,
            "reply" => self.reply(&caller, parse(invocation.args)?).await,
            "resolve" => self.resolve(&caller, parse(invocation.args)?).await,
            "feedback" => self.feedback(&caller, parse(invocation.args)?).await,
            other => {
                return Err(ToolInvokeError::Recoverable(format!(
                    "unknown reviews tool: {other}"
                )))
            }
        };
        result.map_err(tool_error)
    }
}
