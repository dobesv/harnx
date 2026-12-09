use clap::Parser;

use super::*;

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    policy: OutputPolicyArgs,
}

fn parse(args: &[&str]) -> Result<OutputPolicies, clap::Error> {
    let argv = std::iter::once("bin").chain(args.iter().copied());
    Cli::try_parse_from(argv).map(|cli| cli.policy.policies())
}

#[test]
fn defaults_match_the_existing_cap() {
    let policy = OutputPolicy::default();
    assert_eq!(policy.max_bytes, 131_072);
    assert_eq!(policy.shape, ResultShape::Auto);
    assert!(policy.retain && policy.outline);
    assert_eq!(*parse(&[]).unwrap().default_policy(), policy);
}

#[test]
fn shapes_round_trip_and_reject_unknown_names() {
    for name in ["auto", "json", "ndjson", "markdown", "text", "raw"] {
        assert_eq!(name.parse::<ResultShape>().unwrap().name(), name);
    }
    assert_eq!("JSON".parse::<ResultShape>(), Ok(ResultShape::Json));
    assert!("yaml".parse::<ResultShape>().is_err());
}

#[test]
fn overrides_parse_keys_and_reject_bad_input() {
    let entry: ToolPolicyOverride = "search_*=shape:json, max_bytes:4096,retain:false"
        .parse()
        .unwrap();
    assert_eq!(entry.pattern(), "search_*");
    assert_eq!(
        *entry.patch(),
        PolicyPatch {
            max_bytes: Some(4096),
            shape: Some(ResultShape::Json),
            retain: Some(false),
            outline: None,
        }
    );
    for bad in [
        "no-equals",
        "=shape:json",
        "x=shape",
        "x=color:red",
        "x=max_bytes:10",
        "x=retain:yes",
        "x=shape:json,shape:text",
        "x[=shape:json",
    ] {
        assert!(bad.parse::<ToolPolicyOverride>().is_err(), "{bad}");
    }
}

#[test]
fn first_matching_override_wins_and_unset_fields_inherit() {
    let policies = OutputPolicies::builder()
        .max_bytes(2048)
        .outline(false)
        .tool_override("search_*=shape:json".parse().unwrap())
        .tool_override("search_logs=shape:text".parse().unwrap())
        .tool_override("dump=max_bytes:65536,retain:false".parse().unwrap())
        .build()
        .unwrap();
    let base = *policies.default_policy();
    assert_eq!(policies.for_tool("other"), base);
    let search = policies.for_tool("search_logs");
    assert_eq!(search.shape, ResultShape::Json);
    assert_eq!((search.max_bytes, search.outline), (2048, false));
    let dump = policies.for_tool("dump");
    assert_eq!(
        (dump.max_bytes, dump.retain, dump.shape),
        (65536, false, ResultShape::Auto)
    );
    assert_eq!(
        policies.describe(),
        "max_bytes=2048 shape=auto retain=true outline=false; search_*: shape=json; \
         search_logs: shape=text; dump: max_bytes=65536 retain=false"
    );
}

#[test]
fn builder_validates_the_default_cap() {
    assert!(OutputPolicies::builder().max_bytes(1023).build().is_err());
}

#[test]
fn clap_flags_build_policies_and_cli_beats_env() {
    let policies = parse(&[
        "--max-result-bytes",
        "4096",
        "--result-shape",
        "markdown",
        "--no-retain-result",
        "--no-result-outline",
        "--tool-result-policy",
        "a*=shape:raw",
        "--tool-result-policy",
        "b=outline:true",
    ])
    .unwrap();
    assert_eq!(
        *policies.default_policy(),
        OutputPolicy {
            max_bytes: 4096,
            shape: ResultShape::Markdown,
            retain: false,
            outline: false,
        }
    );
    assert_eq!(policies.overrides().len(), 2);
    assert_eq!(policies.for_tool("abc").shape, ResultShape::Raw);
    assert!(policies.for_tool("b").outline);
    assert!(parse(&["--tool-result-policy", "a=bogus:1"]).is_err());
    assert!(parse(&["--max-result-bytes", "12"]).is_err());

    // nextest runs each test in its own process, so the environment is ours.
    harnx_core::require_nextest();
    std::env::set_var("HARNX_MCP_MAX_RESULT_BYTES", "8192");
    assert_eq!(parse(&[]).unwrap().default_policy().max_bytes, 8192);
    let cli = parse(&["--max-result-bytes", "2048"]).unwrap();
    assert_eq!(cli.default_policy().max_bytes, 2048);
    std::env::remove_var("HARNX_MCP_MAX_RESULT_BYTES");
}

#[test]
fn clamping_lowers_default_and_override_caps_only() {
    let policies = OutputPolicies::builder()
        .max_bytes(200_000)
        .tool_override("big_*=max_bytes:500000".parse().unwrap())
        .tool_override("small_*=max_bytes:2048".parse().unwrap())
        .tool_override("json_*=shape:json".parse().unwrap())
        .build()
        .unwrap()
        .clamp_max_bytes(100_000);
    assert_eq!(policies.default_policy().max_bytes, 100_000);
    assert_eq!(policies.for_tool("big_one").max_bytes, 100_000);
    assert_eq!(policies.for_tool("small_one").max_bytes, 2048);
    let json = policies.for_tool("json_one");
    assert_eq!((json.max_bytes, json.shape), (100_000, ResultShape::Json));
}
