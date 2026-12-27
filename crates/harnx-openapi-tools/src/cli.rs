//! Operator CLI for the `harnx-openapi-tools` server binary: strict argument
//! parsing plus the startup pipeline that turns argv into a prepared
//! [`Dispatcher`].
//!
//! The binary's `main` parses the effective name and mode here first, loads
//! and normalizes the specification, and only then hands the prepared Toolset
//! to `harnx_toolset_server::run_toolset_main` — the existing runner seam. No
//! hosting logic is duplicated and no runner extension was needed: the runner
//! reads `--name`, `--list-tools`, the transport flags and `--enable-tool`
//! filters itself, and the front parser below accepts exactly those shared
//! flags (both `--flag VALUE` and `--flag=VALUE`) so typos stay errors.
//!
//! Offline listing keeps its guarantees: with a local `--spec --list-tools` the pipeline
//! never requires `--base-url`, never opens the OAuth secret, TLS identity or
//! CA files, and never resolves or contacts the API or token endpoints.
//! API/token validation is static only; their first secret read and network
//! access happen when an invocation executes. Remote specs are fetched at
//! startup using their explicitly configured TLS material.

use std::path::PathBuf;

use anyhow::{bail, Context, Result};

use crate::dispatch::{DispatchConfig, DispatchLimits, Dispatcher};
use crate::load::{load_document, LoadLimits, SpecFetchPolicy, SpecSource};
use crate::spec_patch::SpecPatchLimits;
use crate::{build_catalog_with_controls, DEFAULT_SERVER_NAME};

mod diagnostics;
mod flags;
mod help;

use diagnostics::{emit_catalog_diagnostics, CatalogDiagnostics};
use flags::{parsed_destinations, split_value_flag};
pub use harnx_toolset_server::output_policy::OutputPolicyFlags;

/// Environment variable consulted when `--bearer-token` is not passed.
///
/// The flag wins when both are set. The environment keeps a long-lived
/// service token off the process table.
pub const BEARER_TOKEN_ENV: &str = "HARNX_OPENAPI_BEARER_TOKEN";

/// Parsed operator configuration. Secrets stay in memory; nothing here is
/// logged by this module.
#[derive(Debug, Default)]
pub struct ServerCli {
    pub spec: Option<PathBuf>,
    pub spec_url: Option<String>,
    pub spec_tls_cert: Option<PathBuf>,
    pub spec_tls_key: Option<PathBuf>,
    pub base_url: Option<String>,
    pub spec_patches: Vec<String>,
    pub result_patches: Vec<String>,
    pub include_operations: Vec<String>,
    pub allow_headers: Vec<String>,
    pub headers: Vec<String>,
    pub session_id_header: Option<String>,
    pub user_id_header: Option<String>,
    pub bearer_token: Option<String>,
    pub oauth_token_url: Option<String>,
    pub oauth_client_id: Option<String>,
    pub oauth_client_secret_file: Option<PathBuf>,
    pub oauth_scopes: Vec<String>,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    pub tls_ca: Option<PathBuf>,
    pub insecure: bool,
    pub allow_destinations: Vec<String>,
    pub host_payload_limit: Option<usize>,
    /// `--max-result-bytes`, `--result-shape`, `--no-retain-result`,
    /// `--no-result-outline` and `--tool-result-policy`.
    pub output_policy: OutputPolicyFlags,

    /// `--name`, the effective standalone server name.
    pub name: Option<String>,
    /// `--list-tools` was passed: build the catalog for listing, not serving.
    pub list_tools: bool,
    pub mcp_stdio: bool,
    pub mcp_http: bool,
    pub help: bool,
}

