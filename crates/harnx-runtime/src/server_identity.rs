use harnx_core::package_namespace::{mcp_tool_prefix, sanitize_for_tool_name};
use harnx_core::script_tool::MAX_SCRIPT_TOOL_NAME_LEN;
use harnx_toolset::{server_identity_token, Registration};

/// The portable limit on a final model-facing tool name. Script tools already
/// reject longer names ([`MAX_SCRIPT_TOOL_NAME_LEN`]); servers such as the
/// OpenAPI tool server budget their own `<server>_<raw>` names against it, but
/// a package consumer qualifies names to `package__server_<raw>`, a prefix the
/// standalone generator cannot foresee. Names over the limit are reported at
/// the qualification boundary, never renamed: wrapper selectors are already
/// bound to the exact string.
pub const MAX_MODEL_TOOL_NAME_LEN: usize = MAX_SCRIPT_TOOL_NAME_LEN;

/// A final model-facing tool name over [`MAX_MODEL_TOOL_NAME_LEN`], with the
/// context a diagnostic needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameLimitViolation {
    /// The package whose view produced `name`, `None` for the top level.
    pub agent_package: Option<String>,
    /// The owning registration's package, `None` for a top-level server.
    pub package: Option<String>,
    pub server: String,
    /// The raw tool name, as the server registered it.
    pub operation: String,
    /// The over-long name itself, exactly as it is served.
    pub name: String,
}

impl NameLimitViolation {
    /// The violation for `name` — the model-facing name a consumer in
    /// `agent_package` sees — or `None` when it fits the limit.
    fn for_name(
        name: String,
        agent_package: Option<&str>,
        registration: &Registration,
        raw_tool: &str,
    ) -> Option<Self> {
        (name.chars().count() > MAX_MODEL_TOOL_NAME_LEN).then(|| Self {
            agent_package: agent_package.map(str::to_string),
            package: registration.package.clone(),
            server: registration.server.clone(),
            operation: raw_tool.to_string(),
            name,
        })
    }

    pub fn message(&self) -> String {
        let view = match &self.agent_package {
            Some(package) => format!("as seen from package '{package}'"),
            None => "as seen from the top level".to_string(),
        };
        format!(
            "model-facing tool name '{}' is {} characters, over the \
             {MAX_MODEL_TOOL_NAME_LEN}-character limit {view} (package '{}', server '{}', \
             operation '{}'); harnx serves the name unchanged so existing wrapper \
             selectors keep binding, but providers that cap tool names at \
             {MAX_MODEL_TOOL_NAME_LEN} characters will reject it",
            self.name,
            self.name.chars().count(),
            self.package.as_deref().unwrap_or("<top level>"),
            self.server,
            self.operation,
        )
    }
}

/// Worker-side source of truth for NATS tool names and route identities.
pub struct ServerIdentity;

impl ServerIdentity {
    /// Return `<package>__<config>__<server>` for packaged servers.
    ///
    /// Top-level servers use `__<config>__<server>`, including both leading
    /// separators so their identity cannot collide with a packaged server.
    pub fn identity_token(registration: &Registration) -> String {
        server_identity_token(
            registration.package.as_deref(),
            &registration.config,
            &registration.server,
        )
    }

    /// Return the tool name exposed to an agent in `agent_package`.
    pub fn agent_visible_name(
        agent_package: Option<&str>,
        registration: &Registration,
        raw_tool: &str,
    ) -> String {
        let server = sanitize_for_tool_name(&registration.server);
        let raw_tool = sanitize_for_tool_name(raw_tool);
        let prefix = match registration.package.as_deref() {
            Some(package) if Some(package) != agent_package => mcp_tool_prefix(package, &server),
            _ => server,
        };
        format!("{prefix}_{raw_tool}")
    }

    /// The qualification-boundary check on [`agent_visible_name`]: the name a
    /// model in `agent_package` sees, when it exceeds
    /// [`MAX_MODEL_TOOL_NAME_LEN`]. Returns the violation for a diagnostic;
    /// callers must report it, never rename — `parse_agent_tool_name` and
    /// wrapper selectors are bound to the exact string the name produces.
    pub fn name_limit_violation(
        agent_package: Option<&str>,
        registration: &Registration,
        raw_tool: &str,
    ) -> Option<NameLimitViolation> {
        NameLimitViolation::for_name(
            Self::agent_visible_name(agent_package, registration, raw_tool),
            agent_package,
            registration,
            raw_tool,
        )
    }

