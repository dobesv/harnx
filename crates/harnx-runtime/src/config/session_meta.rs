use harnx_core::execution_context::ExecutionContextObservation;
use std::collections::BTreeSet;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq)]
pub struct SessionMeta {
    pub id: String,
    pub session_id: Option<String>,
    /// The session that delegated to this one, for a sub-agent's session.
    pub parent_session_id: Option<String>,
    pub agent_name: Option<String>,
    pub title: Option<String>,
    pub user_id: Option<String>,
    pub modified: Option<SystemTime>,
    pub contexts: Vec<ExecutionContextObservation>,
    /// Whether the session has unread attention.
    pub unread: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerMatchMode {
    Local,
    Remote,
}

/// The caller's current execution context, observed once per listing and
/// compared against each session's recorded contexts.
#[derive(Debug, Clone, PartialEq)]
pub struct PickerQueryContext {
    pub observation: ExecutionContextObservation,
    pub mode: PickerMatchMode,
}

impl PickerQueryContext {
    pub async fn observe_current(mode: PickerMatchMode) -> Self {
        let current_dir = std::env::current_dir().unwrap_or_default();
        Self {
            observation: ExecutionContextObservation::observe_async(
                current_dir.clone(),
                current_dir,
            )
            .await,
            mode,
        }
    }
}

/// Recency sort key: ascending order puts the newest session first.
pub fn session_recency_key(session: &SessionMeta) -> u128 {
    if let Some(modified_ms) = session
        .modified
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis())
    {
        return u128::MAX - modified_ms;
    }
    if let Some(seconds) = crate::utils::session_name::decode_timestamp_session_id(&session.id) {
        return u128::MAX - (seconds as u128 * 1_000);
    }
    if let Ok(uuid) = uuid::Uuid::parse_str(&session.id) {
        if uuid.get_version_num() == 7 {
            if let Some(timestamp) = uuid.get_timestamp() {
                let (seconds, nanos) = timestamp.to_unix();
                return u128::MAX - ((seconds as u128 * 1_000) + (nanos as u128 / 1_000_000));
            }
        }
    }
    u128::MAX
}

/// Automatic selection intentionally remains recency-only.
pub fn find_matching_session(sessions: &[SessionMeta], agent_name: &str) -> Option<String> {
    let mut candidates: Vec<&SessionMeta> = sessions
        .iter()
        .filter(|session| session.agent_name.as_deref() == Some(agent_name))
        .collect();
    candidates.sort_by_key(|session| session_recency_key(session));
    candidates.first().map(|session| session.id.clone())
}

/// Existing recency-only ordering used outside the interactive picker.
pub fn sort_sessions_for_picker(mut sessions: Vec<SessionMeta>) -> Vec<SessionMeta> {
    sessions.sort_by_key(session_recency_key);
    sessions
}

/// Context-aware interactive picker ordering. Contexts are also reordered so
/// the first one is the safe context rendered for that row.
///
/// Context match tier is the primary signal, so a session matching the current
/// repo/branch/working-directory sorts above a better-unread-but-unrelated one.
/// Unread is a secondary tiebreaker within a tier, then recency.
pub fn sort_sessions_for_picker_with_context(
    mut sessions: Vec<SessionMeta>,
    query: &PickerQueryContext,
) -> Vec<SessionMeta> {
    for session in &mut sessions {
        session.contexts.sort_by(|left, right| {
            context_match_tier(left, query)
                .cmp(&context_match_tier(right, query))
                .then_with(|| right.observed_at.cmp(&left.observed_at))
        });
    }
    sessions.sort_by(|left, right| {
        // Context match tier is the primary signal (lower tier = better match).
        session_match_tier(left, query)
            .cmp(&session_match_tier(right, query))
            // Unread is a secondary tiebreaker within the same tier
            // (false < true, so unread=true comes before unread=false).
            .then_with(|| right.unread.cmp(&left.unread))
            // Then by recency.
            .then_with(|| session_recency_key(left).cmp(&session_recency_key(right)))
    });
    sessions
}

/// Sessions that match `query` (see [`session_matches_context`]), newest
/// first. Each kept session's contexts are reordered like the interactive
/// picker does, so the label shows the matching context.
pub fn matching_sessions_newest_first(
    sessions: Vec<SessionMeta>,
    query: &PickerQueryContext,
) -> Vec<SessionMeta> {
    let matching = sessions
        .into_iter()
        .filter(|session| session_matches_context(session, query))
        .collect();
    sort_sessions_for_picker(sort_sessions_for_picker_with_context(matching, query))
}

