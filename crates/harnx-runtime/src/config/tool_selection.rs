//! Package-aware tool selection and agent-owned whitelist merging.
use super::{
    bash_declaration::{synthesize_bash_declaration, BASH_TOOL_NAME},
    tool_name_selector, AgentConfig, Config, ToolDeclaration,
};
use harnx_core::{
    package_namespace::{pkg_from_qualified, sanitize_for_tool_name},
    skills::Skill,
};
use std::{collections::HashSet, sync::Arc};

impl Config {
    pub fn select_tools(&self, agent: &AgentConfig) -> Option<Vec<ToolDeclaration>> {
        let package = pkg_from_qualified(agent.name());
        let mut functions = self
            .agent_tool_selectors(agent)
            .map(|use_tools| self.select_tools_for_package(&use_tools, package))
            .unwrap_or_default();
        let bash_inner =
            self.select_bash_inner_tools(agent.bash_tools().as_deref().unwrap_or(&[]), package);
        if !bash_inner.is_empty() {
            // While script mode is active the name `bash` is reserved: the
            // model gets the synthesized declaration, and an external tool of
            // the same name is not exposed. Dispatch goes with the reserved
            // stub provider (see `bash_provider`), so a `bash` call can never
            // route to a raw-alias external tool either.
            functions.retain(|v| v.name != BASH_TOOL_NAME);
            functions.push(synthesize_bash_declaration(&bash_inner));
        }
        (!functions.is_empty()).then_some(functions)
    }

    /// The agent's `use_tools` and those of its skills; `None` when neither
    /// selects anything. Skill selectors are added here and never stored in the
    /// agent's `use_tools`, which sessions record and `.set use_tools` replaces.
    pub(crate) fn agent_tool_selectors(&self, agent: &AgentConfig) -> Option<Vec<String>> {
        let package = pkg_from_qualified(agent.name());
        let from_skills: Vec<String> = resolved_skills(agent)
            .iter()
            .flat_map(|skill| {
                skill_tool_selectors(skill, package, Some(&|s| self.selects_tools(s, package)))
            })
            .collect();
        let use_tools = agent.use_tools();
        if from_skills.is_empty() {
            return use_tools;
        }
        Some([use_tools.unwrap_or_default(), from_skills].concat())
    }

    /// Log the skill selectors that match no tool, so that a skill whose tools
    /// are missing can be told apart from a model that doesn't use them.
    pub(crate) fn warn_unmatched_skill_tools(&self, agent: &AgentConfig) {
        if !self.tool_use {
            return;
        }
        let package = pkg_from_qualified(agent.name());
        let matches = |selector: &str| self.selects_tools(selector, package);
        for skill in resolved_skills(agent) {
            let name = match &skill.package {
                Some(package) => format!("{package}/{}", skill.name),
                None => skill.name.clone(),
            };
            for selector in skill_tool_selectors(skill, package, Some(&matches)) {
                if !matches(&selector) {
                    log::warn!(
                        "agent '{}': no tool matches `{selector}` in `use_tools` of skill '{name}'",
                        agent.name(),
                    );
                }
            }
        }
    }

    fn selects_tools(&self, selector: &str, package: Option<&str>) -> bool {
        !self
            .select_tools_for_package(&[selector.to_string()], package)
            .is_empty()
    }

    /// The agent tool selection resolves for the active session:
    /// [`Config::extract_agent`] with the active session's `bash_tools`
    /// record overlaid on it.
    ///
    /// Applying the overlay here — when the config resolves its own active
    /// agent, before `Input` construction — is the explicit signal that
    /// separates the active agent from any other agent `select_tools` is
    /// asked about. Name comparisons cannot do that: an unnamed session and
    /// the default compaction summarizer both resolve to `%%`, which made
    /// the summarizer pick up the session's selectors and synthesize a
    /// `bash` declaration for the compaction model. Separately-built inputs
    /// (like the summarizer in `compaction::fetch_summary`) never pass
    /// through here, so they keep their own `bash_tools`.
    ///
    /// `session::new` and other snapshot paths keep using `extract_agent`
    /// directly, so switching sessions cannot carry one session's override
    /// into the next session's snapshot.
    pub fn tool_selection_agent(&self) -> crate::config::Agent {
        let mut agent = self.extract_agent();
        if let Some(bash_tools) = self
            .session
            .as_ref()
            .and_then(|session| session.bash_tools())
        {
            agent.set_bash_tools(Some(bash_tools));
        }
        agent
    }

