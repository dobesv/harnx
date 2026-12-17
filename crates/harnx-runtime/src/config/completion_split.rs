//! Command-line tab completion extracted from config/mod.rs for code health.
use super::*;

/// Commands whose second word is a fixed list.
///
/// Kept as data rather than match arms so `command_complete` only carries the
/// cases that have to compute something.
const FIXED_SUBCOMMANDS: &[(&str, &[&str])] = &[
    (
        ".delete",
        &["agent", "session", "rag", "macro", "agent-data", "message"],
    ),
    (".call", &["tool", "bash"]),
    (".list", &["tools"]),
    (".drop", &["tool"]),
    (".dump", &["session"]),
    (
        ".edit",
        &["config", "agent", "session", "message", "rag-docs"],
    ),
    (
        ".info",
        &[
            "session",
            "model",
            "agent",
            "rag",
            "tools",
            "tool",
            "theme",
            "env",
            "terminal_status",
        ],
    ),
    (".title", &["generate", "now"]),
    (".use", &["tool"]),
];

fn fixed_subcommands(cmd: &str) -> Option<&'static [&'static str]> {
    FIXED_SUBCOMMANDS
        .iter()
        .find(|(name, _)| *name == cmd)
        .map(|(_, subcommands)| *subcommands)
}

struct SettingCompletion<'a> {
    name: &'a str,
    value_prefix: &'a str,
}

impl Config {
    fn complete_first_arg(
        &self,
        cmd: &str,
        precomputed_agents: Vec<String>,
    ) -> Vec<(String, Option<String>)> {
        match cmd {
            ".model" => list_models(&self.clients, ModelType::Chat)
                .into_iter()
                .map(|v| (v.id(), Some(v.description())))
                .collect(),
            ".rag" => map_completion_values(Self::list_rags()),
            ".agent" | ".session" => map_completion_values(precomputed_agents),
            ".macro" => map_completion_values(Self::list_macros()),
            ".starter" => match &self.agent {
                Some(agent) => agent
                    .conversation_staters()
                    .iter()
                    .enumerate()
                    .map(|(i, v)| ((i + 1).to_string(), Some(v.to_string())))
                    .collect(),
                None => vec![],
            },
            ".set" => {
                let mut values = vec![
                    "temperature",
                    "top_p",
                    "use_tools",
                    "bash_tools",
                    "compress_threshold",
                    "compaction_agent",
                    "model_fallbacks",
                    "rag_reranker_model",
                    "rag_top_k",
                    "max_output_tokens",
                    "dry_run",
                    "tool_use",
                    "stream",
                    "save",
                    "highlight",
                ];
                values.sort_unstable();
                values
                    .into_iter()
                    .map(|v| (format!("{v} "), None))
                    .collect()
            }
            _ => fixed_subcommands(cmd)
                .map(|subcommands| map_completion_values(subcommands.to_vec()))
                .unwrap_or_default(),
        }
    }

    /// Whether a `bash_tools` completion candidate can resolve to at least
    /// one inner-admissible tool. Toolset members are exact names and only
    /// count when they match an available declaration (mirroring
    /// `collect_selected_tool_names`), so a toolset whose resolvable members
    /// are all excluded stays out of the candidate list.
    fn bash_tools_candidate_admits(&self, name: &str, declarations: &HashSet<String>) -> bool {
        match self.toolsets.get(name) {
            Some(members) => members.iter().any(|member| {
                declarations.contains(member) && tool_selection::is_bash_inner_tool_allowed(member)
            }),
            None => tool_selection::is_bash_inner_tool_allowed(name),
        }
    }