    /// Resolve an agent-visible name to `(identity token, raw tool name)`.
    ///
    /// Qualified cross-package names are checked first. Bare names prefer
    /// registrations from `active_package` and top-level registrations before
    /// falling back to another package. Broader collision handling is tracked
    /// by #1356.
    pub fn parse_agent_tool_name(
        name: &str,
        known: &[Registration],
        active_package: Option<&str>,
    ) -> Option<(String, String)> {
        Self::resolve_qualified_name(name, known)
            .or_else(|| Self::resolve_local_name(name, known, active_package))
            .or_else(|| Self::resolve_cross_package_fallback(name, known, active_package))
    }

    fn resolve_qualified_name(name: &str, known: &[Registration]) -> Option<(String, String)> {
        Self::resolve_from(
            name,
            known
                .iter()
                .filter(|registration| registration.package.is_some()),
            |registration, tool| {
                let package = registration.package.as_deref()?;
                let server = sanitize_for_tool_name(&registration.server);
                let raw_tool = sanitize_for_tool_name(&tool.name);
                Some(format!("{}_{raw_tool}", mcp_tool_prefix(package, &server)))
            },
        )
    }

    fn resolve_local_name(
        name: &str,
        known: &[Registration],
        active_package: Option<&str>,
    ) -> Option<(String, String)> {
        Self::resolve_from(
            name,
            known.iter().filter(|registration| {
                registration.package.is_none() || registration.package.as_deref() == active_package
            }),
            |registration, tool| {
                Some(Self::agent_visible_name(
                    registration.package.as_deref(),
                    registration,
                    &tool.name,
                ))
            },
        )
    }

    fn resolve_cross_package_fallback(
        name: &str,
        known: &[Registration],
        active_package: Option<&str>,
    ) -> Option<(String, String)> {
        Self::resolve_from(
            name,
            known.iter().filter(|registration| {
                registration.package.is_some() && registration.package.as_deref() != active_package
            }),
            |registration, tool| {
                Some(Self::agent_visible_name(
                    registration.package.as_deref(),
                    registration,
                    &tool.name,
                ))
            },
        )
    }