impl ServerCli {
    /// Parse `args` — the full argv, program name included — rejecting every
    /// unknown flag and every missing value. Shared runner flags are accepted
    /// so the runner can read them later; exact names only.
    ///
    /// Only syntax is decided here. Semantic validation (spec source, base
    /// URL) lives in [`ServerCli::validate`] / [`ServerCli::build_dispatcher`]
    /// so `--help` prints before any configuration requirement applies.
    pub fn parse(argv: &[String]) -> Result<Self> {
        let mut cli = Self::default();
        let mut args = argv.iter().skip(1).cloned();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--help" | "-h" => cli.help = true,
                "--list-tools" => cli.list_tools = true,
                "--mcp-stdio" => cli.mcp_stdio = true,
                "--mcp-http" => cli.mcp_http = true,
                "--insecure" => cli.insecure = true,
                _ if cli.output_policy.set_switch(&arg) => {}
                _ => {
                    let Some((flag, inline)) = split_value_flag(&arg) else {
                        if arg.starts_with('-') {
                            bail!(
                                "harnx-openapi-tools: unknown option (expected a supported flag)"
                            );
                        }
                        bail!("harnx-openapi-tools: unexpected positional argument");
                    };
                    let value = match inline {
                        Some(value) => value,
                        None => args.next().with_context(|| {
                            format!("harnx-openapi-tools: {flag} requires a value")
                        })?,
                    };
                    cli.assign(flag, value)?;
                }
            }
        }
        Ok(cli)
    }

    /// Semantic validation, applied when the server actually starts (never
    /// for `--help`).
    pub fn validate(&self) -> Result<()> {
        if self.mcp_stdio && self.mcp_http {
            bail!("harnx-openapi-tools: choose one of --mcp-stdio or --mcp-http, not both");
        }
        if self.spec.is_some() && self.spec_url.is_some() {
            bail!("harnx-openapi-tools: --spec and --spec-url are mutually exclusive");
        }
        if self.spec.is_none() && self.spec_url.is_none() {
            bail!("harnx-openapi-tools: one of --spec <file> or --spec-url <url> is required");
        }
        if self.spec_tls_cert.is_some() != self.spec_tls_key.is_some() {
            bail!(
                "harnx-openapi-tools: --spec-tls-cert and --spec-tls-key must be provided together"
            );
        }
        Ok(())
    }

    fn assign(&mut self, flag: &str, value: String) -> Result<()> {
        match flag {
            "--spec"
            | "--spec-url"
            | "--base-url"
            | "--spec-patch"
            | "--tool-result-patch"
            | "--include-operation"
            | "--allow-header"
            | "--header" => {
                self.assign_catalog_flag(flag, value);
            }
            "--bearer-token"
            | "--oauth-token-url"
            | "--oauth-client-id"
            | "--oauth-client-secret-file"
            | "--oauth-scope"
            | "--tls-cert"
            | "--tls-key"
            | "--tls-ca" => self.assign_serving_flag(flag, value),
            "--session-id-header" => self.session_id_header = Some(value),
            "--spec-tls-cert" => self.spec_tls_cert = Some(PathBuf::from(value)),
            "--spec-tls-key" => self.spec_tls_key = Some(PathBuf::from(value)),
            "--user-id-header" => self.user_id_header = Some(value),
            "--allow-destination" => self.allow_destinations.push(value),
            "--host-payload-limit" => self.assign_host_payload_limit(value)?,
            _ if OutputPolicyFlags::VALUE_FLAGS.contains(&flag) => {
                self.output_policy.assign(flag, &value).map_err(prefixed)?
            }
            "--name" => self.name = Some(value),
            "--format" | "--host" | "--port" | "--enable-tool" | "--metrics-addr"
            | "--healthz-addr" => {
                // Consumed by the shared runner; accepting without consuming
                // keeps every runner flag valid here.
            }
            _ => bail!("harnx-openapi-tools: unsupported option"),
        }
        Ok(())
    }

    fn assign_catalog_flag(&mut self, flag: &str, value: String) {
        match flag {
            "--spec" => self.spec = Some(PathBuf::from(value)),
            "--spec-url" => self.spec_url = Some(value),
            "--base-url" => self.base_url = Some(value),
            "--spec-patch" => self.spec_patches.push(value),
            "--tool-result-patch" => self.result_patches.push(value),
            "--include-operation" => self.include_operations.push(value),
            "--allow-header" => self.allow_headers.push(value),
            _ => self.headers.push(value),
        }
    }

    fn assign_serving_flag(&mut self, flag: &str, value: String) {
        match flag {
            "--bearer-token" => self.bearer_token = Some(value),
            "--oauth-token-url" => self.oauth_token_url = Some(value),
            "--oauth-client-id" => self.oauth_client_id = Some(value),
            "--oauth-client-secret-file" => {
                self.oauth_client_secret_file = Some(PathBuf::from(value))
            }
            "--oauth-scope" => self.oauth_scopes.push(value),
            "--tls-cert" => self.tls_cert = Some(PathBuf::from(value)),
            "--tls-key" => self.tls_key = Some(PathBuf::from(value)),
            _ => self.tls_ca = Some(PathBuf::from(value)),
        }
    }

    fn assign_host_payload_limit(&mut self, value: String) -> Result<()> {
        let bytes = value.parse::<usize>().map_err(|_| {
            anyhow::anyhow!(
                "harnx-openapi-tools: invalid --host-payload-limit value; expected an unsigned integer"
            )
        })?;
        self.host_payload_limit = Some(bytes);
        Ok(())
    }

    /// The effective standalone server name: `--name` or the default. Raw tool
    /// names are budgeted against this name, so it must be known before the
    /// catalog is built.
    pub fn server_name(&self) -> &str {
        self.name.as_deref().unwrap_or(DEFAULT_SERVER_NAME)
    }

    fn source(&self) -> Result<SpecSource> {
        match (&self.spec, &self.spec_url) {
            (Some(path), None) => Ok(SpecSource::local(path.clone())),
            (None, Some(url)) => SpecSource::remote(url)
                .map_err(|error| anyhow::anyhow!("harnx-openapi-tools: {error}")),
            _ => bail!("harnx-openapi-tools: internal: exactly one spec source expected"),
        }
    }

    /// Network policy for the one startup spec fetch. API client identity is
    /// never inherited; the operator must explicitly configure spec identity.
    fn spec_policy(&self) -> SpecFetchPolicy {
        let mut policy = SpecFetchPolicy::new().with_insecure_http(self.insecure);
        if let Some(ca) = &self.tls_ca {
            policy = policy.with_ca(ca.clone());
        }
        if let (Some(cert), Some(key)) = (&self.spec_tls_cert, &self.spec_tls_key) {
            policy = policy.with_identity(cert, key);
        }
        for (host, port) in parsed_destinations(&self.allow_destinations) {
            policy = policy.allow_destination(&host, port);
        }
        policy
    }

    /// Consume the parsed operator configuration into a
    /// [`DispatchConfig`](crate::dispatch::DispatchConfig). Field values move,
    /// so no operator argument is cloned here.
    fn into_dispatch_config(self) -> Result<DispatchConfig> {
        let output_policies = self.output_policy.build().map_err(prefixed)?;
        let Self {
            base_url,
            bearer_token,
            headers,
            allow_headers,
            session_id_header,
            user_id_header,
            oauth_token_url,
            oauth_client_id,
            oauth_client_secret_file,
            oauth_scopes,
            tls_cert,
            tls_key,
            tls_ca,
            insecure,
            allow_destinations,
            host_payload_limit,
            result_patches,
            ..
        } = self;
        let mut config = DispatchConfig {
            base_url,
            bearer_token: bearer_token.or_else(env_bearer_token),
            headers,
            allow_headers,
            session_id_header,
            user_id_header,
            oauth_token_url,
            oauth_client_id,
            oauth_client_secret_file,
            oauth_scopes,
            tls_cert,
            tls_key,
            tls_ca,
            insecure,
            output_policies,
            result_patches,
            ..Default::default()
        };
        apply_operator_controls(&mut config, &allow_destinations, host_payload_limit)?;
        Ok(config)
    }

    /// Load, normalize and compile the operator configuration into a prepared
    /// [`Dispatcher`]. Remote spec loading reads its configured CA and spec
    /// identity and fetches once. API/token validation performs no DNS,
    /// secret or TLS file reads, or endpoint contact.
    ///
    /// Serving modes require `--base-url`; `--list-tools` does not.
    pub async fn build_dispatcher(mut self) -> Result<Dispatcher> {
        self.validate()?;
        anyhow::ensure!(
            self.list_tools || self.base_url.is_some(),
            "harnx-openapi-tools: --base-url is required to serve (a server must know the API \
             origin); pass --list-tools to print the catalog without serving"
        );
        let source = self.source()?;
        let policy = self.spec_policy();
        let document = load_document(&source, &policy, &LoadLimits::default())
            .await
            .map_err(|error| anyhow::anyhow!("harnx-openapi-tools: {error}"))?;
        let mut catalog = build_catalog_with_controls(
            &document,
            self.server_name(),
            &self.spec_patches,
            SpecPatchLimits::default(),
            &self.include_operations,
        )
        .map_err(|error| anyhow::anyhow!("harnx-openapi-tools: {error}"))?;
        let spec_patches = std::mem::take(&mut self.spec_patches);
        let patched = !spec_patches.is_empty();
        let diagnostics = CatalogDiagnostics::take(&mut catalog);
        let config = self.into_dispatch_config()?;
        let dispatcher = Dispatcher::new(catalog, config).map_err(|error| {
            // Identity-header and per-call patch errors keep their own
            // diagnostic: they name the flag an operator must fix, and the
            // sanitized patch mapping would blame --spec-patch instead.
            let own_diagnostic = error.is_identity_header_config() || error.is_tool_patch_config();
            let error = if patched && !own_diagnostic {
                crate::spec_patch::post_patch_failure(
                    &spec_patches,
                    crate::error::SpecError::invalid("dispatcher", "schema compilation failed"),
                )
                .to_string()
            } else {
                error.to_string()
            };
            anyhow::anyhow!("harnx-openapi-tools: {error}")
        })?;
        emit_catalog_diagnostics(&diagnostics, patched);
        Ok(dispatcher)
    }
}

