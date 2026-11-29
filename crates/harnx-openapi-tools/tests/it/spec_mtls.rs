//! Explicit spec-fetch client identity, independent of API credentials.

use std::sync::Arc;

use harnx_openapi_tools::{cli::ServerCli, load_document, LoadLimits, SpecFetchPolicy, SpecSource};
use harnx_toolset::Toolset;

use crate::dispatch_recorder::{
    assert_listener_untouched, MockRecorder, PlannedResponse, TlsFixture,
};

const SPEC: &str = include_str!("../fixtures/hosting.json");

async fn spec_server(tls: &TlsFixture) -> MockRecorder {
    MockRecorder::spawn_https(
        tls.acceptor(true),
        Arc::new(|_| PlannedResponse::json("200 OK", vec![], SPEC)),
    )
    .await
}

fn policy(tls: &TlsFixture, server: &MockRecorder) -> SpecFetchPolicy {
    SpecFetchPolicy::new()
        .with_ca(&tls.ca)
        .allow_destination("127.0.0.1", Some(server.port))
}

#[tokio::test]
async fn cli_fetches_mtls_spec_with_independent_identity() {
    let tls = TlsFixture::generate();
    let server = spec_server(&tls).await;
    let cli = ServerCli::parse(&[
        "harnx-openapi-tools".into(),
        "--spec-url".into(),
        server.url("/spec.json"),
        "--spec-tls-cert".into(),
        tls.cert.display().to_string(),
        format!("--spec-tls-key={}", tls.key.display()),
        "--tls-ca".into(),
        tls.ca.display().to_string(),
        "--allow-destination=127.0.0.1".into(),
        "--list-tools".into(),
        // API identity must not be loaded for a spec fetch.
        "--tls-cert=/missing/api-cert.pem".into(),
        "--tls-key=/missing/api-key.pem".into(),
        "--bearer-token=api-secret".into(),
    ])
    .unwrap();
    let dispatcher = cli.build_dispatcher().await.unwrap();
    assert!(!dispatcher.tools().is_empty());
    assert_eq!(server.peer_certs_seen(), [true]);
    assert_eq!(server.request_count(), 1);
    assert!(server.requests()[0].header("Authorization").is_none());
}

#[tokio::test]
async fn mtls_spec_rejects_missing_and_untrusted_client_identity() {
    let tls = TlsFixture::generate();
    let other = TlsFixture::generate();
    let server = spec_server(&tls).await;
    let source = SpecSource::remote(&server.url("/private-schema?secret=sentinel")).unwrap();
    for policy in [
        policy(&tls, &server),
        policy(&tls, &server).with_identity(&other.cert, &other.key),
        // A valid identity does not bypass verification of the spec server.
        SpecFetchPolicy::new()
            .allow_destination("127.0.0.1", Some(server.port))
            .with_identity(&tls.cert, &tls.key),
    ] {
        let error = load_document(&source, &policy, &LoadLimits::default())
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("private-schema"), "{error}");
        assert!(!error.contains("sentinel"), "{error}");
    }
    assert_eq!(server.request_count(), 0);
}

#[tokio::test]
async fn cli_does_not_inherit_api_identity_for_spec_fetch() {
    let tls = TlsFixture::generate();
    let server = spec_server(&tls).await;
    let cli = ServerCli::parse(&[
        "harnx-openapi-tools".into(),
        "--spec-url".into(),
        server.url("/spec.json"),
        format!("--tls-cert={}", tls.cert.display()),
        format!("--tls-key={}", tls.key.display()),
        format!("--tls-ca={}", tls.ca.display()),
        "--allow-destination=127.0.0.1".into(),
        "--list-tools".into(),
    ])
    .unwrap();
    let error = cli
        .build_dispatcher()
        .await
        .err()
        .expect("spec requires explicit identity");
    assert!(error.to_string().contains("spec fetch"), "{error}");
    assert_eq!(server.request_count(), 0);
}

#[tokio::test]
async fn mtls_spec_setup_errors_are_redacted_before_connecting() {
    let tls = TlsFixture::generate();
    let server = spec_server(&tls).await;
    let source = SpecSource::remote(&server.url("/spec.json")).unwrap();
    let invalid = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(invalid.path(), "private-key-sentinel").unwrap();
    for key in [
        invalid.path(),
        std::path::Path::new("/missing/key-sentinel"),
    ] {
        let error = load_document(
            &source,
            &policy(&tls, &server).with_identity(&tls.cert, key),
            &LoadLimits::default(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("TLS identity or CA"), "{error}");
        assert!(!error.contains("sentinel"), "{error}");
        assert!(
            !error.contains(&invalid.path().display().to_string()),
            "{error}"
        );
    }
    assert_eq!(server.accept_count(), 0);
}

#[tokio::test]
async fn mtls_spec_redirect_does_not_connect_to_redirect_target() {
    let tls = TlsFixture::generate();
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = spec_server(&tls).await;
    server.enqueue(PlannedResponse::empty(
        "302 Found",
        vec![(
            "Location",
            &format!("https://{}/other", target.local_addr().unwrap()),
        )],
    ));
    let source = SpecSource::remote(&server.url("/spec.json")).unwrap();
    let error = load_document(
        &source,
        &policy(&tls, &server).with_identity(&tls.cert, &tls.key),
        &LoadLimits::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(error.contains("redirects are never followed"), "{error}");
    assert_eq!(server.peer_certs_seen(), [true]);
    assert_listener_untouched(&target).await;
}

#[tokio::test]
async fn local_listing_does_not_read_spec_tls_files() {
    let cli = ServerCli::parse(&[
        "harnx-openapi-tools".into(),
        "--spec".into(),
        crate::common::fixture_path("hosting.json")
            .display()
            .to_string(),
        "--list-tools".into(),
        "--spec-tls-cert=/missing/spec-cert.pem".into(),
        "--spec-tls-key=/missing/spec-key.pem".into(),
        "--tls-ca=/missing/ca.pem".into(),
    ])
    .unwrap();
    assert!(!cli.build_dispatcher().await.unwrap().tools().is_empty());
}
