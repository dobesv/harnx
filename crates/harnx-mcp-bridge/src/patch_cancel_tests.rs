//! Cancellation around the call patch, driven from inside the patch so the
//! ordering is fixed rather than timed.

use std::cell::Cell;

use harnx_toolset::ToolInvokeError;
use rmcp::model::CallToolRequestParams;
use tokio_util::sync::CancellationToken;

use super::patch_unless_cancelled;

fn is_cancelled_error(result: &Result<CallToolRequestParams, ToolInvokeError>) -> bool {
    matches!(result, Err(ToolInvokeError::Recoverable(message)) if message == "call cancelled")
}

#[test]
fn cancel_during_the_patch_drops_the_call() {
    let cancel = CancellationToken::new();
    let ran = Cell::new(false);
    let result = patch_unless_cancelled(&cancel, CallToolRequestParams::new("lookup"), |params| {
        ran.set(true);
        cancel.cancel();
        Ok(params)
    });
    assert!(ran.get(), "the patch runs when the call starts uncancelled");
    assert!(is_cancelled_error(&result), "{result:?}");
}

#[test]
fn a_cancelled_call_skips_the_patch() {
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = patch_unless_cancelled(&cancel, CallToolRequestParams::new("lookup"), |_| {
        panic!("the patch must not run for a cancelled call")
    });
    assert!(is_cancelled_error(&result), "{result:?}");
}

#[test]
fn an_uncancelled_call_gets_the_patched_params() {
    let cancel = CancellationToken::new();
    let result = patch_unless_cancelled(&cancel, CallToolRequestParams::new("lookup"), |_| {
        Ok(CallToolRequestParams::new("patched"))
    })
    .expect("not cancelled");
    assert_eq!(result.name, "patched");
}

#[test]
fn a_patch_failure_is_returned_unchanged() {
    let cancel = CancellationToken::new();
    let result = patch_unless_cancelled(&cancel, CallToolRequestParams::new("lookup"), |_| {
        Err(ToolInvokeError::Recoverable("patch failed".into()))
    });
    assert!(
        matches!(&result, Err(ToolInvokeError::Recoverable(message)) if message == "patch failed"),
        "{result:?}"
    );
}