/// Tier a session's best recorded context reaches against `query`, lower is
/// better: 0 = same working directory (Local mode only) or same primary repo
/// and branch, 1 = same repo only, 2 = same branch only, 3 = nothing (or no
/// recorded context). The interactive picker sorts on this tier.
pub(crate) fn session_match_tier(session: &SessionMeta, query: &PickerQueryContext) -> u8 {
    session
        .contexts
        .iter()
        .map(|context| context_match_tier(context, query))
        .min()
        .unwrap_or(3)
}

/// Tier that counts as "this session belongs to where I am". Repo-only and
/// branch-only tiers are too noisy (every repo has a `main`) to suggest or
/// highlight a session.
const MATCHING_TIER: u8 = 0;

/// Whether `session` matches the current folder or repo+branch: the top tier
/// of [`session_match_tier`]. Pickers use this to highlight sessions and to
/// suggest them for resumption, so it must stay in step with the sort.
pub fn session_matches_context(session: &SessionMeta, query: &PickerQueryContext) -> bool {
    session_match_tier(session, query) == MATCHING_TIER
}

fn context_match_tier(context: &ExecutionContextObservation, query: &PickerQueryContext) -> u8 {
    let repository_matches = same_present(
        context.primary_repository(),
        query.observation.primary_repository(),
    );
    let branch_matches = same_present(context.branch(), query.observation.branch());
    if local_directory_matches(context, query) {
        return 0;
    }
    if repository_matches {
        return if branch_matches { 0 } else { 1 };
    }
    if branch_matches {
        2
    } else {
        3
    }
}

fn same_present(left: Option<&str>, right: Option<&str>) -> bool {
    matches!((left, right), (Some(left), Some(right)) if left == right)
}

fn local_directory_matches(
    context: &ExecutionContextObservation,
    query: &PickerQueryContext,
) -> bool {
    query.mode == PickerMatchMode::Local
        && context.working_directory == query.observation.working_directory
}

impl SessionMeta {
    /// Where the session last worked: the Git worktree of its latest tool
    /// call inside one, or the latest folder if none was. `None` until a tool
    /// call reports a folder.
    pub fn directory(&self) -> Option<&str> {
        self.contexts
            .iter()
            .max_by_key(|context| (context.repository.is_some(), context.observed_at))
            .map(|context| match &context.repository {
                Some(repository) => repository.worktree_root.as_str(),
                None => context.working_directory.as_str(),
            })
    }

    // qual:api — keep the single-line label for callers outside the TUI.
    pub fn picker_label(&self) -> String {
        let heading = self.picker_heading(None);
        match self.picker_context_label() {
            Some(context) => format!("{heading}  ·  {context}"),
            None => heading,
        }
    }

    /// Put the routed display name before variable-length session text when
    /// the picker spans several agents.
    pub fn picker_heading(&self, display_agent: Option<&str>) -> String {
        let mut heading = String::new();
        if self.unread {
            heading.push_str("● ");
        }
        if let Some(name) = display_agent {
            heading.push_str(name);
            heading.push_str("  ·  ");
        }
        heading.push_str(&self.id);
        if let Some(title) = &self.title {
            heading.push_str("  ");
            heading.push_str(title);
        }
        heading
    }