    /// Whether the active agent's `bash_tools` (the session's record over the
    /// agent's own, as resolved by `tool_selection_agent`) resolves to a
    /// non-empty inner set, meaning the `bash` tool name is reserved for
    /// script mode.
    pub fn bash_tools_active(&self) -> bool {
        let agent = self.tool_selection_agent();
        !self.bash_tool_names(&agent).is_empty()
    }

    /// Full declarations of the active agent's `bash_tools` inner set, used
    /// by the `BashProvider` to build the script-mode `ToolSpec`s the
    /// harnx-script backend exposes as shell commands. Empty when script
    /// mode is inactive; same resolution and ordering as `bash_tool_names`.
    // qual:api — pub convenience for embedders; runtime rounds call
    // `bash_inner_tool_declarations_with` to thread one captured set.
    pub fn bash_inner_tool_declarations(&self) -> Vec<ToolDeclaration> {
        self.bash_inner_tool_declarations_with(
            &self.nats_tool_declarations_snapshot(),
            &self.accepted_script_tools(),
        )
    }

    /// Same resolution against one round capture (decision 12): the NATS
    /// declarations and the accepted script-tool view are the same sets the
    /// round's advertisements were built from, so the bash inner catalog
    /// cannot name a tool the round does not serve.
    pub(crate) fn bash_inner_tool_declarations_with(
        &self,
        nats_declarations: &[ToolDeclaration],
        script_tools: &[Arc<super::script_tools::ResolvedScriptTool>],
    ) -> Vec<ToolDeclaration> {
        let agent = self.tool_selection_agent();
        let package = harnx_core::package_namespace::pkg_from_qualified(agent.name());
        self.select_bash_inner_tools_with(
            agent.bash_tools().as_deref().unwrap_or(&[]),
            package,
            nats_declarations,
            script_tools,
        )
    }

    /// The inner tool set script mode exposes as shell commands, resolved from
    /// the given agent's `bash_tools` selectors. Independent of `use_tools`: a
    /// tool can be bash-only. Empty when `bash_tools` is unset, empty, matches
    /// nothing, or tool use is disabled. Sorted by name for stable
    /// declaration descriptions and provider wiring. The active session's
    /// override reaches this through [`Config::tool_selection_agent`].
    pub fn bash_tool_names(&self, agent: &AgentConfig) -> Vec<String> {
        let package = harnx_core::package_namespace::pkg_from_qualified(agent.name());
        self.select_bash_inner_tools(agent.bash_tools().as_deref().unwrap_or(&[]), package)
            .into_iter()
            .map(|declaration| declaration.name)
            .collect()
    }

    /// Resolve `bash_tools` selectors against the available declarations using
    /// the same machinery as `use_tools`, then drop names that must stay at
    /// the model boundary.
    fn select_bash_inner_tools(
        &self,
        bash_tools: &[String],
        package: Option<&str>,
    ) -> Vec<ToolDeclaration> {
        self.select_bash_inner_tools_with(
            bash_tools,
            package,
            &self.nats_tool_declarations_snapshot(),
            &self.accepted_script_tools(),
        )
    }

