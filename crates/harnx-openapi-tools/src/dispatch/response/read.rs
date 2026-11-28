use reqwest::{header::CONTENT_ENCODING, Method, Response};

use super::{
    super::{
        error::{DispatchError, DispatchResult},
        limits::{DispatchLimits, BODY_BYTES},
    },
    Encoding,
};

pub(super) async fn read_body(
    response: &mut Response,
    method: &Method,
    limits: DispatchLimits,
    encoding: Encoding,
) -> DispatchResult<Vec<u8>> {
    let status = response.status();
    if method == Method::HEAD || matches!(status.as_u16(), 204 | 205 | 304) {
        return Ok(Vec::new());
    }
    // We don't negotiate compression. Do not forward an encoded archive of
    // uninspected response bytes under the assumption it contains no echoes.
    if response
        .headers()
        .get_all(CONTENT_ENCODING)
        .iter()
        .any(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"))
    {
        return Err(DispatchError::transport(
            "upstream used an unsupported HTTP content encoding",
        ));
    }
    let cap = if status.is_success() || status.is_redirection() {
        match encoding {
            Encoding::Binary => {
                const BASE64_INPUT_BYTES: usize = 3;
                const DUPLICATED_BASE64_CHARS: usize = 8;
                (limits.reply_limit() / DUPLICATED_BASE64_CHARS * BASE64_INPUT_BYTES)
                    .min(BODY_BYTES)
            }
            Encoding::Text => (limits.reply_limit() / 2).min(BODY_BYTES),
            Encoding::Json => BODY_BYTES,
        }
    } else {
        BODY_BYTES
    };
    read_bounded(response, cap).await
}

async fn read_bounded(response: &mut Response, cap: usize) -> DispatchResult<Vec<u8>> {
    let exceeded = || DispatchError::limit("HTTP response body exceeds the inline download budget");
    if response
        .content_length()
        .is_some_and(|len| len > cap as u64)
    {
        return Err(exceeded());
    }
    let mut data = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| DispatchError::network(&error))?
    {
        if chunk.len() > cap.saturating_sub(data.len()) {
            return Err(exceeded());
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}
