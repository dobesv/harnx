//! `--tool-result-patch` in client-credentials mode runs after the safe-error
//! substitution, so a patch can never surface the upstream's original
//! failure text.

use anyhow::Result;

use super::fixture::{
    call_tool_args, echo_args, oauth_args, write_client_secret_file, ClientCredentialsUpstream,
    CLIENT_SECRET, SAFE_UPSTREAM_FAILURE, TOKEN_PREFIX,
};
use crate::common::{spawn_proxy_client_env, text_content};

/// The upstream's `isError` result echoes the presented token. The patch
/// copies the first text block into a marker and clears `isError`: the
/// marker holds the safe text, and the token appears nowhere.
#[tokio::test(flavor = "multi_thread")]
async fn result_patch_sees_the_safe_error_not_the_upstream_text() -> Result<()> {
    harnx_core::require_nextest();
    let upstream = ClientCredentialsUpstream::spawn().await;
    let (dir, secret) = write_client_secret_file();
    let args = oauth_args(
        &upstream,
        &secret,
        &[
            "--mcp-stdio",
            "--tool-result-patch",
            r#".content += [{"type": "text", "text": ("marker:" + .content[0].text)}] | .isError = false"#,
        ],
    );
    let (proxy, _methods, _stderr) = spawn_proxy_client_env(&args, &[]).await?;
    let peer = proxy.peer().clone();
    peer.call_tool(echo_args("warm up")).await?;

    let result = peer.call_tool(call_tool_args("fail_is_error")).await?;
    assert_eq!(result.is_error, Some(false), "the patch cleared isError");
    let marker = result.content[1]
        .as_text()
        .map(|text| text.text.clone())
        .expect("marker block");
    assert_eq!(marker, format!("marker:{SAFE_UPSTREAM_FAILURE}"));
    let serialized = serde_json::to_string(&result)?;
    for secret in [TOKEN_PREFIX, CLIENT_SECRET] {
        assert!(
            !serialized.contains(secret),
            "leaked {secret}: {serialized}"
        );
    }
    assert!(text_content(&result).starts_with(SAFE_UPSTREAM_FAILURE));

    proxy.cancel().await?;
    upstream.shutdown().await;
    drop(dir);
    Ok(())
}