    fn complete_use_tools_arg(&self, arg: &str) -> Vec<String> {
        let mut prefix = String::new();
        let mut ignores = HashSet::new();
        if let Some((v, _)) = arg.rsplit_once(',') {
            ignores = v.split(',').collect();
            prefix = format!("{v},");
        }
        let mut values = vec![];
        if prefix.is_empty() {
            values.push("*".to_string());
        }
        values.extend(
            self.tool_declarations_for_use_tools(Some("*"), self.active_package().as_deref())
                .0
                .iter()
                .map(|v| v.name.clone()),
        );
        values.extend(self.toolsets.keys().map(|v| v.to_string()));
        values
            .into_iter()
            .filter(|v| !ignores.contains(v.as_str()))
            .map(|v| format!("{prefix}{v}"))
            .collect()
    }

    fn complete_set_candidates(&self, setting: SettingCompletion<'_>) -> Vec<String> {
        match setting.name {
            "max_output_tokens" => match self.current_model().max_output_tokens() {
                Some(v) => vec![v.to_string()],
                None => vec![],
            },
            "dry_run" => complete_bool(self.dry_run),
            "stream" => complete_bool(self.stream),
            "save" => complete_bool(self.save),
            "tool_use" => complete_bool(self.tool_use),
            "use_tools" => self.complete_use_tools_arg(setting.value_prefix),
            // A candidate is useful only if it can resolve to at least one
            // tool script mode actually admits (`is_bash_inner_tool_allowed`).
            // Plain names pass the boundary check; toolsets pass when at least
            // one member that matches an available declaration does — a
            // toolset holding only excluded names (e.g. `*_session_handoff`)
            // would otherwise complete but resolve to an empty inner set,
            // silently leaving script mode off. `use_tools` keeps the full
            // candidate set.
            "bash_tools" => {
                let declarations: HashSet<String> = self
                    .tool_declarations_for_use_tools(Some("*"), self.active_package().as_deref())
                    .0
                    .iter()
                    .map(|declaration| declaration.name.clone())
                    .collect();
                self.complete_use_tools_arg(setting.value_prefix)
                    .into_iter()
                    .filter(|candidate| {
                        let name = candidate
                            .rsplit_once(',')
                            .map_or(candidate.as_str(), |(_, last)| last);
                        self.bash_tools_candidate_admits(name, &declarations)
                    })
                    .collect()
            }
            "rag_reranker_model" => list_models(&self.clients, ModelType::Reranker)
                .iter()
                .map(|v| v.id())
                .collect(),
            "highlight" => complete_bool(self.highlight),
            _ => vec![],
        }
    }

    fn complete_use_tool(&self) -> Vec<(String, Option<String>)> {
        let mut candidates: Vec<String> = self
            .tool_declarations_for_use_tools(Some("*"), self.active_package().as_deref())
            .0
            .iter()
            .map(|v| v.name.clone())
            .collect();
        candidates.extend(self.toolsets.keys().map(|v| v.to_string()));
        let active = self.active_tool_names();
        candidates
            .into_iter()
            .filter(|v| !active.contains(v))
            .map(|v| (v, None))
            .collect()
    }

    fn complete_drop_tool(&self) -> Vec<(String, Option<String>)> {
        let agent = self.extract_agent();
        let current = agent.use_tools().unwrap_or_default();
        current.into_iter().map(|s| (s, None)).collect()
    }

    pub fn command_complete(
        &self,
        cmd: &str,
        args: &[&str],
        precomputed_agents: Vec<String>,
    ) -> Vec<(String, Option<String>)> {
        let filter = args.last().unwrap_or(&"");
        let values = match (cmd, args.len()) {
            (_, 1) => self.complete_first_arg(cmd, precomputed_agents),
            (".set", 2) => self
                .complete_set_candidates(SettingCompletion {
                    name: args[0],
                    value_prefix: args[1],
                })
                .into_iter()
                .map(|v| (v, None))
                .collect(),
            (".use", 2) if args[0] == "tool" => self.complete_use_tool(),
            (".drop", 2) if args[0] == "tool" => self.complete_drop_tool(),
            (".agent", _) => complete_agent_variables(args[0]),
            _ => vec![],
        };
        fuzzy_filter(values, |v| v.0.as_str(), filter)
    }