    fn resolve_from<'a>(
        name: &str,
        registrations: impl Iterator<Item = &'a Registration>,
        candidate_name: impl Fn(&Registration, &harnx_toolset::ToolSpec) -> Option<String>,
    ) -> Option<(String, String)> {
        for registration in registrations {
            for tool in &registration.tools {
                if candidate_name(registration, tool).as_deref() == Some(name) {
                    return Some((Self::identity_token(registration), tool.name.clone()));
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{ServerIdentity, MAX_MODEL_TOOL_NAME_LEN};
    use harnx_toolset::{Registration, ToolSpec};
    use serde_json::json;

    fn registration(package: Option<&str>) -> Registration {
        Registration {
            instructions_template: None,
            user_id: None,
            ownerless_only: false,
            connection_id: None,
            package: package.map(str::to_string),
            config: "tools".to_string(),
            server: "fs".to_string(),
            tools: vec![ToolSpec {
                cancellation_guarantee: Default::default(),
                name: "read".to_string(),
                description: String::new(),
                input_schema: json!({ "type": "object" }),
                idempotent_hint: true,
                read_only_hint: true,
                timeout_secs: None,
                meta: None,
            }],
            schema_version: 1,
            proto_version: 1,
        }
    }

    #[test]
    fn same_package_name_is_bare() {
        harnx_core::require_nextest();
        let registration = registration(Some("p"));
        assert_eq!(
            ServerIdentity::agent_visible_name(Some("p"), &registration, "read"),
            "fs_read"
        );
    }

    #[test]
    fn cross_package_name_is_qualified() {
        harnx_core::require_nextest();
        let registration = registration(Some("p"));
        assert_eq!(
            ServerIdentity::agent_visible_name(Some("other"), &registration, "read"),
            "p__fs_read"
        );
    }

    #[test]
    fn top_level_name_is_bare() {
        harnx_core::require_nextest();
        let registration = registration(None);
        assert_eq!(
            ServerIdentity::agent_visible_name(Some("p"), &registration, "read"),
            "fs_read"
        );
    }

    /// One registration whose bare `<server>_<raw>` name is exactly at the
    /// 64-character limit: the same-package view fits; every other view,
    /// the top level included, qualifies to `q__server_<raw>` and goes over.
    fn boundary_registration() -> Registration {
        let mut registration = registration(Some("q"));
        registration.server = "srv".to_string();
        registration.tools = vec![ToolSpec {
            name: "o".repeat(MAX_MODEL_TOOL_NAME_LEN - "srv_".len()),
            ..registration.tools.into_iter().next().unwrap()
        }];
        registration
    }

    #[test]
    fn same_package_boundary_name_does_not_violate() {
        harnx_core::require_nextest();
        let registration = boundary_registration();

        let name = ServerIdentity::agent_visible_name(
            Some("q"),
            &registration,
            &registration.tools[0].name,
        );
        assert_eq!(name.chars().count(), MAX_MODEL_TOOL_NAME_LEN);
        assert_eq!(
            ServerIdentity::name_limit_violation(
                Some("q"),
                &registration,
                &registration.tools[0].name
            ),
            None
        );
    }

    #[test]
    fn cross_package_qualification_over_the_boundary_violates() {
        harnx_core::require_nextest();
        let registration = boundary_registration();
        let raw = registration.tools[0].name.clone();
        let violation = ServerIdentity::name_limit_violation(Some("p"), &registration, &raw)
            .expect("qualified view goes over the limit");

        assert_eq!(violation.agent_package.as_deref(), Some("p"));
        assert_eq!(violation.package.as_deref(), Some("q"));
        assert_eq!(violation.server, "srv");
        assert_eq!(violation.operation, raw);
        assert_eq!(
            violation.name,
            ServerIdentity::agent_visible_name(Some("p"), &registration, &raw)
        );
        assert_eq!(violation.name.chars().count(), MAX_MODEL_TOOL_NAME_LEN + 3);
    }

    #[test]
    fn a_bare_name_one_over_the_boundary_violates_from_top_level() {
        harnx_core::require_nextest();
        let mut registration = registration(None);
        registration.server = "srv".to_string();
        registration.tools = vec![ToolSpec {
            name: "o".repeat(MAX_MODEL_TOOL_NAME_LEN + 1 - "srv_".len()),
            ..registration.tools.into_iter().next().unwrap()
        }];
        let raw = registration.tools[0].name.clone();

        let name = ServerIdentity::agent_visible_name(None, &registration, &raw);
        assert_eq!(name.chars().count(), MAX_MODEL_TOOL_NAME_LEN + 1);
        let violation = ServerIdentity::name_limit_violation(None, &registration, &raw)
            .expect("bare name over the limit");
        assert_eq!(violation.package, None);
        for expected in ["65 characters", "package '<top level>'", "server 'srv'"] {
            assert!(
                violation.message().contains(expected),
                "{}",
                violation.message()
            );
        }
        assert!(
            violation.message().contains(&violation.operation),
            "{}",
            violation.message()
        );
    }

    #[test]
    fn reverse_parse_round_trips_visible_names() {
        harnx_core::require_nextest();
        let same_package = registration(Some("active"));
        let top_level = registration(None);
        let cross_package = registration(Some("p"));
        let known = [
            same_package.clone(),
            top_level.clone(),
            cross_package.clone(),
        ];

        assert_eq!(
            ServerIdentity::parse_agent_tool_name("fs_read", &known, Some("active")),
            Some((
                ServerIdentity::identity_token(&same_package),
                "read".to_string()
            ))
        );
        assert_eq!(
            ServerIdentity::parse_agent_tool_name("p__fs_read", &known, Some("active")),
            Some((
                ServerIdentity::identity_token(&cross_package),
                "read".to_string()
            ))
        );
        assert_eq!(
            ServerIdentity::parse_agent_tool_name(
                "fs_read",
                std::slice::from_ref(&top_level),
                None,
            ),
            Some((
                ServerIdentity::identity_token(&top_level),
                "read".to_string()
            ))
        );
        assert_eq!(
            ServerIdentity::parse_agent_tool_name(
                "fs_read",
                std::slice::from_ref(&cross_package),
                Some("active"),
            ),
            Some((
                ServerIdentity::identity_token(&cross_package),
                "read".to_string()
            ))
        );
    }
}
