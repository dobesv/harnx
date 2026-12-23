use super::*;
use crate::native::upstream_auth::StaticHeaderAuth;
use crate::UpstreamAuth as _;
use harnx_core::interaction::surface::validate_surface;
use harnx_toolset::ToolInputRequired;
use serde_json::json;

const BEARER: &str = "unit-bearer-3f9c";
const HEADER_VALUE: &str = "unit-header-81d2";

fn auth() -> StaticHeaderAuth {
    let mut custom = std::collections::HashMap::new();
    custom.insert(
        reqwest::header::HeaderName::from_static("x-api-key"),
        reqwest::header::HeaderValue::from_static(HEADER_VALUE),
    );
    StaticHeaderAuth::new(Some(BEARER), custom).expect("valid bearer")
}

/// A valid A2UI 1.0 form: a prompt, a text field bound to `/token`, a
/// choice picker and a submit `Button` whose action sends a context.
fn form(prompt: &str) -> Value {
    let surface = json!({
        "version": "1.0",
        "createSurface": {
            "surfaceId": "login",
            "dataModel": {"token": "", "region": ["eu"], "label": "work"},
            "components": [
                {"id": "root", "component": "Card", "child": "col"},
                {"id": "col", "component": "Column",
                 "children": ["prompt", "field-token", "field-region", "submit_label", "submit"]},
                {"id": "prompt", "component": "Text", "text": prompt},
                {"id": "field-token", "component": "TextField", "label": prompt,
                 "placeholder": prompt, "value": {"@path": "/token"}},
                {"id": "field-region", "component": "ChoicePicker", "label": "Region",
                 "options": [{"label": "Europe", "value": "eu"}, {"label": "US", "value": "us"}],
                 "value": {"@path": "/region"}},
                {"id": "submit_label", "component": "Text", "text": "Submit"},
                {"id": "submit", "component": "Button", "child": "submit_label",
                 "action": {"event": {"name": "submit", "userMessage": prompt,
                     "context": {"token": {"@path": "/token"}, "text": "login"}}}},
            ],
        },
    });
    validate_surface(&surface).expect("fixture is a valid surface");
    surface
}

fn state() -> Value {
    json!({"step": 2})
}

fn a2ui(surface: Value) -> ToolInputRequired {
    ToolInputRequired::a2ui("form", surface, "Sign in", state())
}

/// Percent-encode every byte of `text`, `rounds` times over.
fn encode(text: &str, rounds: usize) -> String {
    let mut encoded: String = text.bytes().map(|b| format!("%{b:02X}")).collect();
    for _ in 1..rounds {
        encoded = encoded.replace('%', "%25");
    }
    encoded
}

/// A login link carrying `key` as its query value.
fn key_link(key: &str) -> String {
    format!("https://login.example/start?key={key}")
}

fn url_forwarded(auth: &StaticHeaderAuth, url: &str) -> bool {
    let challenge = ToolInputRequired::url("login", url, "Sign in", state());
    sanitize(challenge, auth).is_some()
}

#[test]
fn url_challenge_with_a_credential_in_its_link_is_withheld() {
    harnx_core::require_nextest();
    for url in [
        format!("https://login.example/start?token={BEARER}"),
        format!("https://login.example/{HEADER_VALUE}/start"),
        key_link(&encode(HEADER_VALUE, 1)),
        key_link(&encode(HEADER_VALUE, 2)),
        // Exactly the decode budget.
        key_link(&encode(HEADER_VALUE, 3)),
    ] {
        assert!(!url_forwarded(&auth(), &url), "{url}");
    }
}

/// Past the decode budget the scan fails closed: a link that still decodes
/// differently is withheld even though the credential was never seen.
#[test]
fn url_challenge_still_encoded_after_the_decode_budget_is_withheld() {
    harnx_core::require_nextest();
    let url = key_link(&encode(HEADER_VALUE, 4));
    assert!(!url_forwarded(&auth(), &url), "{url}");
    let benign = key_link(&encode("abc", 4));
    assert!(!url_forwarded(&auth(), &benign), "{benign}");
}

/// A benign link with escapes in each of the budgeted rounds is forwarded.
#[test]
fn url_challenge_decoding_within_the_budget_is_forwarded() {
    harnx_core::require_nextest();
    for rounds in 1..=URL_DECODE_ROUNDS {
        let url = format!(
            "https://login.example/start?next={}",
            encode("/a b", rounds)
        );
        assert!(url_forwarded(&auth(), &url), "{url}");
    }
}

/// A credential holding both a space and a literal `+`, form-encoded as
/// `+` and `%2B`, only appears when `+` is read as a space before the
/// percent-decoding. Literal and percent-only matching both miss it.
#[test]
fn form_encoded_credential_with_space_and_plus_is_withheld() {
    harnx_core::require_nextest();
    // `--header` values split at the first space, so both the full value and
    // `header 5e+7a` are secrets; each holds a space and a `+`.
    let secret = "unit header 5e+7a";
    let mut custom = std::collections::HashMap::new();
    custom.insert(
        reqwest::header::HeaderName::from_static("x-api-key"),
        reqwest::header::HeaderValue::from_static(secret),
    );
    let auth = StaticHeaderAuth::new(None, custom).expect("valid header");
    let form_encoded = "unit+header+5e%2B7a";
    let url = key_link(form_encoded);
    assert!(!has_secret(&auth, &url));
    assert!(!has_secret(&auth, &percent_decode(&url)));
    assert!(!has_secret(&auth, &percent_decode(&url).replace('+', " ")));
    assert!(!url_forwarded(&auth, &url), "{url}");
    assert!(url_forwarded(
        &auth,
        "https://login.example/start?q=a+b%2Bc"
    ));
}

