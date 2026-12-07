//! "Resume session:" suggestions above the agent picker.
//!
//! When the agent picker opens, a background load lists sessions once per
//! cluster that holds sessions of the picker's agents, keeps the ones that
//! match the current folder or repo+branch, and publishes each cluster's
//! candidates as its own `AgentPickerResumeLoaded` event. Candidates are
//! joined to picker entries by `(cluster, stored agent name)` through
//! [`Config::agent_route`], the same routing `use_agent_by_name` activates,
//! so a suggestion always resumes on the agent entry it was listed for.

use crate::render::{picker_item_lines, ListModalItem};
use crate::types::{AgentPickerItem, ModalState, Tui, TuiEvent};
use harnx_runtime::config::{
    matching_sessions_newest_first, session_recency_key, Config, PickerMatchMode,
    PickerQueryContext, SessionMeta,
};
use harnx_runtime::utils::AbortSignal;
use std::collections::hash_map::{Entry, HashMap};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, OnceCell};

/// Most suggestions the resume section shows.
pub(crate) const RESUME_LIMIT: usize = 5;

/// Longest one cluster's listing may take, including the wait for a
/// managed-local broker to become ready, which the shared listing call does
/// not bound (its own 10 s timeout starts only after readiness). A cluster
/// that runs over contributes no suggestions, like a failed one.
const CLUSTER_LIST_TIMEOUT: Duration = Duration::from_secs(20);

/// The agent picker's in-flight resume load.
#[derive(Default)]
pub(crate) struct ResumeLoad {
    /// Cancelled when the agent picker closes, a new load supersedes this
    /// one, or the TUI exits.
    abort: Option<AbortSignal>,
    /// Fence bumped on each load and on cancellation, so results of an
    /// earlier picker are ignored.
    pub(crate) seq: u64,
    /// Cluster tasks, aborted along with `abort` so none outlives the
    /// picker or the TUI.
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

/// One suggested session, tied to the picker entry that activates it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ResumeCandidate {
    /// Picker display name; accepting the row activates it with
    /// `use_agent_by_name`, exactly like picking the agent row.
    pub display: String,
    /// Cluster whose session store listed the session.
    pub cluster: String,
    /// Agent name the session is stored under.
    pub agent: String,
    pub session: SessionMeta,
}

impl ResumeCandidate {
    /// Selection identity: session ids are only unique per agent and
    /// cluster, so all three identify the row.
    // qual:allow(dry, boilerplate) reason: "the identity is owned and compared after the candidate list is replaced, so it needs its own copies"
    pub(crate) fn item(&self) -> AgentPickerItem {
        AgentPickerItem::Resume {
            cluster: self.cluster.clone(),
            agent: self.agent.clone(),
            session_id: self.session.id.clone(),
        }
    }

    /// Whether this candidate is the row `item` identifies, without
    /// building an owned identity.
    pub(crate) fn is(&self, item: &AgentPickerItem) -> bool {
        matches!(item, AgentPickerItem::Resume { cluster, agent, session_id }
            if *cluster == self.cluster && *agent == self.agent && *session_id == self.session.id)
    }

    /// Item lines: every candidate matches, so its heading always carries
    /// the match marker, then the picker agent it resumes on, the id and
    /// the title. The repo/branch line follows when the session has one.
    pub(crate) fn label(&self) -> ListModalItem {
        picker_item_lines(
            &self.session.picker_label_with_prefix(Some(&self.display)),
            true,
        )
    }
}

/// A picker agent whose sessions live on a given cluster.
#[derive(Clone, Debug)]
struct RoutedAgent {
    display: String,
    agent: String,
    /// Match mode the session picker would use after activating this agent.
    mode: PickerMatchMode,
}

/// The picker agents whose sessions one cluster listing covers.
#[derive(Clone, Debug)]
pub(crate) struct ClusterAgents {
    pub cluster: String,
    agents: Vec<RoutedAgent>,
}

/// Group picker agents by the cluster `use_agent_by_name` would route them
/// to, in picker order. When two entries share a route, the first one owns
/// its sessions.
pub(crate) fn agents_by_cluster(cfg: &Config, agents: &[String]) -> Vec<ClusterAgents> {
    let mut clusters: Vec<ClusterAgents> = Vec::new();
    for display in agents {
        let route = cfg.agent_route(display);
        let routed = RoutedAgent {
            display: display.clone(),
            agent: route.agent,
            mode: if route.remote {
                PickerMatchMode::Remote
            } else {
                PickerMatchMode::Local
            },
        };
        match clusters.iter_mut().find(|c| c.cluster == route.cluster) {
            Some(cluster) if cluster.agents.iter().any(|a| a.agent == routed.agent) => {}
            Some(cluster) => cluster.agents.push(routed),
            None => clusters.push(ClusterAgents {
                cluster: route.cluster,
                agents: vec![routed],
            }),
        }
    }
    clusters
}

