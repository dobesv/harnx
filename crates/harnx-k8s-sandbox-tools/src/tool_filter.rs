//! Applies the `--enable-tool` glob filter to every toolset the gateway serves.

use std::sync::Arc;

use harnx_toolset::Toolset;
use harnx_toolset_server::globset::GlobSet;
use harnx_toolset_server::{ArcToolsetWrapper, FilteredToolset};

/// Wraps each toolset so that it lists and dispatches only the tools `filter`
/// matches. Without a filter the toolsets are returned unchanged.
pub fn filter_toolsets(
    toolsets: Vec<Arc<dyn Toolset>>,
    filter: Option<&GlobSet>,
) -> Vec<Arc<dyn Toolset>> {
    let Some(filter) = filter else {
        return toolsets;
    };
    toolsets
        .into_iter()
        .map(|toolset| {
            let filtered = FilteredToolset::new(ArcToolsetWrapper(toolset), filter.clone());
            Arc::new(filtered) as Arc<dyn Toolset>
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use harnx_fs_tools::FsToolset;
    use harnx_toolset::ToolInvokeError;
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    fn filtered(patterns: &[&str]) -> Arc<dyn Toolset> {
        let patterns: Vec<_> = patterns.iter().map(|pattern| pattern.to_string()).collect();
        let filter = harnx_toolset_server::compile_enable_globs(&patterns).unwrap();
        let toolset = Arc::new(FsToolset::new(Default::default()));
        filter_toolsets(vec![toolset], filter.as_ref()).remove(0)
    }

    fn names(toolset: &Arc<dyn Toolset>) -> Vec<String> {
        toolset.tools().into_iter().map(|tool| tool.name).collect()
    }

    async fn error(toolset: &Arc<dyn Toolset>, tool: &str) -> String {
        match toolset
            .invoke(tool, json!({}), CancellationToken::new())
            .await
        {
            Err(ToolInvokeError::Recoverable(message) | ToolInvokeError::Fatal(message)) => message,
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[test]
    fn without_a_filter_every_tool_stays() {
        let all = names(&filtered(&[]));
        assert!(all.contains(&"read".to_string()) && all.contains(&"write".to_string()));
    }

    #[tokio::test]
    async fn a_filter_limits_listing_and_dispatch() {
        let toolset = filtered(&["re[a]d", "gr*"]);
        assert_eq!(names(&toolset), ["read", "grep"]);
        // `read` runs and objects to its arguments; `write` is refused.
        assert!(error(&toolset, "read").await.contains("path"));
        let refused = error(&toolset, "write").await;
        assert!(
            refused.contains("is not available on this server"),
            "{refused}"
        );
    }
}
