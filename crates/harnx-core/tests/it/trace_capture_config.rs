//! Parsing of the trace content-capture switches, the cached accessor and its
//! overrides.

use std::collections::HashMap;

use harnx_core::trace_capture::{
    env, TraceContentCapture, BUILTIN_EXCLUDED_SUFFIXES, DEFAULT_MAX_BYTES, MAX_MAX_BYTES,
    MIN_MAX_BYTES,
};

fn parse(vars: &[(&str, &str)]) -> (TraceContentCapture, Vec<String>) {
    let vars: HashMap<String, String> = vars
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    TraceContentCapture::parse(|name| vars.get(name).cloned())
}

fn kinds(config: &TraceContentCapture) -> (bool, bool, bool) {
    (config.llm_input, config.llm_output, config.tool_content)
}

#[test]
fn nothing_set_captures_nothing() {
    let (config, warnings) = parse(&[]);
    assert_eq!(config, TraceContentCapture::disabled());
    assert!(!config.any_enabled());
    assert_eq!(config.max_bytes, DEFAULT_MAX_BYTES);
    assert!(warnings.is_empty());
}

#[test]
fn master_values_that_turn_everything_on() {
    for value in [
        "SPAN_ONLY",
        "span_only",
        "SPAN_AND_EVENT",
        "Span_And_Event",
        "true",
        "TRUE",
        " true ",
    ] {
        for name in [env::CAPTURE_CONTENT, env::CAPTURE_MESSAGE_CONTENT] {
            let (config, warnings) = parse(&[(name, value)]);
            assert_eq!(kinds(&config), (true, true, true), "{name}={value}");
            assert!(config.any_enabled());
            assert!(warnings.is_empty(), "{name}={value}: {warnings:?}");
        }
    }
}

#[test]
fn master_values_that_leave_everything_off() {
    for value in [
        "NO_CONTENT",
        "no_content",
        "EVENT_ONLY",
        "event_only",
        "false",
        "False",
    ] {
        let (config, warnings) = parse(&[(env::CAPTURE_CONTENT, value)]);
        assert_eq!(kinds(&config), (false, false, false), "{value}");
        assert!(warnings.is_empty(), "{value}: {warnings:?}");
    }
    for value in ["garbage", "1", "yes", "SPAN"] {
        let (config, warnings) = parse(&[(env::CAPTURE_MESSAGE_CONTENT, value)]);
        assert_eq!(kinds(&config), (false, false, false), "{value}");
        assert_eq!(warnings.len(), 1, "{value}: {warnings:?}");
        assert!(warnings[0].contains(env::CAPTURE_MESSAGE_CONTENT));
    }
}

#[test]
fn capture_content_beats_capture_message_content() {
    let (config, _) = parse(&[
        (env::CAPTURE_CONTENT, "NO_CONTENT"),
        (env::CAPTURE_MESSAGE_CONTENT, "SPAN_ONLY"),
    ]);
    assert!(!config.any_enabled());
    let (config, _) = parse(&[
        (env::CAPTURE_CONTENT, "SPAN_ONLY"),
        (env::CAPTURE_MESSAGE_CONTENT, "NO_CONTENT"),
    ]);
    assert_eq!(kinds(&config), (true, true, true));
}

#[test]
fn empty_capture_content_falls_back_to_capture_message_content() {
    for empty in ["", "  "] {
        let (config, warnings) = parse(&[
            (env::CAPTURE_CONTENT, empty),
            (env::CAPTURE_MESSAGE_CONTENT, "SPAN_ONLY"),
        ]);
        assert_eq!(kinds(&config), (true, true, true));
        assert!(warnings.is_empty());
    }
}