    /// Same resolution against one round capture: the declaration pool and
    /// the accepted script-tool view come from the caller, which built the
    /// round's advertisements from the same sets.
    fn select_bash_inner_tools_with(
        &self,
        bash_tools: &[String],
        package: Option<&str>,
        nats_declarations: &[ToolDeclaration],
        script_tools: &[Arc<super::script_tools::ResolvedScriptTool>],
    ) -> Vec<ToolDeclaration> {
        if !self.tool_use || bash_tools.is_empty() {
            return Vec::new();
        }
        let selectors_str = bash_tools.join(",");
        let (declarations, _) = self.tool_declarations_for_use_tools_with_script_tools(
            Some(&selectors_str),
            package,
            nats_declarations,
            script_tools,
        );
        let tool_names = self.collect_selected_tool_names(bash_tools, &declarations);
        let mut inner: Vec<ToolDeclaration> = declarations
            .into_iter()
            .filter(|declaration| {
                tool_names.contains(&declaration.name)
                    && is_bash_inner_tool_allowed(&declaration.name)
            })
            .collect();
        inner.sort_by(|a, b| a.name.cmp(&b.name));
        inner
    }

    /// Select tools without requiring an agent configuration.
    ///
    /// Cached tool declarations must already use the names visible from `package`
    /// (same-package bare names, cross-package qualified names). The package also
    /// controls the spelling of generated handoff declarations. Returns an empty
    /// list when tool use is disabled or no selectors match.
    pub fn select_tools_for_package(
        &self,
        use_tools: &[String],
        package: Option<&str>,
    ) -> Vec<ToolDeclaration> {
        let script_tools = self.accepted_script_tools();
        self.select_tools_for_package_with_script_tools(use_tools, package, &script_tools)
    }

    /// Same selection with a precomputed accepted script-tool view (decision
    /// 12). An empty view resolves base tools only, which serves the
    /// script-tool inner-selector resolution.
    pub(crate) fn select_tools_for_package_with_script_tools(
        &self,
        use_tools: &[String],
        package: Option<&str>,
        script_tools: &[Arc<super::script_tools::ResolvedScriptTool>],
    ) -> Vec<ToolDeclaration> {
        if !self.tool_use {
            return Vec::new();
        }
        let use_tools_str = use_tools.join(",");
        let nats_declarations = self.nats_tool_declarations_snapshot();
        let (declarations, _) = self.tool_declarations_for_use_tools_with_script_tools(
            Some(&use_tools_str),
            package,
            &nats_declarations,
            script_tools,
        );
        let tool_names = self.collect_selected_tool_names(use_tools, &declarations);

        let mut functions: Vec<ToolDeclaration> = declarations
            .iter()
            .filter(|v| tool_names.contains(&v.name))
            .cloned()
            .collect();
        self.merge_agent_owned_tools(&mut functions, &tool_names);

        functions
    }

    /// Resolve helper tools for middleware and lifecycle scripts, excluding
    /// tools that must stay at the model boundary. Cached declarations must
    /// already use the names visible from `package`, as in
    /// [`Config::select_tools_for_package`].
    pub(crate) fn select_script_tools_for_package(
        &self,
        selectors: &[String],
        package: Option<&str>,
    ) -> Vec<ToolDeclaration> {
        self.select_tools_for_package(selectors, package)
            .into_iter()
            .filter(|tool| is_bash_inner_tool_allowed(&tool.name))
            .collect()
    }

    /// Resolve the concrete set of tool names selected by `use_tools`,
    /// expanding toolset names and glob selectors against the available
    /// `declarations`.
    fn collect_selected_tool_names(
        &self,
        use_tools: &[String],
        declarations: &[ToolDeclaration],
    ) -> HashSet<String> {
        let declaration_names: HashSet<String> =
            declarations.iter().map(|v| v.name.to_string()).collect();
        let mut tool_names: HashSet<String> = HashSet::new();
        for item in use_tools.iter().map(|s| s.trim()) {
            if let Some(values) = self.toolset_members(item) {
                tool_names.extend(
                    values
                        .iter()
                        .filter(|v| declaration_names.contains(v.as_str()))
                        .cloned(),
                );
            } else {
                let matches = selector_matcher(item);
                tool_names.extend(
                    declaration_names
                        .iter()
                        .filter(|name| matches(name))
                        .cloned(),
                );
            }
        }
        tool_names
    }