/// Apply `--allow-destination` permissions and the optional payload cap to a
/// freshly constructed config. Errors keep this server's diagnostic prefix.
// qual:allow(iosp) — apply the operator's two optional controls in sequence,
// like DispatchLimits::with_host_payload_limit: parsing and applying each
// control in one place names the offending flag in its own diagnostic.
fn apply_operator_controls(
    config: &mut DispatchConfig,
    destinations: &[String],
    host_payload_limit: Option<usize>,
) -> Result<()> {
    for (host, port) in parsed_destinations(destinations) {
        config.allow_destination(&host, port);
    }
    if let Some(bytes) = host_payload_limit {
        config.limits = DispatchLimits::with_host_payload_limit(bytes)
            .map_err(|error| anyhow::anyhow!("harnx-openapi-tools: {error}"))?;
    }
    Ok(())
}

/// Resolve the `--bearer-token` environment fallback. The environment is
/// only consulted when the flag is absent.
fn env_bearer_token() -> Option<String> {
    std::env::var(BEARER_TOKEN_ENV)
        .ok()
        .filter(|v| !v.is_empty())
}

/// Prefix a shared output policy parse error with this binary's name.
fn prefixed(error: String) -> anyhow::Error {
    anyhow::anyhow!("harnx-openapi-tools: {error}")
}