#[test]
fn kind_switches_override_the_master_switch() {
    let (config, _) = parse(&[
        (env::CAPTURE_MESSAGE_CONTENT, "SPAN_ONLY"),
        (env::CAPTURE_LLM_INPUT, "0"),
    ]);
    assert_eq!(kinds(&config), (false, true, true));

    let (config, _) = parse(&[(env::CAPTURE_TOOL_CONTENT, "yes")]);
    assert_eq!(kinds(&config), (false, false, true));

    for on in ["1", "true", "YES", "On"] {
        let (config, warnings) = parse(&[(env::CAPTURE_LLM_OUTPUT, on)]);
        assert_eq!(kinds(&config), (false, true, false), "{on}");
        assert!(warnings.is_empty());
    }
    for off in ["0", "FALSE", "no", "OFF"] {
        let (config, warnings) = parse(&[
            (env::CAPTURE_CONTENT, "true"),
            (env::CAPTURE_LLM_OUTPUT, off),
        ]);
        assert_eq!(kinds(&config), (true, false, true), "{off}");
        assert!(warnings.is_empty());
    }
}

#[test]
fn empty_kind_switch_follows_the_master_switch() {
    let (config, _) = parse(&[
        (env::CAPTURE_CONTENT, "SPAN_ONLY"),
        (env::CAPTURE_LLM_INPUT, ""),
    ]);
    assert_eq!(kinds(&config), (true, true, true));
}

#[test]
fn unrecognized_kind_switch_is_off_with_one_warning() {
    let (config, warnings) = parse(&[
        (env::CAPTURE_CONTENT, "SPAN_ONLY"),
        (env::CAPTURE_TOOL_CONTENT, "maybe"),
    ]);
    assert_eq!(kinds(&config), (true, true, false));
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains(env::CAPTURE_TOOL_CONTENT));
}

#[test]
fn max_bytes_defaults_and_clamps() {
    let cases = [
        ("", DEFAULT_MAX_BYTES, 0),
        ("4096", 4096, 0),
        (" 2048 ", 2048, 0),
        ("1024", MIN_MAX_BYTES, 0),
        ("262144", MAX_MAX_BYTES, 0),
        ("10", MIN_MAX_BYTES, 1),
        ("1000000", MAX_MAX_BYTES, 1),
        (
            "99999999999999999999999999999999999999999999",
            MAX_MAX_BYTES,
            1,
        ),
        ("0", DEFAULT_MAX_BYTES, 1),
        ("-5", DEFAULT_MAX_BYTES, 1),
        ("64k", DEFAULT_MAX_BYTES, 1),
    ];
    for (value, expected, warning_count) in cases {
        let (config, warnings) = parse(&[(env::CAPTURE_MAX_BYTES, value)]);
        assert_eq!(config.max_bytes, expected, "{value:?}");
        assert_eq!(warnings.len(), warning_count, "{value:?}: {warnings:?}");
    }
}

#[test]
fn built_in_suffixes_exclude_credential_tools() {
    let config = TraceContentCapture::disabled();
    for name in [
        "proxy_auth_environment",
        "aws_creds_environment",
        "pkg__aws_creds_environment",
        "k8s_creds_environment",
        "work_k8s_creds_environment",
        "github_connect",
        "github_disconnect",
        "github_credential_status",
        "reviews_link_plan",
        "review__reviews_link_plan",
        // The raw NATS alias of the credential toolsets' `environment` tool.
        "environment",
        // The raw NATS alias of `reviews_link_plan`.
        "link_plan",
    ] {
        assert!(config.is_excluded_tool(name), "{name}");
    }
    for name in [
        "bash_exec",
        "aws_creds_environment_docs",
        "connect",
        // `environment` is matched as a whole name, not as a suffix.
        "deploy_environment",
        "environment_list",
        "fs_read",
        "reviews_link",
        // `link_plan` is matched as a whole name, not as a suffix.
        "unlink_plan",
        "link_plan_docs",
    ] {
        assert!(!config.is_excluded_tool(name), "{name}");
    }
    assert_eq!(
        config.excluded_suffixes,
        BUILTIN_EXCLUDED_SUFFIXES.map(str::to_owned)
    );
}