    /// The members of the toolset `selector` names, as written or in its
    /// tool-name-sanitized spelling; `None` when it names no toolset.
    pub(crate) fn toolset_members(&self, selector: &str) -> Option<&Vec<String>> {
        let sanitized = harnx_core::package_namespace::sanitize_for_tool_name(selector);
        self.toolsets.get(selector).or_else(|| {
            (sanitized != selector)
                .then(|| self.toolsets.get(&sanitized))
                .flatten()
        })
    }

    /// Merge in any agent-owned tool declarations (e.g. handoff tools, builtins)
    /// that are permitted by `tool_names` but not already present in `functions`.
    /// The `tool_names` whitelist ensures `agent.tools()` cannot smuggle in tools
    /// that `use_tools` did not request.
    fn merge_agent_owned_tools(
        &self,
        functions: &mut Vec<ToolDeclaration>,
        tool_names: &HashSet<String>,
    ) {
        let Some(active_agent) = &self.agent else {
            return;
        };
        let existing_names: HashSet<String> =
            functions.iter().map(|v| v.name.to_string()).collect();
        functions.extend(
            active_agent
                .tools()
                .declarations()
                .into_iter()
                .filter(|v| tool_names.contains(&v.name) && !existing_names.contains(&v.name)),
        );
    }
}

/// The skills read for `agent`. Empty while they haven't been, in which case
/// the agent's prompt fails to render.
pub(crate) fn resolved_skills(agent: &AgentConfig) -> &[Skill] {
    agent.resolved_skills().unwrap_or_default()
}

/// The skill's `use_tools` as an agent in `agent_package` has to spell them.
///
/// The selectors of a skill from another package name that package's tools
/// first (`<package>__<selector>`) and are taken as written only when that
/// matches nothing. `matches` reports whether a selector matches a tool; pass
/// `None` before the tool servers have started, when both spellings count.
pub(crate) fn skill_tool_selectors(
    skill: &Skill,
    agent_package: Option<&str>,
    matches: Option<&dyn Fn(&str) -> bool>,
) -> Vec<String> {
    let package = skill
        .package
        .as_deref()
        .filter(|package| Some(*package) != agent_package);
    let Some(package) = package.map(sanitize_for_tool_name) else {
        return skill.use_tools.clone();
    };
    skill
        .use_tools
        .iter()
        .flat_map(|selector| {
            let own = format!("{package}__{selector}");
            match matches {
                None => vec![own, selector.clone()],
                Some(matches) if matches(&own) => vec![own],
                Some(_) => vec![selector.clone()],
            }
        })
        .collect()
}

/// Whether a tool name is selected by `selector`, a `use_tools` entry that
/// isn't a toolset name: the entry as written, or its tool-name-sanitized
/// spelling, so `issue.brief` also selects `issue_brief`.
pub(crate) fn selector_matcher(selector: &str) -> impl Fn(&str) -> bool {
    let sanitized = harnx_core::package_namespace::sanitize_for_tool_name(selector);
    let sanitized_selector = (sanitized != selector).then(|| tool_name_selector(&sanitized));
    let selector = tool_name_selector(selector);
    move |name| {
        selector.is_match(name)
            || sanitized_selector
                .as_ref()
                .is_some_and(|sanitized| sanitized.is_match(name))
    }
}

/// Whether a tool name may appear in the script-mode inner set. The script
/// tool itself and the control-flow tools must stay at the model boundary:
/// a script cannot spawn another script, hand the session to another agent,
/// or park on a human-in-the-loop prompt.
pub(crate) fn is_bash_inner_tool_allowed(name: &str) -> bool {
    name != BASH_TOOL_NAME
        && name != "switch_agent"
        // Compaction is scheduled for the agent loop's next request; a script
        // has no next request of its own.
        && name != crate::session_compact_tool::TOOL_NAME
        && name != "ask_user"
        && !name.ends_with("_session_handoff")
}
