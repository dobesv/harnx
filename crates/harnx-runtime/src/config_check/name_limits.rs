//! Final model-facing tool names at the package-qualification boundary.
//!
//! A server budgets its own `<server>_<raw>` names, but a consumer in another
//! package sees `package__server_<raw>` — a prefix the standalone generator
//! cannot foresee. For every package view the check has (the packages whose
//! agents refer to tools) and every listed server, a name over
//! [`MAX_MODEL_TOOL_NAME_LEN`] becomes a `tool-name-too-long` warning naming
//! the package, server and operation. The runtime serves such names unchanged
//! (see `nats_tool_provider::registered_tool`), so the finding reports the
//! boundary instead of renaming anything wrapper selectors are bound to.

use std::collections::{BTreeSet, HashMap};

use super::known_tools::listed_registration;
use super::references::tool_server_file;
use super::tool_listing::ServerListing;
use super::tool_refs::ToolRef;
use super::{Code, ConfigLayout, Finding, Report, Severity};
use crate::config::Config;
use crate::server_identity::ServerIdentity;

pub(super) fn check_name_lengths(
    layout: &ConfigLayout,
    config: &Config,
    refs: &[ToolRef],
    listings: &HashMap<String, ServerListing>,
    report: &mut Report,
) {
    let packages: BTreeSet<Option<String>> = refs
        .iter()
        .map(|tool_ref| tool_ref.agent_package.clone())
        .collect();
    let mut seen: BTreeSet<(Option<String>, String, String)> = BTreeSet::new();
    for package in packages {
        for server in config.tool_servers.iter().filter(|server| server.enabled) {
            let Some(registration) = listed_registration(server, listings) else {
                continue;
            };
            for tool in &registration.tools {
                let Some(violation) = ServerIdentity::name_limit_violation(
                    package.as_deref(),
                    &registration,
                    &tool.name,
                ) else {
                    continue;
                };
                // Two consumer packages qualify to the same string; one
                // finding per name keeps the report readable.
                if !seen.insert((
                    violation.package.clone(),
                    violation.server.clone(),
                    violation.name.clone(),
                )) {
                    continue;
                }
                let finding = Finding::new(
                    Severity::Warning,
                    Code::ToolNameTooLong,
                    violation.message(),
                );
                report.push(match tool_server_file(layout, server) {
                    Some(file) => finding.in_file(layout.relative(&file)),
                    None => finding,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ToolServerConfig;
    use crate::config_check::layout::PackageLayout;
    use crate::config_check::{server_key, ServerListing};
    use crate::server_identity::MAX_MODEL_TOOL_NAME_LEN;
    use harnx_toolset::listing::ToolListing;
    use harnx_toolset::ToolSpec;
    use serde_json::json;

    /// A config holding one enabled server in package `q`, listed as `long`
    /// with one tool named `tool` — plus a layout that locates its yaml file
    /// and the listing map keyed the way `check_tools` builds it.
    fn config_with_listed_long_server(
        tool: &str,
    ) -> (Config, ConfigLayout, HashMap<String, ServerListing>) {
        let dir = tempfile::tempdir().unwrap();
        let server_file = dir.path().join("packages/q/tool_servers/long.yaml");
        let mut server: ToolServerConfig = serde_yaml::from_str("command: x\n").unwrap();
        server.package = Some("q".to_string());
        server.name = "long".to_string();
        let config = Config {
            tool_servers: vec![server.clone()],
            ..Config::default()
        };
        let layout = ConfigLayout {
            root: dir.path().to_path_buf(),
            packages: vec![PackageLayout {
                name: "q".to_string(),
                tool_servers: vec![server_file],
                ..PackageLayout::default()
            }],
            ..ConfigLayout::default()
        };
        let listing = ServerListing::Listed(ToolListing {
            server: server.name.clone(),
            tools: vec![ToolSpec {
                cancellation_guarantee: Default::default(),
                name: tool.to_string(),
                description: String::new(),
                input_schema: json!({ "type": "object" }),
                idempotent_hint: true,
                read_only_hint: true,
                timeout_secs: None,
                meta: None,
            }],
        });
        (
            config,
            layout,
            HashMap::from([(server_key(&server), listing)]),
        )
    }

    fn tool_ref(package: Option<&str>) -> ToolRef {
        ToolRef {
            selector: "any".to_string(),
            source: std::path::PathBuf::from("agents/a.md"),
            key: "use_tools",
            agent_package: package.map(str::to_string),
            exact: false,
        }
    }

    /// `long_<raw>` fits at exactly 64; `q__long_<raw>` is 67 from any other
    /// package's view.
    fn boundary_raw() -> String {
        "r".repeat(MAX_MODEL_TOOL_NAME_LEN - "long_".len())
    }

    #[test]
    fn cross_package_view_over_the_limit_warns_with_full_context() {
        harnx_core::require_nextest();
        let raw = boundary_raw();
        let (config, layout, listings) = config_with_listed_long_server(&raw);
        let refs = [tool_ref(Some("p")), tool_ref(Some("q"))];

        let mut report = Report::default();
        check_name_lengths(&layout, &config, &refs, &listings, &mut report);

        assert_eq!(report.findings.len(), 1, "{report:#?}");
        let finding = &report.findings[0];
        assert_eq!(finding.code, Code::ToolNameTooLong);
        assert_eq!(finding.severity, Severity::Warning);
        assert_eq!(
            finding.file.as_deref(),
            Some(std::path::Path::new("packages/q/tool_servers/long.yaml"))
        );
        for expected in ["67 characters", "package 'q'", "server 'long'", &raw] {
            assert!(finding.message.contains(expected), "{}", finding.message);
        }
    }

    #[test]
    fn same_package_view_at_the_limit_does_not_warn() {
        harnx_core::require_nextest();
        let raw = boundary_raw();
        let (config, layout, listings) = config_with_listed_long_server(&raw);
        let refs = [tool_ref(Some("q"))];

        let mut report = Report::default();
        check_name_lengths(&layout, &config, &refs, &listings, &mut report);
        assert!(report.findings.is_empty(), "{report:#?}");
    }

    /// Two consumer packages qualify to the same string; one finding.
    #[test]
    fn one_finding_per_name_across_package_views() {
        harnx_core::require_nextest();
        let raw = boundary_raw();
        let (config, layout, listings) = config_with_listed_long_server(&raw);
        let refs = [tool_ref(Some("p1")), tool_ref(Some("p2"))];

        let mut report = Report::default();
        check_name_lengths(&layout, &config, &refs, &listings, &mut report);
        assert_eq!(report.findings.len(), 1, "{report:#?}");
    }

    #[test]
    fn an_unlisted_server_is_skipped() {
        harnx_core::require_nextest();
        let raw = boundary_raw();
        let (config, layout, _) = config_with_listed_long_server(&raw);
        let refs = [tool_ref(Some("p"))];

        let mut report = Report::default();
        check_name_lengths(&layout, &config, &refs, &HashMap::new(), &mut report);
        assert!(report.findings.is_empty(), "{report:#?}");
    }
}