#[test]
fn exclude_tools_adds_suffixes() {
    let (config, _) = parse(&[(env::CAPTURE_EXCLUDE_TOOLS, " vault_read, ,_secret_get ,")]);
    assert!(config.is_excluded_tool("team__vault_read"));
    assert!(config.is_excluded_tool("db_secret_get"));
    assert!(config.is_excluded_tool("aws_creds_environment"));
    assert!(!config.is_excluded_tool("bash_exec"));
    assert_eq!(
        config.excluded_suffixes.len(),
        BUILTIN_EXCLUDED_SUFFIXES.len() + 2
    );
}

#[test]
fn all_capture_variables_are_listed() {
    let asked = std::cell::RefCell::new(std::collections::BTreeSet::new());
    TraceContentCapture::parse(|name| {
        asked.borrow_mut().insert(name.to_owned());
        None
    });
    let listed: std::collections::BTreeSet<String> =
        env::ALL.iter().map(|name| name.to_string()).collect();
    assert_eq!(asked.into_inner(), listed);
    assert_eq!(
        env::ALL,
        [
            "OTEL_INSTRUMENTATION_GENAI_CAPTURE_CONTENT",
            "OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT",
            "HARNX_OTEL_CAPTURE_LLM_INPUT",
            "HARNX_OTEL_CAPTURE_LLM_OUTPUT",
            "HARNX_OTEL_CAPTURE_TOOL_CONTENT",
            "HARNX_OTEL_CAPTURE_MAX_BYTES",
            "HARNX_OTEL_CAPTURE_EXCLUDE_TOOLS",
        ]
    );
}

/// The process configuration with one switch flipped, so a test that sees
/// it can only have got it from an override, whatever the environment sets.
fn marker_config() -> TraceContentCapture {
    let mut config = (*TraceContentCapture::current()).clone();
    config.llm_input = !config.llm_input;
    config
}

#[test]
fn thread_override_wins_and_restores() {
    let initial = (*TraceContentCapture::current()).clone();
    let enabled = marker_config();
    assert_ne!(initial, enabled);
    {
        let _outer = enabled.clone().override_for_thread();
        assert_eq!(*TraceContentCapture::current(), enabled);
        let narrow = TraceContentCapture {
            tool_content: true,
            ..TraceContentCapture::disabled()
        };
        {
            let _inner = narrow.clone().override_for_thread();
            assert_eq!(*TraceContentCapture::current(), narrow);
        }
        assert_eq!(*TraceContentCapture::current(), enabled);
    }
    // Dropping the outer guard restores the process configuration here.
    assert_eq!(*TraceContentCapture::current(), initial);
    // Other threads never see this thread's override.
    let _guard = enabled.clone().override_for_thread();
    let elsewhere = std::thread::spawn(TraceContentCapture::current)
        .join()
        .expect("thread");
    assert_ne!(*elsewhere, enabled);
    assert_eq!(*elsewhere, TraceContentCapture::from_env());
}

#[test]
fn task_scope_survives_awaits_on_a_multi_thread_runtime() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .build()
        .expect("runtime");
    let enabled = marker_config();
    assert_ne!(*TraceContentCapture::current(), enabled);
    let scoped = enabled.clone();
    let seen = runtime.block_on(async {
        tokio::spawn(scoped.scope(async {
            let mut seen = Vec::new();
            for _ in 0..8 {
                tokio::task::yield_now().await;
                seen.push(TraceContentCapture::current());
            }
            seen
        }))
        .await
        .expect("task")
    });
    assert!(seen.iter().all(|config| **config == enabled));
}

// The tests below set real environment variables, so they need nextest's
// process per test.

