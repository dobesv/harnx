//! All of this crate's integration tests, built as one binary. A separate
//! binary per file links the whole dependency graph again for each, which
//! dominated build time; nextest still runs every test in its own process.

mod gh_comment_templates;
mod mcp_http_client;
mod plan_publishing;
mod pr_waiter;
mod review_records;
mod rollback;
mod script_results;
mod tool_templates;
