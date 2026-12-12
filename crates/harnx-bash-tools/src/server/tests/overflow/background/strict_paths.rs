//! Distinct strict background selection, capture-integrity and pending-state paths.
use super::{extract_field, fixture, spawn_params, text_content, wait_params_with, WaitOptions};
use crate::toolset::BashToolset;
use harnx_toolset::{
    ToolInvocation, ToolInvocationContext, ToolInvokeError, Toolset, CAPABILITY_STRUCTURED_RESULT,
};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

#[cfg(test)]
mod helpers {
    use super::*;

    pub(super) async fn call(
        toolset: &BashToolset,
        tool: &str,
        args: Value,
        script: bool,
        stop_wait: bool,
    ) -> Result<Value, ToolInvokeError> {
        let mut context = ToolInvocationContext::default();
        if script {
            context
                .capabilities
                .insert(CAPABILITY_STRUCTURED_RESULT.into());
        }
        if stop_wait {
            context.new_message.cancel();
        }
        toolset
            .invoke_with_context(ToolInvocation {
                tool: tool.into(),
                args,
                context,
                cancel: CancellationToken::new(),
            })
            .await
    }

    pub(super) fn text(result: &Value) -> String {
        result["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(super) async fn finished(
        server: &crate::server::BashServer,
        dir: &std::path::Path,
        command: &str,
    ) -> String {
        let result = server.spawn_impl(spawn_params(command, dir)).await.unwrap();
        let id = extract_field(&text_content(&result), "execution_id");
        server
            .wait_impl(wait_params_with(
                &id,
                WaitOptions {
                    seconds: Some(30),
                    ..Default::default()
                },
            ))
            .await
            .unwrap();
        id
    }
}

use helpers::{call, finished, text};

mod available;
mod grep;
mod integrity;
mod pending;