#[test]
fn url_challenge_with_bearer_after_a_form_encoded_space_is_withheld() {
    harnx_core::require_nextest();
    let url = format!("https://login.example/start?auth=Bearer+{BEARER}");
    assert!(!url_forwarded(&auth(), &url), "{url}");
}

#[test]
fn url_challenge_with_a_safe_link_keeps_the_link_and_redacts_its_message() {
    harnx_core::require_nextest();
    let url = "https://login.example/start?session=abc%20def";
    let challenge = ToolInputRequired::url("login", url, format!("Replace {BEARER}"), state());
    let forwarded = sanitize(challenge, &auth()).expect("forwarded");
    assert_eq!(forwarded.url.as_deref(), Some(url));
    let message = forwarded.message.expect("message");
    assert!(message.starts_with("Replace "), "{message}");
    assert!(!message.contains(BEARER), "{message}");
}

/// Routing data the upstream reads back is the documented exception: it is
/// forwarded as written even when it quotes a credential.
#[test]
fn key_and_request_state_are_forwarded_unchanged() {
    harnx_core::require_nextest();
    let key = format!("confirm-{BEARER}");
    let request_state = json!({"resume": HEADER_VALUE});
    let challenge = ToolInputRequired::confirm(key.clone(), "Proceed?", request_state.clone());
    let forwarded = sanitize(challenge, &auth()).expect("forwarded");
    assert_eq!(forwarded.key, key);
    assert_eq!(forwarded.request_state, request_state);
}

#[test]
fn surface_display_text_is_redacted_and_structure_kept() {
    harnx_core::require_nextest();
    let prompt = format!("Token {BEARER} expired");
    let mut challenge = a2ui(form(&prompt));
    challenge.summary = format!("Needs {HEADER_VALUE}");
    let forwarded = sanitize(challenge, &auth()).expect("forwarded");
    let redacted = auth().redact(&prompt).into_owned();
    let surface = forwarded.surface.expect("surface");
    assert_eq!(surface, form(&redacted));
    validate_surface(&surface).expect("still a valid surface");
    assert!(
        !forwarded.summary.contains(HEADER_VALUE),
        "{}",
        forwarded.summary
    );
}

/// Submitted data (`dataModel`, an action's `context`) and structure
/// (ids, bindings, option values, property names) are never rewritten: a
/// credential there withholds the challenge, even under a display-looking
/// key such as `label` or `text`.
#[test]
fn credential_in_structure_or_submitted_data_withholds_the_challenge() {
    harnx_core::require_nextest();
    let components = "/createSurface/components";
    let edits: [(&str, &str, Value); 8] = [
        (
            "data model label",
            "/createSurface/dataModel/label",
            json!(BEARER),
        ),
        (
            "data model value",
            "/createSurface/dataModel/token",
            json!(HEADER_VALUE),
        ),
        (
            "data model array item",
            "/createSurface/dataModel/region/0",
            json!(BEARER),
        ),
        (
            "action context array item",
            "/6/action/event/context",
            json!({"tags": ["ok", [HEADER_VALUE]]}),
        ),
        (
            "action context text",
            "/6/action/event/context/text",
            json!(BEARER),
        ),
        ("component id", "/2/id", json!(format!("prompt-{BEARER}"))),
        ("option value", "/4/options/0/value", json!(HEADER_VALUE)),
        (
            "binding path",
            "/3/value",
            json!({"@path": format!("/{BEARER}")}),
        ),
    ];
    for (case, pointer, replacement) in edits {
        let mut surface = form("Paste your token");
        let pointer = if pointer.starts_with("/createSurface") {
            pointer.to_owned()
        } else {
            format!("{components}{pointer}")
        };
        *surface.pointer_mut(&pointer).expect(case) = replacement;
        assert!(sanitize(a2ui(surface), &auth()).is_none(), "{case}");
    }
    let mut keyed = form("Paste your token");
    keyed["createSurface"]["dataModel"]
        .as_object_mut()
        .expect("data model")
        .insert(HEADER_VALUE.to_owned(), json!(""));
    assert!(sanitize(a2ui(keyed), &auth()).is_none(), "data model key");
}

#[test]
fn secret_free_challenge_is_unchanged() {
    harnx_core::require_nextest();
    let challenge = a2ui(form("Paste your token"));
    let forwarded = sanitize(challenge.clone(), &auth()).expect("forwarded");
    assert_eq!(
        serde_json::to_value(forwarded).expect("serializable"),
        serde_json::to_value(challenge).expect("serializable")
    );
}