    fn session_completion_target(&self, agent_ref: &str) -> (String, String) {
        use harnx_core::agent_ref::AgentRef;
        match AgentRef::parse(agent_ref) {
            AgentRef::Local(agent) => (agent.into_owned(), self.default_cluster_key().to_string()),
            AgentRef::Remote { agent, cluster } => (agent.into_owned(), cluster.into_owned()),
        }
    }

    /// Complete session IDs owned by an explicit agent selector, with a short
    /// timeout so an unreachable broker cannot block interactive completion.
    pub async fn list_sessions_for_completion(&self, agent_ref: &str) -> Vec<String> {
        let (agent, cluster) = self.session_completion_target(agent_ref);
        match tokio::time::timeout(
            std::time::Duration::from_millis(500),
            self.list_remote_sessions_with_meta(&cluster),
        )
        .await
        {
            Ok(Ok(sessions)) => sessions
                .into_iter()
                .filter(|session| session.agent_name.as_deref() == Some(agent.as_str()))
                .map(|session| session.id)
                .collect(),
            Ok(Err(e)) => {
                log::debug!("NATS session completion failed: {:#}", e);
                vec![]
            }
            Err(_) => {
                log::debug!("NATS session completion timed out");
                vec![]
            }
        }
    }
}

fn complete_bool(value: bool) -> Vec<String> {
    vec![(!value).to_string()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str) -> ToolDeclaration {
        ToolDeclaration {
            coalesce: None,
            prompt: None,
            name: name.to_string(),
            description: format!("tool {name}"),
            parameters: Default::default(),
            mcp_tool_name: None,
            mcp_server_name: None,
            call_template: None,
            result_template: None,
            idempotent_hint: None,
            read_only_hint: None,
            kind: None,
        }
    }

    #[test]
    fn session_completion_uses_default_cluster_for_bare_agent() {
        let default_config = Config::default();
        assert_eq!(
            default_config.session_completion_target("assistant"),
            ("assistant".to_string(), LOCAL_CLUSTER_KEY.to_string())
        );

        let cluster_config = Config {
            nats_routing: NatsRouting::Cluster("remote".to_string()),
            ..Config::default()
        };
        assert_eq!(
            cluster_config.session_completion_target("assistant"),
            ("assistant".to_string(), "remote".to_string())
        );
        assert_eq!(
            cluster_config.session_completion_target("assistant@prod"),
            ("assistant".to_string(), "prod".to_string())
        );
    }

    #[test]
    fn session_first_argument_completes_agents() {
        let config = Config::default();
        assert_eq!(
            config.command_complete(".session", &["alp"], vec!["alpha".into(), "beta".into()]),
            vec![("alpha".into(), None)],
        );
    }

    #[test]
    fn call_completes_tool_and_bash_subjects_but_not_script_words() {
        // `.call ` offers both subjects (#2630); the script after `bash`
        // is free text and completes nothing.
        let config = Config::default();
        let completed = config.command_complete(".call", &[""], vec![]);
        let names: Vec<String> = completed.into_iter().map(|(name, _)| name).collect();
        assert!(names.contains(&"tool".to_string()), "{names:?}");
        assert!(names.contains(&"bash".to_string()), "{names:?}");
        assert_eq!(
            config.command_complete(".call", &["ba"], vec![]),
            vec![("bash".to_string(), None)]
        );
        assert!(config
            .command_complete(".call", &["bash", "ec"], vec![])
            .is_empty());
        assert!(!config
            .command_complete(".call", &["tool"], vec![])
            .into_iter()
            .any(|(name, _)| name == "bash"));
    }

    #[test]
    fn set_completion_uses_setting_name_and_value_prefix() {
        let config = Config::default();
        let expected = (!config.stream).to_string();
        assert_eq!(
            config.command_complete(".set", &["stream", &expected], vec![]),
            vec![(expected, None)]
        );
        assert!(config
            .command_complete(".set", &["stream", "not-a-boolean"], vec![])
            .is_empty());
    }

    #[test]
    fn bash_tools_set_completion_lists_setting_and_filters_inner_forbidden_names() {
        // Injected MCP declarations keep the candidate set deterministic;
        // handoff candidates from agent files vary by host.
        let mut config = Config {
            tools: Tools::init_from_mcp(Some(vec![
                tool("fs_read"),
                tool("atlas_session_handoff"),
                tool("switch_agent"),
                tool("ask_user"),
                tool("bash"),
            ])),
            ..Config::default()
        };
        // `handoffs` resolves only to excluded names, `mixed` also has an
        // unresolved member that must not count either way, and `docs` has
        // an admissible member.
        config.toolsets.insert(
            "handoffs".to_string(),
            vec!["atlas_session_handoff".to_string()],
        );
        config.toolsets.insert(
            "mixed".to_string(),
            vec!["atlas_session_handoff".to_string(), "fs_read".to_string()],
        );
        config.toolsets.insert(
            "docs".to_string(),
            vec!["fs_read".to_string(), "no_such_tool".to_string()],
        );

        let first_arg = config.command_complete(".set", &["bash"], vec![]);
        assert!(first_arg.contains(&("bash_tools ".to_string(), None)));

        let use_tools = config.command_complete(".set", &["use_tools", ""], vec![]);
        let bash_tools = config.command_complete(".set", &["bash_tools", ""], vec![]);

        // use_tools completion is unchanged: control tools and every toolset
        // stay offerable (builtins precede toolsets in the candidate order).
        assert_eq!(
            use_tools,
            vec![
                ("*".to_string(), None),
                ("fs_read".to_string(), None),
                ("atlas_session_handoff".to_string(), None),
                ("switch_agent".to_string(), None),
                ("ask_user".to_string(), None),
                ("bash".to_string(), None),
                ("harnx_agent_session_history_read".to_string(), None),
                ("harnx_read_session_meta".to_string(), None),
                ("harnx_write_session_meta".to_string(), None),
                ("harnx_agent_session_compact".to_string(), None),
                ("handoffs".to_string(), None),
                ("mixed".to_string(), None),
                ("docs".to_string(), None),
            ]
        );
        // bash_tools offers only candidates that resolve to at least one
        // inner-admissible tool: `handoffs` drops out, `mixed` and `docs`
        // survive on their admissible members.
        assert_eq!(
            bash_tools,
            vec![
                ("*".to_string(), None),
                ("fs_read".to_string(), None),
                ("harnx_agent_session_history_read".to_string(), None),
                ("harnx_read_session_meta".to_string(), None),
                ("harnx_write_session_meta".to_string(), None),
                ("mixed".to_string(), None),
                ("docs".to_string(), None),
            ]
        );
    }

    /// Test that remote session completion gracefully degrades on unreachable cluster.
    ///
    /// Passes a bogus cluster name that has no NATS server; the method should:
    /// 1. Return an empty Vec (no panic/error)
    /// 2. Complete within the timeout (~500ms), not hang indefinitely.
    #[tokio::test]
    async fn test_remote_completion_graceful_degradation() {
        let config = Config::default();

        // Start timing before the call
        let start = std::time::Instant::now();

        // Call with a bogus-unreachable cluster name (no live NATS at this address)
        let result = config
            .list_sessions_for_completion("alpha@bogus-unreachable-cluster-xyz-9f8e7d")
            .await;

        let elapsed = start.elapsed();

        // THEN: graceful degradation — empty vec, no panic
        assert!(
            result.is_empty(),
            "remote completion on unreachable cluster should return empty vec, got: {:?}",
            result
        );

        // AND: completes within the timeout budget (500ms + margin)
        // The implementation uses 500ms timeout; we allow some overhead.
        assert!(
            elapsed < std::time::Duration::from_millis(1500),
            "remote completion should not hang; took {:?}",
            elapsed
        );
    }
}
