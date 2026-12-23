// SPDX-License-Identifier: MIT OR Apache-2.0

use std::{io::Write, path::PathBuf};

use harnx_core::config_data::ConfigData;
use harnx_runtime::config::Config;

use crate::attachment_origin::{
    AttachmentOrigin, SecretInputs, Verdict, SECRET_ENV, SECRET_FILE_ENV, TOKEN_LIFETIME_SECS,
};

const SECRET: &str = "0123456789abcdef0123456789abcdef-secret";
const OTHER_SECRET: &str = "fedcba9876543210fedcba9876543210-other";
const CID: &str =
    "cid:media:plain:cidtest:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const PUBLIC: &str = "https://harnx.example/";
const BASE: &str = "https://harnx-files.example/";
const NOW: u64 = 1_800_000_000;

fn config(base: Option<&str>, addr: Option<&str>, public: Option<&str>) -> Config {
    Config {
        data: ConfigData {
            serve_attachment_base: base.map(str::to_string),
            serve_attachment_addr: addr.map(str::to_string),
            serve_public_url: public.map(str::to_string),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn direct(secret: &str) -> SecretInputs {
    SecretInputs {
        direct: Some(secret.to_string()),
        ..Default::default()
    }
}

fn secret_file(contents: &[u8]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("secret");
    std::fs::File::create(&path)
        .unwrap()
        .write_all(contents)
        .unwrap();
    (dir, path)
}

fn origin() -> AttachmentOrigin {
    AttachmentOrigin::new(BASE, "127.0.0.1:8001".parse().unwrap(), PUBLIC, SECRET).unwrap()
}

fn error_of(config: &Config, secret: &SecretInputs) -> String {
    error_chain(
        AttachmentOrigin::resolve(config, secret).expect_err("configuration should be rejected"),
    )
}

/// The startup error from the environment, rendered with its causes.
fn from_config_error(config: &Config) -> String {
    error_chain(AttachmentOrigin::from_config(config, None).unwrap_err())
}

fn error_chain(error: anyhow::Error) -> String {
    format!("{error:#}")
}

/// Set or, with `None`, remove an environment variable.
// qual:allow(complexity, unsafe) reason: "nextest runs each test in its own process, so these env changes can't race"
fn set_env(name: &str, value: Option<&std::ffi::OsStr>) {
    // Nextest runs each test in its own process; no other test shares this env.
    match value {
        Some(value) => unsafe { std::env::set_var(name, value) },
        None => unsafe { std::env::remove_var(name) },
    }
}

#[test]
fn attachment_origin_resolves_a_valid_configuration() {
    let config = config(
        Some(BASE),
        Some("127.0.0.1:9001"),
        Some("https://harnx.example/app/"),
    );
    let origin = AttachmentOrigin::resolve(&config, &direct(SECRET))
        .unwrap()
        .unwrap();
    assert_eq!(origin.base().as_str(), BASE);
    assert_eq!(origin.addr(), "127.0.0.1:9001".parse().unwrap());
    assert_eq!(origin.public_url(), "https://harnx.example/app");
    assert!(!format!("{origin:?}").contains(SECRET));
}

#[test]
fn attachment_origin_addr_defaults_to_loopback_8001() {
    let config = config(Some(BASE), None, Some(PUBLIC));
    let origin = AttachmentOrigin::resolve(&config, &direct(SECRET))
        .unwrap()
        .unwrap();
    assert_eq!(origin.addr(), "127.0.0.1:8001".parse().unwrap());
}

#[test]
fn attachment_origin_blank_addr_with_a_base_uses_the_default() {
    for blank in ["", "  ", "\t"] {
        let config = config(Some(BASE), Some(blank), Some(PUBLIC));
        let origin = AttachmentOrigin::resolve(&config, &direct(SECRET))
            .unwrap()
            .unwrap();
        assert_eq!(origin.addr(), "127.0.0.1:8001".parse().unwrap());
    }
}

#[test]
fn attachment_origin_secret_inputs_debug_hides_the_direct_secret() {
    let (_dir, path) = secret_file(SECRET.as_bytes());
    let inputs = SecretInputs {
        direct: Some(SECRET.to_string()),
        file_cli: Some(path),
        ..Default::default()
    };
    let shown = format!("{inputs:?}");
    assert!(!shown.contains(SECRET), "{shown}");
    assert!(shown.contains("[REDACTED]"));
}

#[test]
fn attachment_origin_is_none_without_any_attachment_setting() {
    let config = config(None, None, Some(PUBLIC));
    assert!(AttachmentOrigin::resolve(&config, &SecretInputs::default())
        .unwrap()
        .is_none());
    // Blank values count as unset.
    let blank = config_blank();
    assert!(AttachmentOrigin::resolve(&blank, &SecretInputs::default())
        .unwrap()
        .is_none());
}

fn config_blank() -> Config {
    config(Some("  "), Some(""), None)
}

#[test]
fn attachment_origin_rejects_addr_or_secret_without_a_base() {
    let addr_only = config(None, Some("127.0.0.1:8001"), Some(PUBLIC));
    assert!(error_of(&addr_only, &SecretInputs::default()).contains("serve_attachment_base"));

    let no_base = config(None, None, Some(PUBLIC));
    assert!(error_of(&no_base, &direct(SECRET)).contains("serve_attachment_base"));
    let (_dir, path) = secret_file(SECRET.as_bytes());
    let by_file = SecretInputs {
        file_cli: Some(path),
        ..Default::default()
    };
    assert!(error_of(&no_base, &by_file).contains("serve_attachment_base"));
}

#[test]
fn attachment_origin_rejects_a_base_without_a_secret() {
    let config = config(Some(BASE), None, Some(PUBLIC));
    let error = error_of(&config, &SecretInputs::default());
    assert!(error.contains("signing secret"), "{error}");
}

#[test]
fn attachment_origin_rejects_a_direct_secret_together_with_a_file() {
    let (_dir, path) = secret_file(SECRET.as_bytes());
    let config = config(Some(BASE), None, Some(PUBLIC));
    for inputs in [
        SecretInputs {
            file_env: Some(path.clone()),
            ..direct(SECRET)
        },
        SecretInputs {
            file_cli: Some(path.clone()),
            ..direct(SECRET)
        },
    ] {
        let error = error_of(&config, &inputs);
        assert!(error.contains("not both"), "{error}");
        assert!(!error.contains(SECRET), "{error}");
    }
}

#[test]
fn attachment_origin_rejects_short_blank_and_control_character_secrets() {
    let config = config(Some(BASE), None, Some(PUBLIC));
    let short = "short-secret-value";
    let error = error_of(&config, &direct(short));
    assert!(error.contains("at least 32 bytes"), "{error}");
    assert!(!error.contains(short), "{error}");

    let with_control = format!("{SECRET}\nsecond-line");
    let error = error_of(&config, &direct(&with_control));
    assert!(error.contains("control characters"), "{error}");
    assert!(!error.contains(SECRET), "{error}");

    // 31 bytes after trimming is short even when padding reaches 32.
    let padded = format!("  {}  ", "x".repeat(31));
    assert!(error_of(&config, &direct(&padded)).contains("at least 32 bytes"));

    let (_dir, path) = secret_file(b" \n\t\n");
    let blank_file = SecretInputs {
        file_cli: Some(path),
        ..Default::default()
    };
    assert!(error_of(&config, &blank_file).contains("is empty"));
}

#[test]
fn attachment_origin_secret_file_is_trimmed() {
    let (_dir, path) = secret_file(format!("\n  {SECRET}  \r\n").as_bytes());
    let config = config(Some(BASE), None, Some(PUBLIC));
    let from_file = AttachmentOrigin::resolve(
        &config,
        &SecretInputs {
            file_env: Some(path),
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();
    let (exp, sig) = from_file.sign(CID, NOW);
    assert_eq!(origin().verify(exp, &sig, CID, NOW), Verdict::Valid);
}

#[test]
fn attachment_origin_rejects_oversized_unreadable_and_non_utf8_secret_files() {
    let config = config(Some(BASE), None, Some(PUBLIC));
    let from = |path: PathBuf| SecretInputs {
        file_cli: Some(path),
        ..Default::default()
    };

    let (_dir, big) = secret_file(&vec![b'a'; 4097]);
    assert!(error_of(&config, &from(big)).contains("larger than 4096"));
    // Exactly 4096 bytes is within the bound.
    let (_dir, limit) = secret_file(&vec![b'a'; 4096]);
    assert!(AttachmentOrigin::resolve(&config, &from(limit)).is_ok());

    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("does-not-exist-secret");
    let error = error_of(&config, &from(missing.clone()));
    assert!(error.contains("can't be opened"), "{error}");
    assert!(!error.contains("does-not-exist-secret"), "{error}");
    // Unix opens a directory and fails to read it; Windows refuses to open it.
    let failure = if cfg!(windows) {
        "can't be opened"
    } else {
        "can't be read"
    };
    let error = error_of(&config, &from(dir.path().to_path_buf()));
    assert!(error.contains(failure), "{error}");
    let dir_name = dir.path().file_name().unwrap().to_str().unwrap();
    assert!(!error.contains(dir_name), "{error}");

    let (_dir, binary) = secret_file(&[0xff, 0xfe, 0xfd, b'a']);
    assert!(error_of(&config, &from(binary)).contains("UTF-8"));
}

#[test]
fn attachment_origin_cli_secret_file_overrides_the_env_file() {
    let (_cli_dir, cli_path) = secret_file(SECRET.as_bytes());
    let (_env_dir, env_path) = secret_file(OTHER_SECRET.as_bytes());
    let config = config(Some(BASE), None, Some(PUBLIC));
    let origin = AttachmentOrigin::resolve(
        &config,
        &SecretInputs {
            direct: None,
            file_env: Some(env_path.clone()),
            file_cli: Some(cli_path),
        },
    )
    .unwrap()
    .unwrap();
    let (exp, sig) = origin.sign(CID, NOW);
    assert_eq!(self::origin().verify(exp, &sig, CID, NOW), Verdict::Valid);

    // The env file alone is used when there's no flag.
    let env_only = AttachmentOrigin::resolve(
        &config,
        &SecretInputs {
            file_env: Some(env_path),
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();
    let (exp, sig) = env_only.sign(CID, NOW);
    assert_eq!(self::origin().verify(exp, &sig, CID, NOW), Verdict::Invalid);

    // A broken env file doesn't matter when the flag wins.
    let dir = tempfile::tempdir().unwrap();
    let (_dir, good) = secret_file(SECRET.as_bytes());
    assert!(AttachmentOrigin::resolve(
        &config,
        &SecretInputs {
            direct: None,
            file_env: Some(dir.path().join("missing")),
            file_cli: Some(good),
        },
    )
    .is_ok());
}

#[test]
fn attachment_origin_reads_the_secret_from_the_environment() {
    harnx_core::require_nextest();
    let (_dir, path) = secret_file(SECRET.as_bytes());
    let config = config(Some(BASE), None, Some(PUBLIC));
    set_env(SECRET_ENV, Some("   ".as_ref()));
    set_env(SECRET_FILE_ENV, Some(path.as_os_str()));
    let inputs = SecretInputs::from_env(None);
    assert_eq!(inputs.direct, None, "a blank value is unset");
    assert_eq!(inputs.file_env.as_deref(), Some(path.as_path()));
    assert!(AttachmentOrigin::from_config(&config, None)
        .unwrap()
        .is_some());

    set_env(SECRET_ENV, Some(SECRET.as_ref()));
    let error = from_config_error(&config);
    assert!(error.contains("not both"), "{error}");
    set_env(SECRET_ENV, None);
    set_env(SECRET_FILE_ENV, Some("  ".as_ref()));
    let error = from_config_error(&config);
    assert!(error.contains("signing secret"), "{error}");
    set_env(SECRET_FILE_ENV, None);
}

#[test]
fn attachment_origin_requires_the_public_url() {
    let config = config(Some(BASE), None, None);
    let error = error_of(&config, &direct(SECRET));
    assert!(error.contains("serve_public_url"), "{error}");
    let blank = self::config(Some(BASE), None, Some("  "));
    assert!(error_of(&blank, &direct(SECRET)).contains("serve_public_url"));
}

#[test]
fn attachment_origin_rejects_unsafe_bases() {
    for refused in [
        "http://harnx-files.example/",
        "https://user:pw@harnx-files.example/",
        "https://user@harnx-files.example/",
        "https://harnx-files.example/?q=1",
        "https://harnx-files.example/#frag",
        "https://harnx-files.example/files/",
        "https://harnx-files.example/files",
        "https://*.harnx-files.example/",
        "ftp://harnx-files.example/",
        "harnx-files.example",
    ] {
        let config = config(Some(refused), None, Some(PUBLIC));
        let error = error_of(&config, &direct(SECRET));
        assert!(
            error.contains("serve_attachment_base"),
            "{refused}: {error}"
        );
        assert!(!error.contains("pw"), "{refused}: {error}");
    }
}

#[test]
fn attachment_origin_accepts_loopback_http_and_normalizes_the_root() {
    for (base, expected) in [
        ("http://127.0.0.1:9001", "http://127.0.0.1:9001/"),
        ("http://localhost:9001/", "http://localhost:9001/"),
        ("http://[::1]:9001/", "http://[::1]:9001/"),
        (
            "https://harnx-files.example",
            "https://harnx-files.example/",
        ),
    ] {
        let config = config(Some(base), None, Some(PUBLIC));
        let origin = AttachmentOrigin::resolve(&config, &direct(SECRET))
            .unwrap_or_else(|error| panic!("{base}: {error:#}"))
            .unwrap();
        assert_eq!(origin.base().as_str(), expected);
    }
}

#[test]
fn attachment_origin_base_host_must_differ_from_the_public_host() {
    for (base, public) in [
        ("https://harnx.example/", "https://harnx.example/"),
        // Another port is still the same cookie site.
        ("https://harnx.example:8443/", "https://harnx.example/"),
        ("https://harnx.example/", "https://harnx.example:8443/app"),
        ("https://HARNX.example/", "https://harnx.EXAMPLE/"),
        ("http://127.0.0.1:9001/", "http://127.0.0.1:8000/"),
    ] {
        let config = config(Some(base), None, Some(public));
        let error = error_of(&config, &direct(SECRET));
        assert!(
            error.contains("host other than"),
            "{base} vs {public}: {error}"
        );
    }
    // Different hosts are fine, loopback aliases included.
    let config = config(
        Some("http://127.0.0.1:9001/"),
        None,
        Some("http://localhost:8000"),
    );
    assert!(AttachmentOrigin::resolve(&config, &direct(SECRET)).is_ok());
}

#[test]
fn attachment_origin_rejects_an_invalid_addr() {
    let config = config(Some(BASE), Some("not-an-address"), Some(PUBLIC));
    assert!(error_of(&config, &direct(SECRET)).contains("serve_attachment_addr"));
}

#[test]
fn attachment_origin_errors_never_contain_the_secret() {
    let (_dir, path) = secret_file(format!("{SECRET}\u{7}").as_bytes());
    let from_file = SecretInputs {
        file_cli: Some(path),
        ..Default::default()
    };
    let cases = [
        (
            config(None, Some("127.0.0.1:8001"), Some(PUBLIC)),
            direct(SECRET),
        ),
        (config(Some(BASE), None, None), direct(SECRET)),
        (
            config(Some("http://insecure.example/"), None, Some(PUBLIC)),
            direct(SECRET),
        ),
        (
            config(Some("https://harnx.example/"), None, Some(PUBLIC)),
            direct(SECRET),
        ),
        (
            config(Some(BASE), Some("bad"), Some(PUBLIC)),
            direct(SECRET),
        ),
        (config(Some(BASE), None, Some(PUBLIC)), from_file),
        (
            config(Some(BASE), None, Some(PUBLIC)),
            direct(&format!("{SECRET}\nmore")),
        ),
    ];
    for (config, inputs) in cases {
        let error = AttachmentOrigin::resolve(&config, &inputs).expect_err("rejected");
        assert!(!format!("{error:#}").contains(SECRET), "{error:#}");
    }
}

#[test]
fn attachment_origin_signs_with_a_ten_minute_expiry() {
    let origin = origin();
    let (exp, sig) = origin.sign(CID, NOW);
    assert_eq!(TOKEN_LIFETIME_SECS, 600);
    assert_eq!(exp, NOW + 600);
    assert_eq!(origin.verify(exp, &sig, CID, NOW), Verdict::Valid);
    // Unpadded base64url of a 32-byte HMAC-SHA256.
    assert_eq!(sig.len(), 43);
    assert!(sig
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'));
    assert_eq!(origin.sign(CID, NOW), (exp, sig));
    assert_ne!(origin.sign(CID, NOW + 1).1, origin.sign(CID, NOW).1);
}

#[test]
fn attachment_origin_rejects_modified_tokens() {
    let origin = origin();
    let (exp, sig) = origin.sign(CID, NOW);
    let other_cid = CID.replace("cidtest", "cidtesu");
    assert_eq!(origin.verify(exp, &sig, &other_cid, NOW), Verdict::Invalid);
    assert_eq!(origin.verify(exp + 1, &sig, CID, NOW), Verdict::Invalid);
    assert_eq!(origin.verify(exp - 1, &sig, CID, NOW), Verdict::Invalid);
    let mut flipped = sig.clone().into_bytes();
    flipped[0] = if flipped[0] == b'A' { b'B' } else { b'A' };
    let flipped = String::from_utf8(flipped).unwrap();
    assert_eq!(origin.verify(exp, &flipped, CID, NOW), Verdict::Invalid);
    for malformed in [
        "",
        "!!!",
        &sig[..sig.len() - 1],
        &format!("{sig}A"),
        &format!("{sig}="),
    ] {
        assert_eq!(
            origin.verify(exp, malformed, CID, NOW),
            Verdict::Invalid,
            "{malformed}"
        );
    }
    // Another secret signs a different token.
    let stranger = AttachmentOrigin::new(
        BASE,
        "127.0.0.1:8001".parse().unwrap(),
        PUBLIC,
        OTHER_SECRET,
    )
    .unwrap();
    let (exp, sig) = stranger.sign(CID, NOW);
    assert_eq!(origin.verify(exp, &sig, CID, NOW), Verdict::Invalid);
}

#[test]
fn attachment_origin_expiry_is_inclusive_and_needs_an_authentic_token() {
    let origin = origin();
    let (exp, sig) = origin.sign(CID, NOW);
    assert_eq!(origin.verify(exp, &sig, CID, exp), Verdict::Valid);
    assert_eq!(origin.verify(exp, &sig, CID, exp + 1), Verdict::Expired);
    assert_eq!(
        origin.verify(exp, &sig, CID, exp + 86_400),
        Verdict::Expired
    );
    // Expired and tampered is Invalid, not Expired.
    let other_cid = CID.replace("cidtest", "cidtesu");
    assert_eq!(
        origin.verify(exp, &sig, &other_cid, exp + 1),
        Verdict::Invalid
    );
    assert_eq!(origin.verify(exp, "AAAA", CID, exp + 1), Verdict::Invalid);
    // Extending the expiry of a captured token doesn't work either.
    assert_eq!(
        origin.verify(exp + 3600, &sig, CID, exp + 1),
        Verdict::Invalid
    );
}

#[test]
fn attachment_origin_replicas_with_one_secret_accept_each_others_tokens() {
    let config = config(Some(BASE), None, Some(PUBLIC));
    let (_dir, path) = secret_file(SECRET.as_bytes());
    let replica_a = AttachmentOrigin::resolve(&config, &direct(SECRET))
        .unwrap()
        .unwrap();
    let replica_b = AttachmentOrigin::resolve(
        &config,
        &SecretInputs {
            file_cli: Some(path),
            ..Default::default()
        },
    )
    .unwrap()
    .unwrap();
    let (exp, sig) = replica_a.sign(CID, NOW);
    assert_eq!(replica_b.verify(exp, &sig, CID, NOW), Verdict::Valid);
    let (exp, sig) = replica_b.sign(CID, NOW);
    assert_eq!(replica_a.verify(exp, &sig, CID, NOW), Verdict::Valid);
    assert_eq!(replica_a.verify(exp, &sig, CID, exp + 1), Verdict::Expired);
}

#[tokio::test]
async fn attachment_origin_is_available_to_the_server() {
    harnx_core::require_nextest();
    let sandbox = crate::test_support::TestConfigSandbox::new();
    let config = std::sync::Arc::new(harnx_runtime::config::ConfigLock::new(sandbox.config()));
    let server = crate::Server::new(&config, PathBuf::from("web-assets"));
    assert!(server.attachment_origin().is_none());
    let server = crate::Server::new_with_attachment_origin(
        &config,
        PathBuf::from("web-assets"),
        None,
        Some(origin()),
    )
    .unwrap();
    let origin = server.attachment_origin().unwrap();
    assert_eq!(origin.base().as_str(), BASE);
}