/// Current-context observations for one load, made at most once per mode
/// and shared by every cluster task of that load.
pub(crate) struct LoadContexts {
    local: OnceCell<PickerQueryContext>,
    remote: OnceCell<PickerQueryContext>,
    #[cfg(test)]
    observe_override: Option<TestResumeContextFn>,
}

impl LoadContexts {
    fn new(#[cfg(test)] observe_override: Option<TestResumeContextFn>) -> Self {
        Self {
            local: OnceCell::new(),
            remote: OnceCell::new(),
            #[cfg(test)]
            observe_override,
        }
    }

    async fn get(&self, mode: PickerMatchMode) -> &PickerQueryContext {
        let cell = match mode {
            PickerMatchMode::Local => &self.local,
            PickerMatchMode::Remote => &self.remote,
        };
        cell.get_or_init(|| async move {
            #[cfg(test)]
            if let Some(observe) = &self.observe_override {
                return observe(mode);
            }
            PickerQueryContext::observe_current(mode).await
        })
        .await
    }
}

/// Keep `sessions` (one cluster's listing) that belong to one of the
/// cluster's picker agents and match the context of that agent's mode;
/// newest first, at most [`RESUME_LIMIT`].
pub(crate) async fn cluster_candidates(
    cluster: &ClusterAgents,
    sessions: Vec<SessionMeta>,
    contexts: &LoadContexts,
) -> Vec<ResumeCandidate> {
    let mut candidates = Vec::new();
    for mode in [PickerMatchMode::Local, PickerMatchMode::Remote] {
        let owners: Vec<&RoutedAgent> = cluster.agents.iter().filter(|a| a.mode == mode).collect();
        let owned: Vec<SessionMeta> = sessions
            .iter()
            .filter(|session| {
                owners
                    .iter()
                    .any(|owner| session.agent_name.as_deref() == Some(owner.agent.as_str()))
            })
            .cloned()
            .collect();
        if owned.is_empty() {
            continue;
        }
        let context = contexts.get(mode).await;
        for session in matching_sessions_newest_first(owned, context) {
            let Some(owner) = owners
                .iter()
                .find(|owner| session.agent_name.as_deref() == Some(owner.agent.as_str()))
            else {
                continue;
            };
            candidates.push(ResumeCandidate {
                display: owner.display.clone(),
                cluster: cluster.cluster.clone(),
                agent: owner.agent.clone(),
                session,
            });
        }
    }
    merge_candidates(Vec::new(), candidates, None)
}

/// Merge `incoming` into `existing`: one row per identity, newest first,
/// at most [`RESUME_LIMIT`]. A `keep` row that would fall past the cap stays,
/// and the oldest other row goes instead, so the highlighted row never
/// disappears under the cursor.
pub(crate) fn merge_candidates(
    existing: Vec<ResumeCandidate>,
    incoming: Vec<ResumeCandidate>,
    keep: Option<&AgentPickerItem>,
) -> Vec<ResumeCandidate> {
    let capacity = existing.len() + incoming.len();
    let mut merged: Vec<ResumeCandidate> = Vec::with_capacity(capacity);
    // Row index by identity: a later candidate replaces the earlier row in
    // place, so ties keep their first-seen order through the stable sort.
    let mut index: HashMap<AgentPickerItem, usize> = HashMap::with_capacity(capacity);
    for candidate in existing.into_iter().chain(incoming) {
        match index.entry(candidate.item()) {
            Entry::Occupied(row) => merged[*row.get()] = candidate,
            Entry::Vacant(row) => {
                row.insert(merged.len());
                merged.push(candidate);
            }
        }
    }
    merged.sort_by_key(|candidate| session_recency_key(&candidate.session));
    if merged.len() > RESUME_LIMIT {
        let kept_past_cap = keep
            .and_then(|keep| merged.iter().position(|c| c.is(keep)))
            .filter(|&at| at >= RESUME_LIMIT);
        match kept_past_cap {
            Some(at) => {
                let row = merged.swap_remove(at);
                merged.truncate(RESUME_LIMIT - 1);
                merged.push(row);
            }
            None => merged.truncate(RESUME_LIMIT),
        }
    }
    merged
}