pub use help::print_help;

#[cfg(test)]
mod tests {
    use super::flags::split_destination;
    use super::*;

    fn parse(args: &[&str]) -> Result<ServerCli> {
        let argv = std::iter::once("harnx-openapi-tools")
            .chain(args.iter().copied())
            .map(String::from)
            .collect::<Vec<_>>();
        ServerCli::parse(&argv)
    }

    #[test]
    fn no_spec_source_is_an_error() {
        let cli = parse(&["--base-url", "https://api.example.com"]).unwrap();
        let error = cli.validate().unwrap_err().to_string();
        assert!(
            error.contains("one of --spec <file> or --spec-url"),
            "{error}"
        );
    }

    #[test]
    fn both_spec_sources_are_an_error() {
        let cli = parse(&[
            "--spec",
            "a.json",
            "--spec-url",
            "https://example.com/x.json",
        ])
        .unwrap();
        let error = cli.validate().unwrap_err().to_string();
        assert!(error.contains("mutually exclusive"), "{error}");
    }

    #[test]
    fn spec_identity_requires_both_files() {
        for flag in ["--spec-tls-cert", "--spec-tls-key"] {
            let cli = parse(&["--spec-url=https://example.com/spec", flag, "sentinel"]).unwrap();
            let error = cli.validate().unwrap_err().to_string();
            assert!(
                error.contains("--spec-tls-cert and --spec-tls-key"),
                "{error}"
            );
            assert!(!error.contains("sentinel"), "{error}");
        }
    }

    #[test]
    fn spec_identity_does_not_replace_api_identity() {
        let cli = parse(&[
            "--spec=a.json",
            "--tls-cert=api.pem",
            "--tls-key=api.key",
            "--spec-tls-cert=spec.pem",
            "--spec-tls-key=spec.key",
        ])
        .unwrap();
        let config = cli.into_dispatch_config().unwrap();
        assert_eq!(config.tls_cert, Some(PathBuf::from("api.pem")));
        assert_eq!(config.tls_key, Some(PathBuf::from("api.key")));
    }

