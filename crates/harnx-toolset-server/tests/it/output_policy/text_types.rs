//! Oversized resources whose type is text without being `text/*`.

use super::*;

const CAP: usize = 1_200;
const TEXT_TYPES: [&str; 3] = [
    "application/javascript",
    "application/ld+json",
    "image/svg+xml",
];

/// One oversized resource holding `payload` under `field` ("text" or "blob").
async fn bound_resource(broker: &Broker, mime: &str, field: &str, payload: &str) -> Result<Value> {
    let mut resource = json!({"uri": "file:///original", "mimeType": mime});
    resource[field] = payload.into();
    let result = broker
        .limits(cap(CAP))
        .normalize(
            json!({"content": [{"type": "resource", "resource": resource}]}),
            Some(&session()),
        )
        .await?;
    bounded(&result, CAP);
    Ok(result["content"][0].clone())
}

#[tokio::test]
async fn text_resources_keep_their_type_and_read_back() -> Result<()> {
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let source = "needle line\n".repeat(500);
    for mime in TEXT_TYPES {
        let part = bound_resource(&broker, mime, "text", &source).await?;
        let preview = part["resource"]["text"].as_str().context("preview")?;
        assert!(preview.contains("using grep"), "{mime}: {preview}");
        let url = cid_in(preview);
        let expected = (source.clone().into_bytes(), mime.to_owned());
        assert_eq!(broker.stored(&url).await?, expected);
        let read = broker.read(&url, json!({"offset": 2, "limit": 1})).await?;
        assert!(read.to_string().contains("needle line"), "{mime}: {read}");
    }
    Ok(())
}

#[tokio::test]
async fn blob_hints_promise_text_only_for_utf8_bytes() -> Result<()> {
    let Some(broker) = Broker::start().await? else {
        return Ok(());
    };
    let utf8 = "needle line\n".repeat(500).into_bytes();
    let latin1 = b"caf\xe9 ".repeat(1_000);
    for mime in TEXT_TYPES {
        for (bytes, expected, unexpected) in [
            (&utf8, "using grep", "/attachments/"),
            (&latin1, "/attachments/", "using grep"),
        ] {
            let link = bound_resource(&broker, mime, "blob", &STANDARD.encode(bytes)).await?;
            let hint = link["description"].as_str().context("description")?;
            assert!(hint.contains(expected), "{mime}: {hint}");
            assert!(!hint.contains(unexpected), "{mime}: {hint}");
            assert!(!hint.contains("as an image"), "{mime}: {hint}");
            assert_eq!(link["mimeType"], mime);
            let url = CidUrl::parse(link["uri"].as_str().context("uri")?)?;
            assert_eq!(broker.stored(&url).await?, (bytes.clone(), mime.to_owned()));
        }
    }
    Ok(())
}