/// Test seam: lists one cluster's sessions in place of
/// `list_remote_sessions_with_abort`, so tests can gate or fail clusters.
#[cfg(test)]
pub(crate) type TestResumeListFn = Arc<
    dyn Fn(
            String,
            AbortSignal,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = anyhow::Result<Vec<SessionMeta>>> + Send>,
        > + Send
        + Sync,
>;

/// Test seam: the current context for a match mode, in place of running git.
#[cfg(test)]
pub(crate) type TestResumeContextFn =
    Arc<dyn Fn(PickerMatchMode) -> PickerQueryContext + Send + Sync>;

/// Test replacement for the resume load. Without one, tests never list
/// sessions for the agent picker (no broker is started behind their back).
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct TestResumeLoader {
    pub list: TestResumeListFn,
    pub context: TestResumeContextFn,
    /// Replaces [`CLUSTER_LIST_TIMEOUT`] when set.
    pub timeout: Option<Duration>,
}

/// What one cluster task needs; cloned per cluster.
struct ClusterTask {
    seq: u64,
    abort: AbortSignal,
    config: Arc<Config>,
    contexts: Arc<LoadContexts>,
    event_tx: mpsc::UnboundedSender<TuiEvent>,
    timeout: Duration,
    #[cfg(test)]
    list_override: Option<TestResumeListFn>,
}

impl ClusterTask {
    async fn list(&self, cluster: &str) -> anyhow::Result<Vec<SessionMeta>> {
        #[cfg(test)]
        if let Some(list) = &self.list_override {
            return list(cluster.to_string(), self.abort.clone()).await;
        }
        self.config
            .list_remote_sessions_with_abort(cluster, Some(&self.abort))
            .await
    }

    /// List one cluster and publish its candidates. A failed or timed-out
    /// listing publishes nothing: other clusters' suggestions still show,
    /// and the picker never grows an error row for this optional section.
    async fn run(self, cluster: ClusterAgents) {
        let listed = tokio::select! {
            biased;
            _ = harnx_core::abort::wait_abort_signal(&self.abort) => return,
            listed = tokio::time::timeout(self.timeout, self.list(&cluster.cluster)) => {
                listed.unwrap_or_else(|_| {
                    Err(anyhow::anyhow!("timed out after {:?}", self.timeout))
                })
            }
        };
        let sessions = match listed {
            Ok(sessions) => sessions,
            Err(error) => {
                log::warn!(
                    "Resume suggestions: listing sessions for cluster '{}' failed: {error:#}",
                    cluster.cluster
                );
                return;
            }
        };
        let candidates = cluster_candidates(&cluster, sessions, &self.contexts).await;
        if self.abort.aborted_ctrlc() || candidates.is_empty() {
            return;
        }
        let _ = self.event_tx.send(TuiEvent::AgentPickerResumeLoaded {
            seq: self.seq,
            candidates,
        });
    }
}

impl Tui {
    /// Start loading resume suggestions for the open agent picker. Each
    /// cluster lists concurrently and lands as its own event; a newer load
    /// or closing the picker cancels it (including a managed-local wait).
    // qual:allow(iosp) — the picker check and test seam gate the spawn loop; splitting would only move the early returns.
    pub(crate) fn spawn_resume_load(&mut self) {
        let (seq, abort) = crate::history_work::supersede_abort_slot(
            &mut self.resume_load.abort,
            &mut self.resume_load.seq,
        );
        self.abort_resume_tasks();
        let Some(ModalState::AgentPicker { agents, .. }) = self.app.modal.as_ref() else {
            self.retire_resume_load();
            return;
        };
        #[cfg(test)]
        let Some(loader) = self.resume_load_override.clone() else {
            return;
        };
        #[cfg(test)]
        let timeout = loader.timeout.unwrap_or(CLUSTER_LIST_TIMEOUT);
        #[cfg(not(test))]
        let timeout = CLUSTER_LIST_TIMEOUT;
        let config = Arc::new(self.config.read().clone());
        let clusters = agents_by_cluster(&config, agents);
        let contexts = Arc::new(LoadContexts::new(
            #[cfg(test)]
            Some(loader.context.clone()),
        ));
        for cluster in clusters {
            let task = ClusterTask {
                seq,
                abort: abort.clone(),
                config: config.clone(),
                contexts: contexts.clone(),
                event_tx: self.event_tx.clone(),
                timeout,
                #[cfg(test)]
                list_override: Some(loader.list.clone()),
            };
            self.resume_load.tasks.push(tokio::spawn(task.run(cluster)));
        }
    }

    /// Cancel the in-flight resume load; queued results become stale.
    /// Runs when the picker closes and on every TUI exit path.
    pub(crate) fn retire_resume_load(&mut self) {
        crate::history_work::retire_abort_slot(
            &mut self.resume_load.abort,
            &mut self.resume_load.seq,
        );
        self.abort_resume_tasks();
    }

    fn abort_resume_tasks(&mut self) {
        for task in self.resume_load.tasks.drain(..) {
            task.abort();
        }
    }

    /// Wait until every cluster task of the current load has ended, so a
    /// test can assert on a finished load without guessing at timing.
    #[cfg(test)]
    pub(crate) async fn join_resume_load_for_test(&mut self) {
        for task in std::mem::take(&mut self.resume_load.tasks) {
            let _ = task.await;
        }
    }

    /// Merge one cluster's candidates into the still-open agent picker of
    /// the same load. The first suggestions to arrive before the user moves
    /// or types select the newest one; from then on the highlighted row
    /// keeps its identity, so a later, newer suggestion never takes over
    /// the row Enter would activate.
    pub(crate) fn apply_resume_candidates(&mut self, seq: u64, candidates: Vec<ResumeCandidate>) {
        if seq != self.resume_load.seq {
            return;
        }
        let Some(ModalState::AgentPicker {
            agents,
            selected,
            query,
            resume,
        }) = self.app.modal.as_mut()
        else {
            return;
        };
        let before = ModalState::agent_picker_item(agents, resume, query, *selected);
        let keep = before
            .as_ref()
            .filter(|item| matches!(item, AgentPickerItem::Resume { .. }));
        resume.candidates =
            merge_candidates(std::mem::take(&mut resume.candidates), candidates, keep);
        if !resume.touched && query.is_empty() && keep.is_none() {
            *selected = 0;
        } else if let Some(index) =
            before.and_then(|item| ModalState::agent_picker_index(agents, resume, query, &item))
        {
            *selected = index;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harnx_core::execution_context::{
        ExecutionContextObservation, GitRemoteObservation, GitRepositoryObservation,
        EXECUTION_CONTEXT_VERSION,
    };
    use harnx_runtime::config::NatsRouting;

    fn observation(repo: &str, branch: &str, cwd: &str) -> ExecutionContextObservation {
        ExecutionContextObservation {
            version: EXECUTION_CONTEXT_VERSION,
            observed_at: "2026-01-01T00:00:00Z".parse().unwrap(),
            workspace_root: cwd.to_string(),
            working_directory: cwd.to_string(),
            repository: Some(GitRepositoryObservation {
                worktree_root: cwd.to_string(),
                branch: Some(branch.to_string()),
                remotes: vec![GitRemoteObservation {
                    name: "origin".to_string(),
                    repository: repo.to_string(),
                    primary: true,
                }],
            }),
            provenance: None,
        }
    }

    fn here() -> ExecutionContextObservation {
        observation("github.com/acme/harnx", "feat-x", "/work/harnx")
    }

    fn session(
        id: &str,
        agent: &str,
        secs: u64,
        context: ExecutionContextObservation,
    ) -> SessionMeta {
        SessionMeta {
            id: id.to_string(),
            session_id: Some(id.to_string()),
            agent_name: Some(agent.to_string()),
            title: None,
            user_id: None,
            modified: Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)),
            contexts: vec![context],
            unread: false,
        }
    }

    fn candidate(cluster: &str, agent: &str, id: &str, secs: u64) -> ResumeCandidate {
        ResumeCandidate {
            display: agent.to_string(),
            cluster: cluster.to_string(),
            agent: agent.to_string(),
            session: session(id, agent, secs, here()),
        }
    }

    fn ids(candidates: &[ResumeCandidate]) -> Vec<&str> {
        candidates.iter().map(|c| c.session.id.as_str()).collect()
    }

    /// Config with clusters `shared` (coder, reviewer) and `other` (coder).
    fn routed_config(routing: NatsRouting) -> (tempfile::TempDir, Config) {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("shared.yaml"),
            "url: nats://127.0.0.1:4222\nagents:\n  - name: coder\n    role: assistant\n  - name: reviewer\n    role: assistant\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("other.yaml"),
            "url: nats://127.0.0.1:4223\nagents:\n  - name: coder\n    role: assistant\n",
        )
        .unwrap();
        let config = Config {
            nats_routing: routing,
            nats_servers: Config::load_nats_servers_from_dir(tmp.path()).unwrap(),
            ..Config::default()
        };
        (tmp, config)
    }

    type AgentSummary = (String, String, PickerMatchMode);

    fn summary(clusters: &[ClusterAgents]) -> Vec<(String, Vec<AgentSummary>)> {
        clusters
            .iter()
            .map(|cluster| {
                let agents = cluster
                    .agents
                    .iter()
                    .map(|a| (a.display.clone(), a.agent.clone(), a.mode))
                    .collect();
                (cluster.cluster.clone(), agents)
            })
            .collect()
    }

    #[test]
    fn agents_by_cluster_follows_activation_routes() {
        let (_tmp, config) = routed_config(NatsRouting::Cluster("shared".into()));
        let agents = ["coder", "reviewer", "coder@other"].map(String::from);
        let remote = PickerMatchMode::Remote;
        assert_eq!(
            summary(&agents_by_cluster(&config, &agents)),
            vec![
                (
                    "shared".to_string(),
                    vec![
                        ("coder".into(), "coder".into(), remote),
                        ("reviewer".into(), "reviewer".into(), remote),
                    ]
                ),
                (
                    "other".to_string(),
                    vec![("coder@other".into(), "coder".into(), remote)]
                ),
            ]
        );

        // Default routing: bare names are local agents, matched in Local mode.
        let (_tmp, config) = routed_config(NatsRouting::Default);
        let agents = ["apollo", "coder@shared"].map(String::from);
        let clusters = summary(&agents_by_cluster(&config, &agents));
        assert_eq!(clusters.len(), 2, "{clusters:?}");
        assert_eq!(
            clusters[0].1,
            vec![("apollo".into(), "apollo".into(), PickerMatchMode::Local)]
        );
        assert_eq!(clusters[1].0, "shared");
        assert_eq!(
            clusters[1].1,
            vec![("coder@shared".into(), "coder".into(), remote)]
        );
    }

    #[tokio::test]
    async fn cluster_candidates_keep_picker_agents_matching_newest_five() {
        let (_tmp, config) = routed_config(NatsRouting::Cluster("shared".into()));
        let clusters = agents_by_cluster(&config, &["coder".to_string()]);
        let mut sessions: Vec<SessionMeta> = (1..=7)
            .map(|n| session(&format!("c{n}"), "coder", n * 10, here()))
            .collect();
        // Newest of all, but its agent isn't in the picker.
        sessions.push(session("stranger", "reviewer", 500, here()));
        // Newest coder session, but recorded on another branch.
        sessions.push(session(
            "elsewhere",
            "coder",
            400,
            observation("github.com/acme/harnx", "main", "/work/main"),
        ));
        let contexts = LoadContexts::new(Some(Arc::new(|mode| PickerQueryContext {
            observation: here(),
            mode,
        })));
        let candidates = cluster_candidates(&clusters[0], sessions, &contexts).await;
        assert_eq!(ids(&candidates), vec!["c7", "c6", "c5", "c4", "c3"]);
        assert!(candidates
            .iter()
            .all(|c| c.cluster == "shared" && c.display == "coder"));
    }

    #[test]
    fn merge_candidates_dedupes_sorts_and_caps() {
        let existing = vec![
            candidate("a", "coder", "s1", 10),
            candidate("a", "coder", "s2", 20),
        ];
        let incoming = vec![
            // Same identity as existing s1, now newer: replaces it.
            candidate("a", "coder", "s1", 70),
            // Same session id on another cluster: a separate row.
            candidate("b", "coder", "s1", 30),
            candidate("a", "coder", "s3", 40),
            candidate("a", "coder", "s4", 50),
            candidate("a", "coder", "s5", 60),
        ];
        let merged = merge_candidates(existing, incoming, None);
        assert_eq!(ids(&merged), vec!["s1", "s5", "s4", "s3", "s1"]);
        assert_eq!(merged[0].cluster, "a");
        assert_eq!(merged[4].cluster, "b");
    }

    #[test]
    fn merge_candidates_keeps_selected_row_past_the_cap() {
        let selected = candidate("a", "coder", "old", 1);
        let keep = selected.item();
        let incoming: Vec<_> = (1..=5)
            .map(|n| candidate("b", "coder", &format!("new{n}"), 100 + n))
            .collect();
        let merged = merge_candidates(vec![selected], incoming, Some(&keep));
        assert_eq!(ids(&merged), vec!["new5", "new4", "new3", "new2", "old"]);
    }
}
