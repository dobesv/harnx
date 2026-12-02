//! Script mode (#3200): an image whose marker line a successful `bash` script
//! prints to stdout reaches the vision model, through a real worker turn, a
//! real `harnx-fs-tools` server and NATS media storage. Redirecting the output
//! keeps it away.

use super::*;
use harnx_core::session::SessionLogEntry;

const SESSION: &str = "scr123";
const CALL: &str = "script-1";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in super::super) enum Case {
    /// A small PNG: the inner `fs_read` result is inline, so this run's media
    /// store writes it (a Stored candidate).
    Inline,
    /// A PNG over the native reply limit: `fs_read` returns a `cid:media:`
    /// link, which the run fetches and re-stores (a PassThrough candidate).
    Link,
    /// The marker goes to `/dev/null`; nothing is shown.
    Redirected,
}

pub(in super::super) async fn exercise(case: Case) -> Result<()> {
    require_nextest();
    let env = ResultEnvironment::start().await?;
    let source = Source::fs()?;
    let toolset = NativeToolset::new(&env, &source);
    let _child = toolset.start().await?;
    let small = base64_decode(SMALL_PNG)?;
    let bytes = match case {
        Case::Link => large_png(&small),
        Case::Inline | Case::Redirected => small,
    };
    if case == Case::Link {
        assert!(bytes.len() > toolset.client().max_payload());
    }
    let arguments = source.add_image("shown", &bytes).await?;
    // A Windows temp path has backslashes, which BashKit reads as escapes.
    let path = shell_words::quote(arguments["path"].as_str().context("image path")?);
    let script = match case {
        Case::Redirected => format!("fs_read --path {path} > /dev/null"),
        Case::Inline | Case::Link => format!("fs_read --path {path}"),
    };
    let provider = CapturedProvider::start_with_arguments(
        vec![("bash", CALL, json!({ "script": script }).to_string())],
        "image seen",
    )
    .await?;
    let session = ProviderSession::create_script_mode(
        &env,
        SessionSpec {
            id: SESSION,
            api_base: &provider.base,
            supports_vision: true,
        },
        &["fs_read"],
    )
    .await?;

    session.run_turn(None).await?;
    let requests = provider.finish().await?;
    assert_eq!(requests.len(), 2, "tool call, then the result");
    assert!(request_images(&requests[0]).is_empty());
    let images = request_images(&requests[1]);
    let output = stored_bash_result(&env, &session.key).await?;
    let content = output["content"].as_array().context("bash content")?;
    let report = content[0]["text"].as_str().context("bash report")?;
    assert!(report.contains("exit_code: 0"), "{report}");
    assert!(
        report.contains("[attachment: cid:media:") || case == Case::Redirected,
        "{report}"
    );
    assert!(
        !output.to_string().contains(&base64_encode(&bytes[..48])),
        "image bytes stored in the session log"
    );
    if case == Case::Redirected {
        assert!(images.is_empty(), "redirected image reached the model");
        assert_eq!(content.len(), 1, "{output}");
        return Ok(());
    }
    assert_eq!(images.len(), 1, "{}", requests[1]);
    let data = images[0]
        .strip_prefix("data:image/png;base64,")
        .context("PNG data URL")?;
    assert!(
        base64_decode(data)? == bytes,
        "provider image bytes changed"
    );
    assert_eq!(content.len(), 2, "{output}");
    assert_eq!(content[1]["type"], "resource_link");
    assert_eq!(content[1]["mimeType"], PNG);
    let uri = content[1]["uri"].as_str().context("link uri")?;
    assert!(uri.starts_with("cid:media:"), "{uri}");
    Ok(())
}

/// The `bash` result as the session log stored it.
async fn stored_bash_result(env: &ResultEnvironment, key: &str) -> Result<Value> {
    let log = harnx_runtime::nats_session_log::NatsSessionLog::new_with_replicas(
        env.js.clone(),
        key.to_string(),
        1,
    );
    log.load_events_async()
        .await?
        .into_iter()
        .find_map(|(_, entry)| match entry {
            SessionLogEntry::ToolResults { results, .. } => results
                .into_iter()
                .find(|result| result.id.as_deref() == Some(CALL))
                .map(|result| result.output),
            _ => None,
        })
        .context("stored bash result")
}