    #[test]
    fn both_mcp_transports_are_an_error() {
        let cli = parse(&["--spec", "a.json", "--mcp-stdio", "--mcp-http"]).unwrap();
        let error = cli.validate().unwrap_err().to_string();
        assert!(error.contains("not both"), "{error}");
    }

    #[test]
    fn help_bypasses_semantic_validation() {
        // `--help` alone is syntactically complete even though it names no
        // spec source; parsing must not reject it.
        let cli = parse(&["--help"]).unwrap();
        assert!(cli.help);
    }

    #[test]
    fn unknown_flag_is_rejected() {
        let error = parse(&["--spec", "a.json", "--base-url=x", "--flag-typo"])
            .unwrap_err()
            .to_string();
        assert!(error.contains("unknown option"), "{error}");
    }

    #[test]
    fn unknown_equals_flag_is_rejected_without_echoing_its_value() {
        let secret = "inline-secret-sentinel";
        let argument = format!("--typo={secret}");
        let error = parse(&["--spec", "a.json", &argument])
            .unwrap_err()
            .to_string();
        assert!(error.contains("unknown option"), "{error}");
        assert!(!error.contains(secret), "parse error leaked value: {error}");
    }

    #[test]
    fn unexpected_positional_is_rejected_without_echoing_its_value() {
        let secret = "positional-secret-sentinel";
        let error = parse(&["--spec", "a.json", secret])
            .unwrap_err()
            .to_string();
        assert!(error.contains("unexpected positional argument"), "{error}");
        assert!(!error.contains(secret), "parse error leaked value: {error}");
    }

    #[test]
    fn missing_value_is_rejected() {
        let error = parse(&["--spec", "a.json", "--base-url"])
            .unwrap_err()
            .to_string();
        assert!(error.contains("--base-url requires a value"), "{error}");
    }

    #[test]
    fn shared_runner_flags_are_accepted_in_both_forms() {
        let cli = parse(&[
            "--spec",
            "a.json",
            "--name=jira",
            "--format",
            "json",
            "--port=3011",
            "--enable-tool",
            "get_*",
            "--metrics-addr=:9",
            "--healthz-addr=:9",
            "--host",
            "127.0.0.1",
        ])
        .unwrap();
        assert_eq!(cli.name.as_deref(), Some("jira"));
        assert_eq!(cli.server_name(), "jira");
    }

    #[test]
    fn default_server_name_is_openapi() {
        let cli = parse(&["--spec", "a.json"]).unwrap();
        assert_eq!(cli.server_name(), DEFAULT_SERVER_NAME);
    }

    #[test]
    fn repeatable_flags_keep_order() {
        let cli = parse(&[
            "--spec",
            "a.json",
            "--spec-patch",
            ".a = 1",
            "--spec-patch=.b = 2",
            "--oauth-scope",
            "read",
            "--oauth-scope",
            "write",
            "--include-operation",
            "id:get*",
        ])
        .unwrap();
        assert_eq!(cli.spec_patches, [".a = 1", ".b = 2"]);
        assert_eq!(cli.oauth_scopes, ["read", "write"]);
        assert_eq!(cli.include_operations, ["id:get*"]);
    }

    #[test]
    fn result_patches_reach_the_dispatch_config_in_order() {
        let cli = parse(&[
            "--spec=a.json",
            "--tool-result-patch",
            ".body = 1",
            "--tool-result-patch=.body = 2",
        ])
        .unwrap();
        let config = cli.into_dispatch_config().unwrap();
        assert_eq!(config.result_patches, [".body = 1", ".body = 2"]);
    }

    #[test]
    fn invalid_host_payload_limit_is_rejected_without_echoing_its_value() {
        let secret = "payload-secret-sentinel";
        let error = parse(&["--spec", "a.json", "--host-payload-limit", secret])
            .unwrap_err()
            .to_string();
        assert!(error.contains("--host-payload-limit"), "{error}");
        assert!(error.contains("unsigned integer"), "{error}");
        assert!(!error.contains(secret), "parse error leaked value: {error}");
    }

    #[test]
    fn destination_splits_host_and_port() {
        assert_eq!(
            split_destination("api.internal"),
            ("api.internal".into(), None)
        );
        assert_eq!(
            split_destination("api.internal:8443"),
            ("api.internal".into(), Some(8443))
        );
        assert_eq!(
            split_destination("[::1]:8443"),
            ("[::1]".into(), Some(8443))
        );
        assert_eq!(split_destination("host:x"), ("host:x".into(), None));
    }

