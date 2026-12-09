//! Test utilities moved from harnx (plan P46 T3). Contains the mock
//! LLM client (`MockClient`) and synchronisation helpers that need
//! access to the runtime `Config`/`Input`/`Client` types living in
//! this crate.
//!
//! TUI-specific harnesses (`tui_harness`, `tmux_harness`, `interrupt`,
//! `mock_openai_server` stay in `harnx::test_utils` and
//! re-export these types via a glob shim.

pub mod mock_client;
pub mod sync;

pub use mock_client::*;
pub use sync::*;

#[cfg(test)]
pub(crate) mod session_replay;

#[cfg(test)]
pub(crate) fn assert_experiment_helper_request(
    spans: &[opentelemetry_sdk::trace::SpanData],
    model: &str,
    agent: &str,
    purpose: &str,
    arm: &str,
) {
    let requests: Vec<_> = spans
        .iter()
        .filter(|s| s.name == format!("chat {model}"))
        .collect();
    assert_eq!(requests.len(), 1, "one helper request exported: {spans:#?}");
    let request = requests[0];
    for (key, value) in [
        ("harnx.experiment.label", "trial"),
        ("harnx.experiment.arm", arm),
        ("harnx.agent.name", agent),
        ("harnx.llm.call.purpose", purpose),
    ] {
        assert!(
            request
                .attributes
                .contains(&opentelemetry::KeyValue::new(key, value.to_owned())),
            "{request:#?}"
        );
    }
    assert!(request.attributes.contains(&opentelemetry::KeyValue::new(
        "harnx.gen_ai.model.id",
        format!("mock:{model}")
    )));
    assert!(request.attributes.contains(&opentelemetry::KeyValue::new(
        "harnx.experiment.applied",
        false
    )));
    assert!(request
        .attributes
        .iter()
        .any(|kv| kv.key.as_str() == "harnx.session.id"));
}