#[test]
fn from_env_reads_the_process_environment() {
    harnx_core::require_nextest();
    for name in env::ALL {
        std::env::remove_var(name);
    }
    std::env::set_var(env::CAPTURE_MESSAGE_CONTENT, "SPAN_ONLY");
    std::env::set_var(env::CAPTURE_LLM_INPUT, "off");
    std::env::set_var(env::CAPTURE_MAX_BYTES, "4096");
    std::env::set_var(env::CAPTURE_EXCLUDE_TOOLS, "vault_read");
    let config = TraceContentCapture::from_env();
    assert_eq!(kinds(&config), (false, true, true));
    assert_eq!(config.max_bytes, 4096);
    assert!(config.is_excluded_tool("x_vault_read"));
}

#[cfg(unix)]
#[test]
fn non_unicode_values_fail_closed() {
    use std::os::unix::ffi::OsStrExt;
    harnx_core::require_nextest();
    for name in env::ALL {
        std::env::remove_var(name);
    }
    let invalid = std::ffi::OsStr::from_bytes(b"SPAN_ONLY\xff");
    // A non-Unicode master switch is invalid, so it doesn't fall back to the
    // legacy switch, which would turn capture on.
    std::env::set_var(env::CAPTURE_CONTENT, invalid);
    std::env::set_var(env::CAPTURE_MESSAGE_CONTENT, "SPAN_ONLY");
    assert!(!TraceContentCapture::from_env().any_enabled());

    // A non-Unicode kind switch is off, not unset, under an enabled master.
    std::env::set_var(env::CAPTURE_CONTENT, "SPAN_ONLY");
    std::env::set_var(
        env::CAPTURE_TOOL_CONTENT,
        std::ffi::OsStr::from_bytes(b"on\xff"),
    );
    std::env::set_var(
        env::CAPTURE_MAX_BYTES,
        std::ffi::OsStr::from_bytes(b"4096\xff"),
    );
    let config = TraceContentCapture::from_env();
    assert_eq!(kinds(&config), (true, true, false));
    assert_eq!(config.max_bytes, DEFAULT_MAX_BYTES);

    // A non-Unicode exclusion list might no longer name a credential tool,
    // so every kind is off, even ones switched on explicitly.
    std::env::set_var(env::CAPTURE_TOOL_CONTENT, "on");
    std::env::set_var(
        env::CAPTURE_EXCLUDE_TOOLS,
        std::ffi::OsStr::from_bytes(b"vault_read,\xffsecret_get"),
    );
    assert_eq!(
        TraceContentCapture::from_env(),
        TraceContentCapture::disabled()
    );
}

#[test]
fn replacement_character_in_exclude_tools_turns_capture_off() {
    let (config, warnings) = parse(&[
        (env::CAPTURE_CONTENT, "SPAN_ONLY"),
        (env::CAPTURE_EXCLUDE_TOOLS, "vault_read,\u{FFFD}secret"),
    ]);
    assert_eq!(config, TraceContentCapture::disabled());
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains(env::CAPTURE_EXCLUDE_TOOLS));
    assert!(
        !warnings[0].contains("vault_read") && !warnings[0].contains("secret"),
        "the warning must not echo the value: {warnings:?}"
    );
}

#[test]
fn current_is_parsed_once_and_cached() {
    harnx_core::require_nextest();
    for name in env::ALL {
        std::env::remove_var(name);
    }
    std::env::set_var(env::CAPTURE_CONTENT, "SPAN_ONLY");
    let first = TraceContentCapture::current();
    assert!(first.any_enabled());
    std::env::set_var(env::CAPTURE_CONTENT, "NO_CONTENT");
    assert_eq!(*TraceContentCapture::current(), *first);

    let _guard = TraceContentCapture::disabled().override_for_thread();
    assert!(!TraceContentCapture::current().any_enabled());
}

#[test]
fn unset_environment_means_current_captures_nothing() {
    harnx_core::require_nextest();
    for name in env::ALL {
        std::env::remove_var(name);
    }
    assert!(!TraceContentCapture::current().any_enabled());
}