    #[test]
    fn spec_policy_carries_destinations_and_ca() {
        let cli = parse(&[
            "--spec",
            "a.json",
            "--insecure",
            "--tls-ca",
            "ca.pem",
            "--allow-destination",
            "api.internal:8443",
        ])
        .unwrap();
        let policy = cli.spec_policy();
        let rendered = format!("{policy:?}");
        assert!(rendered.contains("api.internal"), "{rendered}");
        assert!(rendered.contains("8443"), "{rendered}");
        assert!(rendered.contains("ca.pem"), "{rendered}");
    }

    #[test]
    fn dispatch_config_moves_operator_fields() {
        let cli = parse(&[
            "--spec",
            "a.json",
            "--base-url",
            "https://api.example.com",
            "--bearer-token",
            "token-1",
            "--header",
            "X-Atlassian-Token: no-check",
            "--allow-header",
            "Range",
            "--oauth-scope",
            "read:jira",
            "--allow-destination",
            "api.example.com",
            "--host-payload-limit",
            "524288",
        ])
        .unwrap();
        let config = cli.into_dispatch_config().unwrap();
        assert_eq!(config.base_url.as_deref(), Some("https://api.example.com"));
        assert_eq!(config.bearer_token.as_deref(), Some("token-1"));
        assert_eq!(config.headers, ["X-Atlassian-Token: no-check"]);
        assert_eq!(config.allow_headers, ["Range"]);
        assert_eq!(config.oauth_scopes, ["read:jira"]);

        // An impossible cap surfaces the dispatcher's diagnostic, wrapped with
        // this server's prefix.
        let cli = parse(&["--spec", "a.json", "--host-payload-limit", "1"]).unwrap();
        let error = cli
            .into_dispatch_config()
            .err()
            .expect("impossible cap must fail")
            .to_string();
        assert!(error.contains("harnx-openapi-tools"), "{error}");
    }

    #[test]
    fn identity_header_flags_parse_into_the_dispatch_config() {
        let cli = parse(&[
            "--spec",
            "a.json",
            "--session-id-header",
            "X-Session",
            "--user-id-header=X-User",
        ])
        .unwrap();
        assert_eq!(cli.session_id_header.as_deref(), Some("X-Session"));
        assert_eq!(cli.user_id_header.as_deref(), Some("X-User"));
        let config = cli.into_dispatch_config().unwrap();
        assert_eq!(config.session_id_header.as_deref(), Some("X-Session"));
        assert_eq!(config.user_id_header.as_deref(), Some("X-User"));
    }

    #[tokio::test]
    async fn build_dispatcher_loads_a_local_spec_offline() {
        let cli = parse(&[
            "--spec",
            "tests/fixtures/hosting.json",
            "--base-url",
            "https://api.example.com",
            "--bearer-token",
            "token-1",
        ])
        .unwrap();
        let dispatcher = cli.build_dispatcher().await.unwrap();
        let tools = harnx_toolset::Toolset::tools(&dispatcher);
        assert!(!tools.is_empty(), "fixture must advertise its tools");
    }

    #[test]
    fn output_policy_flags_are_accepted_in_both_forms() {
        let cli = parse(&[
            "--spec",
            "api.json",
            "--max-result-bytes=4096",
            "--result-shape",
            "markdown",
            "--tool-result-policy=get*=retain:false",
            "--no-retain-result",
            "--no-result-outline",
        ])
        .unwrap();
        let flags = &cli.output_policy;
        assert_eq!(flags.max_result_bytes, Some(4096));
        assert_eq!(
            flags.result_shape,
            Some(harnx_toolset_server::output_policy::ResultShape::Markdown)
        );
        assert_eq!(flags.tool_result_policies.len(), 1);
        assert!(flags.no_retain_result && flags.no_result_outline);
    }

    #[test]
    fn invalid_output_policy_value_carries_the_binary_prefix() {
        let error = parse(&["--spec", "a.json", "--result-shape", "nope"])
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("harnx-openapi-tools: invalid --result-shape"),
            "{error}"
        );
    }

    #[test]
    fn help_prints_every_flag_section() {
        // Smoke coverage for the help printer; the spawned binary test checks
        // its visible content. All it must do here is run without panicking.
        print_help();
    }
}