    /// Only show repository and branch information, never filesystem paths.
    pub fn picker_context_label(&self) -> Option<String> {
        let context = self
            .contexts
            .iter()
            .find(|context| context.primary_repository().is_some() || context.branch().is_some())?;
        let mut label = match (context.primary_repository(), context.branch()) {
            (Some(repository), Some(branch)) => format!("{repository} @ {branch}"),
            (Some(repository), None) => repository.to_string(),
            (None, Some(branch)) => format!("branch {branch}"),
            (None, None) => return None,
        };
        let repository_count = self
            .contexts
            .iter()
            .filter_map(ExecutionContextObservation::primary_repository)
            .collect::<BTreeSet<_>>()
            .len();
        let additional = repository_count - usize::from(context.primary_repository().is_some());
        if additional > 0 {
            label.push_str(&format!("  +{additional} repos"));
        }
        Some(label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration as ChronoDuration, Utc};
    use harnx_core::execution_context::{
        GitRemoteObservation, GitRepositoryObservation, ToolObservationProvenance,
        EXECUTION_CONTEXT_VERSION,
    };
    use std::time::{Duration, UNIX_EPOCH};

    fn session_meta(name: &str) -> SessionMeta {
        SessionMeta {
            parent_session_id: None,
            id: name.to_string(),
            session_id: None,
            agent_name: None,
            title: None,
            modified: None,
            contexts: Vec::new(),
            user_id: None,
            unread: false,
        }
    }

    fn context(
        repo: Option<&str>,
        branch: Option<&str>,
        cwd: &str,
        age: i64,
    ) -> ExecutionContextObservation {
        ExecutionContextObservation {
            version: EXECUTION_CONTEXT_VERSION,
            observed_at: Utc::now() - ChronoDuration::seconds(age),
            workspace_root: cwd.to_string(),
            working_directory: cwd.to_string(),
            repository: Some(GitRepositoryObservation {
                worktree_root: cwd.to_string(),
                branch: branch.map(str::to_string),
                remotes: repo
                    .map(|repository| {
                        vec![GitRemoteObservation {
                            name: "origin".to_string(),
                            repository: repository.to_string(),
                            primary: true,
                        }]
                    })
                    .unwrap_or_default(),
            }),
            provenance: Some(ToolObservationProvenance::new(
                "scope", "fs", "read", "call",
            )),
        }
    }

    #[test]
    fn directory_prefers_the_latest_git_worktree() {
        let mut session = session_meta("session");
        assert_eq!(session.directory(), None);

        let mut outside_git = context(None, None, "/notes/latest", 1);
        outside_git.repository = None;
        let mut older_outside_git = context(None, None, "/notes/older", 9);
        older_outside_git.repository = None;
        session.contexts = vec![older_outside_git, outside_git];
        assert_eq!(session.directory(), Some("/notes/latest"));

        let mut worktree = context(None, None, "/repo/latest", 5);
        worktree.working_directory = "/repo/latest/src".to_string();
        session.contexts.push(context(None, None, "/repo/older", 7));
        session.contexts.push(worktree);
        assert_eq!(session.directory(), Some("/repo/latest"));
    }

    #[test]
    fn test_sort_recency_fallback() {
        let older = session_meta("018f0d1c-5b2a-7000-8000-000000000000");
        let newer = session_meta("018f0d1c-5b2b-7000-8000-000000000000");
        let sorted = sort_sessions_for_picker(vec![older, newer.clone()]);
        assert_eq!(sorted[0].id, newer.id);
    }

    #[test]
    fn test_sort_modified_beats_id_timestamp() {
        let mut first = session_meta("018f0d1c-5b2b-7000-8000-000000000000");
        first.modified = Some(UNIX_EPOCH + Duration::from_secs(10));
        let mut expected = session_meta("018f0d1c-5b2a-7000-8000-000000000000");
        expected.modified = Some(UNIX_EPOCH + Duration::from_secs(20));
        let sorted = sort_sessions_for_picker(vec![first, expected.clone()]);
        assert_eq!(sorted[0].id, expected.id);
    }

    #[test]
    fn test_find_matching_session_filters_agent_and_picks_most_recent() {
        let mut older = session_meta("018f0d1c-5b2a-7000-8000-000000000000");
        older.agent_name = Some("smith".to_string());
        older.modified = Some(UNIX_EPOCH + Duration::from_secs(1));
        let mut newer = older.clone();
        newer.id = "018f0d1c-5b2b-7000-8000-000000000000".to_string();
        newer.modified = Some(UNIX_EPOCH + Duration::from_secs(2));
        let mut other_agent = newer.clone();
        other_agent.id = "newest-other-agent".to_string();
        other_agent.agent_name = Some("neo".to_string());
        other_agent.modified = Some(UNIX_EPOCH + Duration::from_secs(3));
        assert_eq!(
            find_matching_session(&[older, newer.clone(), other_agent], "smith").as_deref(),
            Some(newer.id.as_str())
        );
    }

    #[test]
    fn ranks_repository_branch_repository_branch_then_recency() {
        let query = PickerQueryContext {
            observation: context(Some("github.com/acme/repo"), Some("main"), "/query", 0),
            mode: PickerMatchMode::Remote,
        };
        let mut exact = session_meta("exact");
        exact.contexts.push(context(
            Some("github.com/acme/repo"),
            Some("main"),
            "/remote",
            10,
        ));
        let mut repo = session_meta("repo");
        repo.contexts.push(context(
            Some("github.com/acme/repo"),
            Some("other"),
            "/query",
            0,
        ));
        let mut branch = session_meta("branch");
        branch.contexts.push(context(
            Some("github.com/elsewhere/repo"),
            Some("main"),
            "/elsewhere",
            0,
        ));
        let none = session_meta("none");
        let sorted = sort_sessions_for_picker_with_context(vec![none, branch, repo, exact], &query);
        assert_eq!(
            sorted
                .iter()
                .map(|session| session.id.as_str())
                .collect::<Vec<_>>(),
            vec!["exact", "repo", "branch", "none"]
        );
    }

    #[test]
    fn local_mode_matches_cwd_while_remote_mode_ignores_it() {
        let observation = context(None, None, "/query", 0);
        let mut cwd = session_meta("cwd");
        cwd.contexts.push(context(None, None, "/query", 0));
        let other = session_meta("other");
        let local = PickerQueryContext {
            observation: observation.clone(),
            mode: PickerMatchMode::Local,
        };
        assert_eq!(
            sort_sessions_for_picker_with_context(vec![other.clone(), cwd.clone()], &local)[0].id,
            "cwd"
        );
        let remote = PickerQueryContext {
            observation,
            mode: PickerMatchMode::Remote,
        };
        let sorted = sort_sessions_for_picker_with_context(vec![other, cwd], &remote);
        assert!(sorted
            .iter()
            .all(|session| session_match_tier(session, &remote) == 3));
    }

    #[test]
    fn uses_best_of_multiple_contexts_and_recency_fallback() {
        let query = PickerQueryContext {
            observation: context(Some("github.com/acme/repo"), Some("main"), "/query", 0),
            mode: PickerMatchMode::Remote,
        };
        let mut multiple = session_meta("multiple");
        multiple.modified = Some(UNIX_EPOCH + Duration::from_secs(1));
        multiple.contexts = vec![
            context(Some("github.com/elsewhere/old"), Some("old"), "/old", 0),
            context(Some("github.com/acme/repo"), Some("main"), "/match", 10),
        ];
        let mut newer_no_context = session_meta("newer-no-context");
        newer_no_context.modified = Some(UNIX_EPOCH + Duration::from_secs(3));
        let mut older_no_context = session_meta("older-no-context");
        older_no_context.modified = Some(UNIX_EPOCH + Duration::from_secs(2));

        let sorted = sort_sessions_for_picker_with_context(
            vec![older_no_context, multiple, newer_no_context],
            &query,
        );
        assert_eq!(
            sorted
                .iter()
                .map(|session| session.id.as_str())
                .collect::<Vec<_>>(),
            vec!["multiple", "newer-no-context", "older-no-context"]
        );
        assert_eq!(
            sorted[0].contexts[0].primary_repository(),
            Some("github.com/acme/repo")
        );
    }

    fn session_with(context: ExecutionContextObservation) -> SessionMeta {
        let mut session = session_meta("session");
        session.contexts.push(context);
        session
    }

    fn query_context(
        repo: Option<&str>,
        branch: Option<&str>,
        cwd: &str,
        mode: PickerMatchMode,
    ) -> PickerQueryContext {
        PickerQueryContext {
            observation: context(repo, branch, cwd, 0),
            mode,
        }
    }

    #[test]
    fn matches_context_for_same_folder_in_local_mode() {
        let query = query_context(None, None, "/work/harnx", PickerMatchMode::Local);
        let session = session_with(context(None, None, "/work/harnx", 5));
        assert!(session_matches_context(&session, &query));
    }

    #[test]
    fn matches_context_for_same_repo_and_branch_in_other_folder() {
        for mode in [PickerMatchMode::Local, PickerMatchMode::Remote] {
            let query = query_context(Some("github.com/acme/repo"), Some("feat-x"), "/here", mode);
            let session = session_with(context(
                Some("github.com/acme/repo"),
                Some("feat-x"),
                "/elsewhere",
                5,
            ));
            assert!(session_matches_context(&session, &query), "{mode:?}");
        }
    }

    #[test]
    fn does_not_match_context_for_repo_only() {
        let query = query_context(
            Some("github.com/acme/repo"),
            Some("feat-x"),
            "/here",
            PickerMatchMode::Local,
        );
        let session = session_with(context(
            Some("github.com/acme/repo"),
            Some("main"),
            "/elsewhere",
            5,
        ));
        assert_eq!(session_match_tier(&session, &query), 1);
        assert!(!session_matches_context(&session, &query));
    }

    #[test]
    fn does_not_match_context_for_branch_only() {
        let query = query_context(
            Some("github.com/acme/repo"),
            Some("main"),
            "/here",
            PickerMatchMode::Local,
        );
        let session = session_with(context(
            Some("github.com/elsewhere/other"),
            Some("main"),
            "/elsewhere",
            5,
        ));
        assert_eq!(session_match_tier(&session, &query), 2);
        assert!(!session_matches_context(&session, &query));
    }

    #[test]
    fn remote_mode_does_not_match_same_folder_with_other_repo_and_branch() {
        let query = query_context(
            Some("github.com/acme/repo"),
            Some("feat-x"),
            "/work/harnx",
            PickerMatchMode::Remote,
        );
        let session = session_with(context(
            Some("github.com/elsewhere/other"),
            Some("other"),
            "/work/harnx",
            5,
        ));
        assert!(!session_matches_context(&session, &query));
        // The same folder does match locally, so the mode is what excludes it.
        let local = PickerQueryContext {
            mode: PickerMatchMode::Local,
            ..query
        };
        assert!(session_matches_context(&session, &local));
    }

    #[test]
    fn does_not_match_context_without_recorded_contexts() {
        let query = query_context(
            Some("github.com/acme/repo"),
            Some("main"),
            "/here",
            PickerMatchMode::Local,
        );
        assert!(!session_matches_context(&session_meta("bare"), &query));
    }

    #[test]
    fn picker_label_never_includes_paths_and_marks_multiple_repositories() {
        let mut session = session_meta("session");
        session.title = Some("Fix tests".to_string());
        session.contexts = vec![
            context(None, None, "/secret/non-repository", 0),
            context(Some("github.com/acme/one"), Some("main"), "/secret/one", 1),
            context(
                Some("github.com/acme/two"),
                Some("feature"),
                "/secret/two",
                2,
            ),
        ];
        let label = session.picker_label();
        assert!(label.contains("github.com/acme/one @ main"));
        assert!(label.contains("+1 repos"));
        assert!(!label.contains("/secret"));
    }

    #[test]
    fn branch_only_picker_context_counts_all_distinct_repositories() {
        let mut session = session_meta("session");
        session.contexts = vec![
            context(None, Some("topic"), "/here", 0),
            context(Some("github.com/acme/one"), Some("main"), "/one", 1),
            context(Some("github.com/acme/one"), Some("dev"), "/one", 2),
        ];
        assert_eq!(
            session.picker_context_label().as_deref(),
            Some("branch topic  +1 repos")
        );
    }

    #[test]
    fn context_match_sorts_above_unread_without_match() {
        // Setup: query context looking for github.com/acme/repo @ main
        let query = PickerQueryContext {
            observation: context(Some("github.com/acme/repo"), Some("main"), "/query", 0),
            mode: PickerMatchMode::Remote,
        };

        // Unread session with NO matching context (tier 3)
        let mut unread_no_context = session_meta("unread-no-context");
        unread_no_context.unread = true;

        // Read session with EXACT matching context (tier 0)
        let mut read_exact_context = session_meta("read-exact-context");
        read_exact_context.unread = false;
        read_exact_context.contexts.push(context(
            Some("github.com/acme/repo"),
            Some("main"),
            "/matching",
            0,
        ));

        // Context-first: read_exact_context should come first despite unread status.
        let sorted = sort_sessions_for_picker_with_context(
            vec![read_exact_context, unread_no_context.clone()],
            &query,
        );
        assert_eq!(
            sorted[0].id, "read-exact-context",
            "matching context should sort above unrelated unread session"
        );
        assert_eq!(sorted[1].id, "unread-no-context");
    }

    #[test]
    fn unread_breaks_ties_within_same_context_tier() {
        let query = PickerQueryContext {
            observation: context(Some("github.com/acme/repo"), Some("main"), "/query", 0),
            mode: PickerMatchMode::Remote,
        };

        // Two sessions in the SAME tier (both exact match, tier 0). The read one
        // is newer, so only the unread tiebreaker can lift the older unread above it.
        let mut read_newer = session_meta("read-newer");
        read_newer.unread = false;
        read_newer.modified = Some(UNIX_EPOCH + Duration::from_secs(2));
        read_newer.contexts.push(context(
            Some("github.com/acme/repo"),
            Some("main"),
            "/match",
            0,
        ));

        let mut unread_older = session_meta("unread-older");
        unread_older.unread = true;
        unread_older.modified = Some(UNIX_EPOCH + Duration::from_secs(1));
        unread_older.contexts.push(context(
            Some("github.com/acme/repo"),
            Some("main"),
            "/match",
            0,
        ));

        let sorted =
            sort_sessions_for_picker_with_context(vec![read_newer, unread_older.clone()], &query);
        assert_eq!(
            sorted[0].id, "unread-older",
            "within the same context tier, unread should sort above read"
        );
        assert_eq!(sorted[1].id, "read-newer");
    }

    #[test]
    fn unread_sessions_sort_by_tier_then_recency_within_unread_group() {
        let query = PickerQueryContext {
            observation: context(Some("github.com/acme/repo"), Some("main"), "/query", 0),
            mode: PickerMatchMode::Remote,
        };

        // Older unread with matching context (tier 0)
        let mut unread_matching = session_meta("unread-matching");
        unread_matching.unread = true;
        unread_matching.modified = Some(UNIX_EPOCH + Duration::from_secs(1));
        unread_matching.contexts.push(context(
            Some("github.com/acme/repo"),
            Some("main"),
            "/match",
            0,
        ));

        // Newer unread with no context (tier 3)
        let mut unread_no_context = session_meta("unread-no-context");
        unread_no_context.unread = true;
        unread_no_context.modified = Some(UNIX_EPOCH + Duration::from_secs(2));

        // Unread with tier 0 should still come before unread with tier 3
        let sorted = sort_sessions_for_picker_with_context(
            vec![unread_no_context, unread_matching.clone()],
            &query,
        );
        assert_eq!(
            sorted[0].id, "unread-matching",
            "unread with matching context should come before unread without context"
        );
    }

    #[test]
    fn matching_sessions_newest_first_keeps_only_matches_by_recency() {
        let query = query_context(
            Some("github.com/acme/repo"),
            Some("feat"),
            "/work/repo",
            PickerMatchMode::Local,
        );
        let here = context(Some("github.com/acme/repo"), Some("feat"), "/work/repo", 10);
        let elsewhere = context(Some("github.com/acme/repo"), Some("main"), "/other", 5);
        let mut old_match = session_with(here.clone());
        old_match.id = "old".into();
        old_match.modified = Some(UNIX_EPOCH + Duration::from_secs(1));
        let mut new_match = session_with(elsewhere.clone());
        new_match.contexts.push(here.clone());
        new_match.id = "new".into();
        new_match.modified = Some(UNIX_EPOCH + Duration::from_secs(3));
        let mut repo_only = session_with(elsewhere);
        repo_only.id = "repo-only".into();
        repo_only.modified = Some(UNIX_EPOCH + Duration::from_secs(9));

        let kept = matching_sessions_newest_first(vec![old_match, repo_only, new_match], &query);

        let ids: Vec<&str> = kept.iter().map(|session| session.id.as_str()).collect();
        assert_eq!(ids, ["new", "old"]);
        // The matching context is moved first so the row label shows it.
        assert_eq!(kept[0].contexts[0].working_directory, "/work/repo");
    }

    #[test]
    fn picker_label_includes_unread_marker_when_unread() {
        assert_picker_marker(true, "● ", "unread session label should start with marker");
    }

    #[test]
    fn picker_label_no_marker_when_read() {
        assert_picker_marker(
            false,
            "test-session",
            "read session label should not have marker",
        );
    }

    /// Parameterized helper for picker label marker tests.
    fn assert_picker_marker(unread: bool, prefix: &str, reason: &str) {
        let mut session = session_meta("test-session");
        session.title = Some("My Session".to_string());
        session.unread = unread;

        let label = session.picker_label();
        assert!(label.starts_with(prefix), "{}: got: {label}", reason);
    }
}
