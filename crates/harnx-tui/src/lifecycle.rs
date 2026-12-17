use crate::agent_event_sink::install_tui_agent_event_sink;
use crate::event_source::{CrosstermEventSource, EventSource};
use crate::terminal::{cleanup_terminal_state, reenter_terminal_modes, PanicTerminalHookGuard};
use crate::tool_confirmation::ToolConfirmationReply;
use crate::types::Tui;
use crate::types::{
    App, InteractionFocus, ModalState, PendingMessage, ToolConfirmationEvent, TranscriptItem,
    TuiEvent, SPINNER_FRAMES, TICK_RATE,
};
use anyhow::Result;
#[cfg(test)]
use crossterm::event::KeyEvent;
use crossterm::event::{Event, KeyEventKind};
use crossterm::terminal::enable_raw_mode;
use crossterm::ExecutableCommand;
use harnx_core::message::Message;
use harnx_render::pretty_error_string;
use harnx_runtime::config::{
    list_assistant_agents_for_display, sort_sessions_for_picker_with_context, PickerMatchMode,
    PickerQueryContext,
};
use harnx_runtime::config::{GlobalConfig, SessionMeta};
use harnx_runtime::tool::ToolDeclaration;
use harnx_runtime::utils::create_abort_signal;
use log::warn;
use ratatui::Terminal;
#[cfg(test)]
use ratatui_textarea::Input as TextInput;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;

pub(crate) struct NewSessionSelection {
    pub sessions: Vec<SessionMeta>,
    pub selected: usize,
    pub origin_agent: Option<String>,
    pub origin_session: Option<String>,
    pub match_context: Option<Arc<PickerQueryContext>>,
}

impl NewSessionSelection {
    /// Reopen the session picker this selection came from, showing `error`.
    pub(crate) fn into_picker(self, error: Option<String>) -> ModalState {
        ModalState::SessionPicker {
            sessions: self.sessions,
            selected: self.selected,
            origin_agent: self.origin_agent,
            origin_session: self.origin_session,
            error,
            match_context: self.match_context,
        }
    }
}

/// One session-picker listing: the sorted sessions, a listing error, and the
/// execution context the sort was computed against. Rendering highlights
/// matching rows from `match_context` instead of re-observing git state.
pub(crate) struct PickerSessions {
    pub sessions: Vec<SessionMeta>,
    pub error: Option<String>,
    /// `None` when the listing failed before any context was observed.
    pub match_context: Option<Arc<PickerQueryContext>>,
}

impl PickerSessions {
    /// Sort `sessions` against `query` and keep `query` for highlighting.
    fn sorted(sessions: Vec<SessionMeta>, query: PickerQueryContext) -> Self {
        Self {
            sessions: sort_sessions_for_picker_with_context(sessions, &query),
            error: None,
            match_context: Some(Arc::new(query)),
        }
    }

    pub(crate) fn failed(error: String) -> Self {
        Self {
            sessions: vec![],
            error: Some(error),
            match_context: None,
        }
    }
}
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Mutex};

/// How often the memory watchdog samples RSS. Cheap; only logs on threshold
/// crossings.
const WATCHDOG_INTERVAL: Duration = Duration::from_secs(1);
/// First RSS threshold (bytes) the watchdog warns at; it then doubles on each
/// crossing. 512 MiB sits above normal sessions so quiet runs log nothing.
const WATCHDOG_RSS_FLOOR: u64 = 512 * 1024 * 1024;
/// Draining at least this many events from `event_rx` in a single tick is
/// treated as a producer flooding the channel and is logged.
const WATCHDOG_EVENT_DRAIN: usize = 2_000;
/// Periodic reconcile interval for session picker list (30 seconds)
const SESSION_LIST_RECONCILE_INTERVAL: Duration = Duration::from_secs(30);

/// Best-effort resident-set size of this process in bytes (Linux only).
/// Returns `None` on other platforms or if `/proc` is unreadable. Used purely
/// by the memory watchdog to localize the #842 OOM: if RSS climbs while the
/// transcript stays small, the leak is outside the transcript.
#[cfg(target_os = "linux")]
fn process_rss_bytes() -> Option<u64> {
    // /proc/self/statm field 2 (0-indexed 1) is resident pages. Page size is
    // assumed 4 KiB — fine for an order-of-magnitude diagnostic.
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let resident_pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    Some(resident_pages.saturating_mul(4096))
}

#[cfg(not(target_os = "linux"))]
fn process_rss_bytes() -> Option<u64> {
    None
}

/// (item count, summed text bytes) for the transcript — a coarse proxy for how
/// much of the process's memory lives in transcript items. Ignores cached
/// renders and tool-call bodies; the text fields dominate.
fn transcript_footprint(items: &[TranscriptItem]) -> (usize, usize) {
    let bytes = items
        .iter()
        .map(|item| match item {
            TranscriptItem::SystemText(s)
            | TranscriptItem::ErrorText(s)
            | TranscriptItem::ThoughtText(s)
            | TranscriptItem::StatusLine(s)
            | TranscriptItem::AttachmentHeader(s)
            | TranscriptItem::AttachmentItem(s)
            | TranscriptItem::AttachmentPreviewLine(s)
            | TranscriptItem::MutationNotice(s) => s.len(),
            TranscriptItem::UserText { text, .. }
            | TranscriptItem::AssistantText { text, .. }
            | TranscriptItem::ToolFailure { text, .. }
            | TranscriptItem::ToolResultMarkdown { text, .. } => text.len(),
            TranscriptItem::RuntimeNote { text, compact, .. } => text.len() + compact.len(),
            TranscriptItem::CompactionMarker {
                text,
                summary_text,
                detail_text,
                ..
            } => text.len() + summary_text.len() + detail_text.len(),
            TranscriptItem::ToolCall { tool_name, .. } => tool_name.len(),
            TranscriptItem::SubAgentSession { key, .. } => key.agent.len() + key.session_id.len(),
            TranscriptItem::MarkdownLink { text, url } => text.len() + url.len(),
            TranscriptItem::Plan(_) | TranscriptItem::SourceHeading(_) => 0,
            TranscriptItem::HandoffSession { agent, session_id } => agent.len() + session_id.len(),
            TranscriptItem::UserSurface { surface_id, .. } => surface_id.len(),
        })
        .sum();
    (items.len(), bytes)
}

// qual:allow(complexity, max_function_lines=64) reason: "the App initializer lists each frontend field, including pending attachment focus"
fn build_initial_app(
    config: &GlobalConfig,
    initial_transcript: Vec<TranscriptItem>,
) -> Result<App> {
    Ok(App {
        transcript: initial_transcript,
        input: Tui::new_input(),
        spinner_index: 0,
        should_quit: false,
        llm_busy: false,
        scroll_state: ratatui_widget_scrolling::ScrollState::new(),
        streaming_open: false,
        streamed_text_idx: None,
        main_streamed_text_idx: None,
        cache_valid_width: None,
        last_ui_output_source: None,
        pending_thought_source: None,
        pending_thought_text: String::new(),
        pending_tool_seq: None,
        pending_message: None,
        completions: vec![],
        completion_index: 0,
        completion_prefix: String::new(),
        completion_suffix: String::new(),
        history: vec![],
        history_index: None,
        history_draft: String::new(),
        history_preview: false,
        attachments: vec![],
        pending_attachment_view: Default::default(),
        attachment_dir: None,
        paste_count: 0,
        last_known_input_width: 1,
        show_sequence_numbers: config.read().show_sequence_numbers,
        show_timestamps: config.read().show_timestamps,
        transcript_focus: None,
        transcript_selection_anchor: None,
        modal: None,
        pending_confirm_reply: None,
        pending_confirm_id: None,
        current_session_unread: false,
        detail_view_scroll: {
            let mut s = ratatui_widget_scrolling::ScrollState::new();
            s.follow = false;
            s
        },
        detail_view_open: false,
        archive_browser: None,
        doc_view: None,
        doc_history: Vec::new(),
        detail_view_text: None,
        detail_view_entry: None,
        detail_view_title: None,
        transcript_browsing: false,
        browsing_view_scroll: {
            let mut s = ratatui_widget_scrolling::ScrollState::new();
            s.follow = false;
            s
        },
        footer_notice: None,
        scroll_to_focused_item: false,
        use_utc_timestamps: false,
        monitored_sessions: HashMap::new(),
        subagent_view_stack: Vec::new(),
        interaction_focus: InteractionFocus::Tray,
    })
}

/// Project a user-role row into transcript items: runtime notes collapse to
/// a compact dim one-liner, ordinary prompts become `UserText` (plus their
/// markdown-link rows).
///
/// Classification prefers the durable message id when the caller has one:
/// runtime notes carry reserved ids (`runtime-note-v1-…`, `timing-v1-…`), so
/// an admitted prompt whose text merely starts with the `[Runtime note] `
/// prefix keeps normal user rendering on history reload. Id-less callers
/// (live `UserEvent::Message` carries only content) fall back to
/// display-only content classification; see `runtime_note::compact_display`
/// for that tradeoff.
///
/// `position` bundles the log seq and timestamp shown in meta suffixes and
/// the detail view.
pub(crate) fn push_user_role_item(
    items: &mut Vec<TranscriptItem>,
    text: String,
    id: Option<&str>,
    position: (Option<usize>, Option<chrono::DateTime<chrono::Utc>>),
) {
    let (seq, timestamp) = position;
    let is_runtime_note = match id {
        Some(id) => harnx_core::runtime_note::is_reserved_message_id(id),
        None => harnx_core::runtime_note::compact_display(&text).is_some(),
    };
    if is_runtime_note {
        // Reserved ids only ever come from harnx's own note append paths, so
        // the text always carries a prefix `compact_display` recognizes; the
        // fallback keeps a degenerate forged row renderable regardless.
        let compact = harnx_core::runtime_note::compact_display(&text)
            .unwrap_or_else(|| text.lines().next().unwrap_or_default().to_string());
        items.push(TranscriptItem::RuntimeNote {
            text,
            compact,
            seq,
            timestamp,
        });
    } else {
        items.push(TranscriptItem::UserText {
            text: text.clone(),
            seq,
            timestamp,
        });
        append_markdown_links(items, &text);
    }
}

/// Project a single durable user-role `Message` into transcript items,
/// compacting runtime notes to a dim one-liner (see `push_user_role_item`).
fn push_user_message(items: &mut Vec<TranscriptItem>, msg: &Message) {
    let text = msg.content.to_transcript_text();
    if !text.is_empty() {
        push_user_role_item(
            items,
            text,
            msg.id.as_deref(),
            (msg.log_seq, msg.log_timestamp),
        );
    }
}

pub(crate) fn append_markdown_links(items: &mut Vec<TranscriptItem>, markdown: &str) {
    for link in crate::markdown_render::extract_markdown_links(markdown) {
        items.push(TranscriptItem::MarkdownLink {
            text: link.text,
            url: link.url,
        });
    }
}

fn append_initial_agent_intro(
    cfg: &harnx_runtime::config::Config,
    entries: &mut Vec<TranscriptItem>,
) {
    if !cfg
        .state()
        .contains(harnx_runtime::config::StateFlags::AGENT)
    {
        return;
    }
    if let Ok(banner) = cfg.agent_banner() {
        if !banner.trim().is_empty() {
            entries.push(TranscriptItem::AssistantText {
                text: banner.clone(),
                seq: None,
                timestamp: None, // Banner has no timestamp
                rendered_cache: None,
            });
            append_markdown_links(entries, &banner);
        }
    }
    if let Some(agent) = &cfg.agent {
        let starters = agent.conversation_staters();
        if !starters.is_empty() {
            let list = starters
                .iter()
                .enumerate()
                .map(|(i, s)| format!("  {}. {s}", i + 1))
                .collect::<Vec<_>>()
                .join("\n");
            entries.push(TranscriptItem::SystemText(format!(
                "Conversation starters:\n{list}\n(type .starter <n> to use)"
            )));
        }
    }
}

impl Tui {
    #[cfg(test)]
    pub(super) async fn queue_pending_message(&mut self, text: String) {
        let pending = PendingMessage {
            text: text.clone(),
            attachments: vec![],
            attachment_dir: None,
            paste_count: self.app.paste_count,
        };
        self.app.pending_message = Some(pending.clone());
        // Also publish to the shared state so the prompt task can consume it.
        *self.shared_pending_message.lock().await = Some(pending);
        // Also set the input text so it remains visible (new behavior)
        self.set_input_text(&text);
        self.refresh_input_chrome();
    }

    #[cfg(test)]
    pub(super) fn apply_draft_edit_for_test(&mut self, key: KeyEvent) {
        if let Some(pending) = self.app.pending_message.take() {
            self.app.attachments = pending.attachments;
            self.app.paste_count = pending.paste_count;
        }
        self.app.input.input(TextInput::from(key));
        self.refresh_input_chrome();
    }

    /// Check whether agents are available to start the TUI.
    /// Returns an error if no agent is configured and no assistant agents are
    /// installed on disk. Extracted so it can be called and tested independently
    /// of the full `init()` path.
    pub(crate) fn check_agents_available(config: &GlobalConfig, agents: &[String]) -> Result<()> {
        if config.read().active_agent_ref().is_none() && agents.is_empty() {
            anyhow::bail!(
                "No agents configured. Create an agent file in the agents/ directory first."
            );
        }
        Ok(())
    }

    pub async fn init(config: &GlobalConfig) -> Result<Self> {
        Self::preflight_agents(config).await?;

        let (event_tx, event_rx) = mpsc::unbounded_channel();
        install_tui_agent_event_sink(event_tx.clone());

        // Build the initial transcript: welcome + banner (if agent)
        let (initial_transcript, initial_history_failed) =
            Self::build_initial_transcript_with_status(config, None).await;
        let code_theme = config.read().render_options()?.theme;

        let mut app = build_initial_app(config, initial_transcript)?;

        // Unit-test configs keep `Default` routing with no broker handoff, so
        // this lookup would start or join the developer's own shared broker.
        if !cfg!(test) {
            // Keep NATS connection/store setup out of the already-large init frame.
            app.current_session_unread = Box::pin(Self::fetch_initial_session_unread(config)).await;
            app.modal = Self::resolve_initial_modal(config).await;
        }

        let mut tui = Self::assemble(config, code_theme, app, event_tx, event_rx);
        if matches!(tui.app.modal, Some(ModalState::AgentPicker { .. })) {
            // Startup shows the agent picker at once; suggestions fill in.
            tui.spawn_resume_load();
        }
        tui.transcript_view_ownership.active_destination = tui.current_history_destination();
        if initial_history_failed {
            tui.history_repair_target = Some(tui.current_history_target());
        } else {
            tui.transcript_view_ownership.active_binding =
                Some(tui.current_transcript_action_target());
        }
        Ok(tui)
    }

    /// Plain field mapping from the pieces `init` built, extracted so the
    /// startup frame stays under the function-size budget. Nothing here
    /// awaits or spawns; `init` owns the setup ordering.
    // qual:allow(complexity, max_function_lines=86) reason: "plain field-mapping struct literal with #[cfg(test)] hooks; construction needs each Tui field initialized together and has no branching"
    fn assemble(
        config: &GlobalConfig,
        code_theme: Option<syntect::highlighting::Theme>,
        app: crate::types::App,
        event_tx: mpsc::UnboundedSender<crate::types::TuiEvent>,
        event_rx: mpsc::UnboundedReceiver<crate::types::TuiEvent>,
    ) -> Self {
        Self {
            config: config.clone(),
            code_theme,
            abort_signal: create_abort_signal(),
            pending_async_context: Arc::new(Mutex::new(None)),
            shared_pending_message: Arc::new(Mutex::new(None)),
            local_worker: Arc::new(Mutex::new(None)),
            current_prompt_abort: None,
            live_events: Default::default(),
            current_prompt_handle: None,
            active_remote_session: None,
            exit_cancel_factory: crate::remote_session::default_exit_cancel_factory(),
            pending_exit_cancel: None,
            cancellation: None,
            exit_after_cancel: false,
            exit_interrupt_error: None,
            tool_confirmation_route: Arc::new(parking_lot::Mutex::new(None)),
            interactions: Default::default(),
            surfaces: Default::default(),
            #[cfg(test)]
            confirmation_enqueue_override: None,
            #[cfg(test)]
            cid_resolve_override: None,
            #[cfg(test)]
            detached_open_override: None,
            #[cfg(test)]
            copy_to_clipboard_override: None,
            #[cfg(test)]
            command_override: None,
            #[cfg(test)]
            history_load_override: None,
            #[cfg(test)]
            history_command_gate: None,
            #[cfg(test)]
            picker_sessions_override: None,
            #[cfg(test)]
            resume_load_override: None,
            #[cfg(test)]
            resume_session_failure: None,
            #[cfg(test)]
            info_overlay_override: None,
            #[cfg(test)]
            history_repair_retry_delay_override: None,
            pending_remote_activations: HashSet::new(),
            session_activity_target: None,
            session_activity_handle: None,
            subagent_monitor_root: None,
            subagent_monitor_handles: HashMap::new(),
            subagent_rows_dirty: true,
            history_rebuild_seq: 0,
            history_rebuild_abort: None,
            history_rebuild_handle: None,
            session_attachment_gen: 0,
            session_stream_attached: false,
            history_refresh_rev: 0,
            transcript_mutation_seq: 0,
            history_repair_target: None,
            history_repair_uses_wrapper: true,
            history_repair_retry_delay: crate::history_work::INITIAL_HISTORY_REPAIR_DELAY,
            history_repair_retry_handle: None,
            history_command_running: false,
            history_command_abort: None,
            history_command_queue: std::collections::VecDeque::new(),
            title_rename_abort: None,
            title_rename_seq: 0,
            transcript_view_ownership: crate::types::TranscriptViewOwnership::initial(),
            info_overlay_abort: None,
            info_overlay_seq: 0,
            picker_refresh_abort: None,
            picker_refresh_seq: 0,
            picker_incarnation: 0,
            picker_refresh_target: None,
            picker_activation_error: None,
            resume_load: Default::default(),
            new_session_reservation_abort: None,
            new_session_reservation_seq: 0,
            picker_unread_toggle_abort: None,
            picker_unread_toggle_seq: 0,
            needs_full_redraw: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            app,
            event_tx,
            event_rx,
        }
    }

    pub(super) async fn assistant_agents_for_display(config: &GlobalConfig) -> Vec<String> {
        let discovery = list_assistant_agents_for_display(&config.read());
        discovery.await
    }

    /// Fail early when no agent is configured and none is installable. The
    /// agents check is skipped in tests: test configs use a bare
    /// `Config::default()` with no agents directory populated, but the
    /// production check is covered by direct unit tests of
    /// `check_agents_available`.
    // qual:allow(iosp) reason: "the cfg(test) skip mirrors the guard that lived inline in init; extracting the branch would split the production/test contract it encodes"
    async fn preflight_agents(config: &GlobalConfig) -> Result<()> {
        let agents = Self::assistant_agents_for_display(config).await;
        if !cfg!(test) {
            Self::check_agents_available(config, &agents)?;
        }
        Ok(())
    }

    pub(crate) async fn resolve_initial_modal(config: &GlobalConfig) -> Option<ModalState> {
        // Use display names for TUI picker; in cluster-client mode, this omits
        // local/package agents and strips default-cluster suffix.
        let agents = Self::assistant_agents_for_display(config).await;
        if config.read().active_agent_ref().is_none() {
            if agents.is_empty() {
                return None;
            }
            return Some(ModalState::agent_picker(agents));
        }
        if config.read().session.is_none() {
            let PickerSessions {
                sessions,
                error: fetch_error,
                match_context,
            } = Self::picker_sessions(config).await;
            // Always show picker when agent active but no session — even empty list
            // because picker now always has a "New session" first item
            let origin_agent = config.read().active_agent_ref();
            let origin_session = config.read().session.as_ref().map(|s| s.id().to_string());
            return Some(ModalState::SessionPicker {
                sessions,
                selected: 0,
                origin_agent,
                origin_session,
                error: fetch_error,
                match_context,
            });
        }
        None
    }

    /// Fetch the initial unread state for the session configured at startup.
    /// Returns false if no session is configured or if the read state cannot be fetched.
    async fn fetch_initial_session_unread(config: &GlobalConfig) -> bool {
        let (storage_key, cluster) = {
            let cfg = config.read();
            let Some(session) = cfg.session.as_ref() else {
                return false;
            };
            let storage_key = session.storage_key();
            let cluster = cfg
                .remote_agent
                .as_ref()
                .map(|(_, c)| c.clone())
                .unwrap_or_else(|| cfg.default_cluster_key().to_string());
            (storage_key, cluster)
        };

        let cfg = config.read().clone();
        let Ok(jetstream) = cfg.nats_jetstream(&cluster).await else {
            return false;
        };
        let Ok(store) =
            harnx_runtime::nats_session_metadata::SessionMetadataStore::ensure(&jetstream, 1).await
        else {
            return false;
        };
        store
            .get_read_state(&storage_key)
            .await
            .is_ok_and(|s| s.is_unread())
    }

    /// Fetch session list for the picker (subscribe-before-snapshot).
    ///
    /// Subscribes to read-invalidation before taking the snapshot, tracks dirty
    /// session IDs whose invalidations arrive during load, then refreshes their
    /// read-state after the snapshot to ensure a race during load doesn't leave
    /// stale unread values.
    pub(crate) async fn picker_sessions(config: &GlobalConfig) -> PickerSessions {
        // Boxed to keep the NATS subscription and snapshot future off callers' stacks.
        Box::pin(async {
            let cfg = config.read().clone();
            let cluster = cfg
                .remote_agent
                .as_ref()
                .map(|(_, cluster)| cluster.clone())
                .unwrap_or_else(|| cfg.default_cluster_key().to_string());
            let agent_name = cfg
                .remote_agent
                .as_ref()
                .map(|(agent, _)| agent.as_str())
                .or_else(|| cfg.agent.as_ref().map(|agent| agent.name()));

            let Some(mut read_invalidations) =
                Self::subscribe_picker_read_invalidations(&cfg, &cluster).await
            else {
                return Self::picker_sessions_direct(&cfg, &cluster, agent_name).await;
            };
            // The listing budget is enforced inside
            // `list_remote_sessions_with_abort`: managed-local acquisition
            // (which can wait patiently through broker recovery) happens
            // before it and must not be cut off by an outer deadline here.
            let list_result = cfg.list_remote_sessions_with_abort(&cluster, None).await;
            let dirty_session_ids = Self::drain_picker_read_invalidations(&mut read_invalidations);
            let _ = read_invalidations.unsubscribe().await;

            let mut sessions: Vec<harnx_runtime::config::SessionMeta> = match list_result {
                Ok(sessions) => sessions
                    .into_iter()
                    .filter(|session| session.agent_name.as_deref() == agent_name)
                    .collect(),
                Err(error) => {
                    log::warn!(
                        "Failed to list NATS sessions for cluster '{}': {:#}",
                        cluster,
                        error
                    );
                    return PickerSessions::failed(format!("NATS sessions unavailable: {error:#}"));
                }
            };
            Self::refresh_dirty_picker_sessions(&cfg, &cluster, &dirty_session_ids, &mut sessions)
                .await;
            Self::sort_picker_sessions(&cfg, sessions).await
        })
        .await
    }

    async fn subscribe_picker_read_invalidations(
        cfg: &harnx_runtime::config::Config,
        cluster: &str,
    ) -> Option<async_nats::Subscriber> {
        let client = cfg.nats_client(cluster).await.ok()?;
        let subscriber = client
            .subscribe("harnx.session.*.read.invalidated".to_string())
            .await
            .ok()?;
        // NATS subscriptions are best-effort until the server processes them.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        Some(subscriber)
    }

    fn drain_picker_read_invalidations(
        read_invalidations: &mut async_nats::Subscriber,
    ) -> HashSet<String> {
        use futures_util::{FutureExt, StreamExt};

        let mut dirty_session_ids = HashSet::new();
        while let Some(Some(message)) = read_invalidations.next().now_or_never() {
            let Some(session_id) = message
                .subject
                .as_str()
                .strip_prefix("harnx.session.")
                .and_then(|subject| subject.strip_suffix(".read.invalidated"))
            else {
                continue;
            };
            dirty_session_ids.insert(session_id.to_string());
        }
        dirty_session_ids
    }

    async fn refresh_dirty_picker_sessions(
        cfg: &harnx_runtime::config::Config,
        cluster: &str,
        dirty_session_ids: &HashSet<String>,
        sessions: &mut [harnx_runtime::config::SessionMeta],
    ) {
        if dirty_session_ids.is_empty() {
            return;
        }
        let Ok(jetstream) = cfg.nats_jetstream(cluster).await else {
            return;
        };
        let Ok(store) =
            harnx_runtime::nats_session_metadata::SessionMetadataStore::ensure(&jetstream, 1).await
        else {
            return;
        };
        for session in sessions.iter_mut() {
            let storage_key = harnx_core::session_identity::session_key(
                session.agent_name.as_deref(),
                &session.id,
            );
            if !dirty_session_ids.contains(&storage_key) {
                continue;
            }
            if let Ok(read_state) = store.get_read_state(&storage_key).await {
                session.unread = read_state.is_unread();
            }
        }
    }

    /// Observe the current context once and sort against it; the context is
    /// returned with the sessions so the picker can highlight matches later.
    async fn sort_picker_sessions(
        cfg: &harnx_runtime::config::Config,
        sessions: Vec<harnx_runtime::config::SessionMeta>,
    ) -> PickerSessions {
        let query = PickerQueryContext::observe_current(Self::picker_match_mode(cfg)).await;
        PickerSessions::sorted(sessions, query)
    }

    fn picker_match_mode(cfg: &harnx_runtime::config::Config) -> PickerMatchMode {
        if cfg.remote_agent.is_some() {
            PickerMatchMode::Remote
        } else {
            PickerMatchMode::Local
        }
    }

    /// Direct session list fetch without subscribe-before-snapshot (fallback).
    // qual:allow(iosp) — maps the listing result to sorted sessions or a picker error; both arms delegate
    async fn picker_sessions_direct(
        cfg: &harnx_runtime::config::Config,
        cluster: &str,
        agent_name: Option<&str>,
    ) -> PickerSessions {
        match cfg.list_remote_sessions_with_meta(cluster).await {
            Ok(sessions) => {
                let sessions = sessions
                    .into_iter()
                    .filter(|session| session.agent_name.as_deref() == agent_name)
                    .collect();
                Self::sort_picker_sessions(cfg, sessions).await
            }
            Err(error) => {
                log::warn!(
                    "Failed to list NATS sessions for cluster '{}': {:#}",
                    cluster,
                    error
                );
                PickerSessions::failed(format!("NATS sessions unavailable: {error:#}"))
            }
        }
    }

    /// Selecting "New session" in the picker must reserve a fresh session id,
    /// which can wait on managed-local acquisition. That wait runs as
    /// cancellable background work (design 9): the reservation lands as a
    /// `NewSessionReserved` / `NewSessionReservationFailed` event, so the
    /// input loop stays responsive while a broker recovers.
    pub(crate) fn select_new_session(&mut self, selection: NewSessionSelection) {
        self.spawn_new_session_reservation(selection);
    }

    /// Apply a finished background "New session" reservation: switch the
    /// session, refresh the chrome, and reconcile the transcript.
    // qual:allow(iosp) reason: "applies a reservation result as one ordered sequence — session, unread flag, chrome, reconcile — mirroring apply_new_session_reservation_failed"
    pub(crate) async fn apply_new_session_reserved(
        &mut self,
        session_id: String,
        origin_agent: Option<String>,
        origin_session: Option<String>,
    ) {
        self.retire_picker_refresh();
        if let Err(error) = self.config.write().use_session(Some(&session_id)) {
            // No picker data survives here; surface the failure in the
            // transcript instead of silently keeping the old session.
            self.app
                .transcript
                .push(TranscriptItem::ErrorText(pretty_error_string(&error)));
            return;
        }
        // New sessions start as read (unread=false)
        self.retire_pending_title_rename();
        self.app.current_session_unread = false;
        let llm_busy = self.app.llm_busy;
        let pending = self.app.pending_message.is_some();
        Self::refresh_input_chrome_from_state(&self.config, &mut self.app, llm_busy, pending);
        self.reconcile_transcript_after_command(origin_session, origin_agent, ".session")
            .await;
    }

    /// A background "New session" reservation failed: restore the picker it
    /// was started from, with the failure visible in it.
    pub(crate) fn apply_new_session_reservation_failed(
        &mut self,
        error: String,
        restore: NewSessionSelection,
    ) {
        self.retire_picker_refresh();
        self.app.modal = Some(restore.into_picker(Some(error)));
    }

    #[cfg(test)]
    pub(crate) async fn build_initial_transcript(config: &GlobalConfig) -> Vec<TranscriptItem> {
        Self::build_initial_transcript_with_status(config, None)
            .await
            .0
    }

    pub(crate) async fn build_initial_transcript_with_status(
        config: &GlobalConfig,
        abort_signal: Option<&harnx_runtime::utils::AbortSignal>,
    ) -> (Vec<TranscriptItem>, bool) {
        let history_result = load_session_history_transcript_items(config, abort_signal).await;
        Self::build_initial_transcript_from_history(config, history_result)
    }

    pub(crate) fn build_initial_transcript_from_history(
        config: &GlobalConfig,
        history_result: Result<Vec<TranscriptItem>>,
    ) -> (Vec<TranscriptItem>, bool) {
        let mut entries = vec![];

        // Show the welcome banner on startup, even when an agent/session status line is also present.
        entries.push(TranscriptItem::SystemText(format!(
            "Welcome to harnx {}  •  Type .help for commands, Tab to complete.",
            env!("CARGO_PKG_VERSION")
        )));

        let mut failed = false;
        let history = match history_result {
            Ok(items) => items,
            Err(error) => {
                failed = true;
                vec![TranscriptItem::ErrorText(format!(
                    "Failed to load session history: {error:#}"
                ))]
            }
        };
        let cfg = config.read();
        if !history.is_empty() {
            entries.extend(history);
        } else {
            append_initial_agent_intro(&cfg, &mut entries);
        }

        // Show status line if set (session / model info)
        let status = cfg.render_status_line(true);
        if !status.is_empty() {
            entries.push(TranscriptItem::SystemText(status));
        }

        (entries, failed)
    }

    /// Returns a reference to the transcript items collected during the session.
    pub fn transcript(&self) -> &[TranscriptItem] {
        &self.app.transcript
    }

    pub fn exit_interrupt_error(&self) -> Option<&str> {
        self.exit_interrupt_error.as_deref()
    }

    pub async fn run(&mut self) -> Result<()> {
        let _panic_terminal_hook = PanicTerminalHookGuard::install();
        // Transfer the broker-wait notice route to the live TUI channel
        // BEFORE terminal setup: bootstrap stderr routing stops here, so a
        // waiting broker reports through the rendered transcript and nothing
        // writes raw stderr once the terminal is in raw mode. Unit tests have
        // no frontend broker scope; there is nothing to reroute.
        let mut previous_notice_sink = None;
        if !cfg!(test) {
            let tx = self.event_tx.clone();
            let sink = std::sync::Arc::new(
                move |notice: harnx_runtime::nats_local_server::BrokerWaitNotice| {
                    let _ = tx.send(TuiEvent::LocalAgent(harnx_core::event::AgentEvent::Notice(
                        harnx_core::event::NoticeEvent::Warning(notice.to_string()),
                    )));
                },
            );
            previous_notice_sink =
                harnx_runtime::nats_local_server::reroute_frontend_broker_notices(sink)
                    .ok()
                    .flatten();
        }
        let mut terminal = match Self::setup_terminal() {
            Ok(terminal) => terminal,
            Err(error) => {
                // Bootstrap failure: the TUI channel this run installed is
                // about to disappear. Restore the pre-TUI route (the scope's
                // stderr sink) so notices during unwinding keep reaching the
                // user instead of a dead channel (routing cleanup, design 9).
                if !cfg!(test) {
                    harnx_runtime::nats_local_server::restore_frontend_broker_notices(
                        previous_notice_sink,
                    );
                }
                return Err(error);
            }
        };

        if let Some(title) = self.config.read().session.as_ref().and_then(|s| s.title()) {
            let _ = std::io::stdout().execute(crossterm::terminal::SetTitle(title));
        }

        // Enable terminal status emission if configured.
        // Must happen before entering the run loop.
        let terminal_status_enabled = self.config.read().terminal_status;
        crate::terminal_status::set_enabled(terminal_status_enabled);

        let mut event_source = CrosstermEventSource;
        let result = self.run_loop_inner(&mut terminal, &mut event_source).await;
        // However the loop ended (quit, Ctrl+D, error), background picker
        // loads must not keep listing clusters after the TUI is gone.
        self.retire_resume_load();
        self.abandon_pending_exit_cancel().await;
        Self::restore_terminal(&mut terminal)?;
        result
    }

    /// Generic run_loop that works with any Backend and EventSource.
    /// Used by production `run()` with Crossterm, and by tests with TestBackend.
    /// Deep subfutures enter it only through the type-erased seams
    /// (`handle_key_erased`, `handle_paste_erased`,
    /// `handle_tui_event_erased`, `poll_pending_exit_cancel_erased`,
    /// `try_resume_async_hooks_erased`): rustc walks the layout of this
    /// loop's future cumulatively, and a concrete deep future held across an
    /// await here can overflow the compiler's query-depth budget (Windows CI,
    /// PR #2835; see AGENTS.md "Future size and type erasure in
    /// harnx-runtime"). Any new `.await` of a deep future in this loop must
    /// go through a `Pin<Box<dyn Future>>` wrapper like those.
    async fn run_loop_inner<B, E>(
        &mut self,
        terminal: &mut Terminal<B>,
        event_source: &mut E,
    ) -> Result<()>
    where
        B: ratatui::backend::Backend,
        B::Error: std::error::Error + Send + Sync + 'static,
        E: EventSource,
    {
        self.install_external_editor_bridge();
        let mut last_tick = Instant::now();
        // Memory watchdog for the intermittent OOM (#842). Cheap in the common
        // case: once a second we read RSS and only emit a (warn-level) line
        // when it crosses the next doubling threshold, so normal sessions log
        // nothing. When it does fire it records whether the growth is in the
        // transcript / event channel (the render path) or elsewhere
        // (compaction task, streaming buffers), which is what we can't tell
        // from the OOM alone.
        let mut last_watchdog = Instant::now();
        let mut rss_warn_threshold: u64 = WATCHDOG_RSS_FLOOR;
        // Periodic reconcile timer for session picker list
        let mut last_session_list_reconcile = Instant::now();
        loop {
            // After an external editor exits, the terminal buffer is stale.
            // Clear it to force ratatui to repaint every cell from scratch.
            if self
                .needs_full_redraw
                .swap(false, std::sync::atomic::Ordering::AcqRel)
            {
                let _ = terminal.clear();
            }
            self.draw_with_session_activity(terminal)?;

            if self.app.should_quit || self.abort_signal.aborted_ctrld() {
                break;
            }

            let timeout = TICK_RATE.saturating_sub(last_tick.elapsed());
            if event_source.poll(timeout)? {
                match event_source.read()? {
                    Event::Key(key)
                        if matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) =>
                    {
                        self.handle_key_erased(key).await?
                    }
                    Event::Mouse(mouse) => {
                        self.handle_mouse(mouse);
                    }
                    Event::Paste(text) => {
                        self.handle_paste_erased(text).await;
                    }
                    Event::Resize(_, _) => crate::terminal::invalidate_pre_alternate_cursor(),
                    _ => {}
                }
            }

            let mut drained = 0usize;
            while let Ok(evt) = self.event_rx.try_recv() {
                self.handle_tui_event_erased(evt).await?;
                drained += 1;
            }
            self.poll_pending_exit_cancel_erased().await;
            if drained >= WATCHDOG_EVENT_DRAIN {
                // A single tick draining this many events means a producer is
                // flooding the channel faster than the UI consumes it — the
                // prime suspect for unbounded transcript growth.
                warn!(
                    "tui-watchdog: drained {drained} events in one tick; \
                     event_rx_backlog={} transcript_items={} llm_busy={} compacting={}",
                    self.event_rx.len(),
                    self.app.transcript.len(),
                    self.app.llm_busy,
                    self.config.read().is_compacting_session(),
                );
            }

            if last_watchdog.elapsed() >= WATCHDOG_INTERVAL {
                last_watchdog = Instant::now();
                if let Some(rss) = process_rss_bytes() {
                    if rss >= rss_warn_threshold {
                        let (items, text_bytes) = transcript_footprint(&self.app.transcript);
                        warn!(
                            "tui-watchdog: RSS={}MiB transcript_items={items} \
                             transcript_text={}MiB event_rx_backlog={} \
                             llm_busy={} compacting={}",
                            rss / (1024 * 1024),
                            text_bytes / (1024 * 1024),
                            self.event_rx.len(),
                            self.app.llm_busy,
                            self.config.read().is_compacting_session(),
                        );
                        // Raise the bar past current RSS so we log the climb
                        // (one line per doubling) rather than every second.
                        while rss_warn_threshold <= rss {
                            rss_warn_threshold = rss_warn_threshold.saturating_mul(2);
                        }
                    }
                }
            }

            if last_tick.elapsed() >= TICK_RATE {
                self.app.spinner_index = (self.app.spinner_index + 1) % SPINNER_FRAMES.len();
                {
                    let cfg = self.config.read();
                    self.app.show_sequence_numbers = cfg.show_sequence_numbers;
                    self.app.show_timestamps = cfg.show_timestamps;
                }
                self.refresh_input_chrome();
                last_tick = Instant::now();

                // Check for async hook results that need a follow-up prompt (fix #2)
                if !self.app.llm_busy {
                    self.try_resume_async_hooks_erased().await?;
                }
            }

            self.emit_session_list_reconcile_if_due(&mut last_session_list_reconcile);
        }
        Ok(())
    }

    fn emit_session_list_reconcile_if_due(&self, last_reconcile: &mut Instant) {
        if last_reconcile.elapsed() < SESSION_LIST_RECONCILE_INTERVAL {
            return;
        }
        *last_reconcile = Instant::now();
        if !matches!(&self.app.modal, Some(ModalState::SessionPicker { .. })) {
            return;
        }
        let _ = self.event_tx.send(TuiEvent::RefreshSessionList);
    }

    fn install_external_editor_bridge(&self) {
        let needs_full_redraw = self.needs_full_redraw.clone();
        self.config.write().set_tui_editor_hooks(
            Some(Box::new(cleanup_terminal_state)),
            Some(Box::new(move || {
                let _ = enable_raw_mode();
                let mut stdout = io::stdout();
                // Re-enters the alternate screen and re-captures the cursor
                // first, so final teardown lands below the editor's output
                // rather than at the stale pre-TUI position (#2913).
                reenter_terminal_modes(&mut stdout);
                // Restore terminal status indicator after external editor resumes.
                // Re-emits last active state (Working/Blocked) bypassing diffing.
                crate::terminal_status::restore();
                // Signal the main loop to clear the terminal's diff buffer so
                // the next draw() repaints every cell from scratch.
                needs_full_redraw.store(true, std::sync::atomic::Ordering::Release);
            })),
        );
    }

    /// Type-erased seam for the run loop (PR #2835 Windows CI query-depth
    /// overflow): `Pin<Box<dyn Future>>` stops rustc's cumulative layout
    /// walk of the loop's future at this await; see AGENTS.md "Future size
    /// and type erasure in harnx-runtime".
    fn try_resume_async_hooks_erased(&mut self) -> Pin<Box<dyn Future<Output = Result<()>> + '_>> {
        Box::pin(self.try_resume_async_hooks())
    }

    /// Check if an async hook has signalled a resume and automatically start the follow-up prompt.
    async fn try_resume_async_hooks(&mut self) -> Result<()> {
        let max_resume = self.config.read().resolved_hooks().max_resume.unwrap_or(5);
        let should_resume = self.pending_async_context.lock().await.is_some();
        if !should_resume {
            return Ok(());
        }
        if self.abort_signal.aborted() {
            return Ok(());
        }
        let context = {
            let mut pending_guard = self.pending_async_context.lock().await;
            pending_guard
                .take()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "Continue working on pending tasks.".to_string())
        };
        let _ = max_resume; // used inside run_prompt_inner
        self.app.transcript.push(TranscriptItem::SystemText(format!(
            "↩ Async resume: {context}"
        )));
        self.pin_transcript_to_bottom();
        self.start_prompt(PendingMessage {
            text: context,
            attachments: vec![],
            attachment_dir: None,
            paste_count: 0,
        })
        .await
    }
}

pub(crate) fn messages_to_transcript_items(
    messages: &[Message],
    decl_map: &HashMap<String, ToolDeclaration>,
) -> Vec<TranscriptItem> {
    messages_to_transcript_items_for_cluster(messages, decl_map, None)
}

// qual:allow(complexity, max_function_lines=140) reason: "one arm per transcript message kind; rows carry the persisted coalesce key and owning call ID; surfaces add one row push beside the tool result"
pub(crate) fn messages_to_transcript_items_for_cluster(
    messages: &[Message],
    decl_map: &HashMap<String, ToolDeclaration>,
    cluster: Option<&str>,
) -> Vec<TranscriptItem> {
    use harnx_core::message::{MessageContent, MessageRole};
    use serde_json::Value;

    let mut items = Vec::new();
    for msg in messages {
        match msg.role {
            MessageRole::System => {}
            MessageRole::User => push_user_message(&mut items, msg),
            MessageRole::Assistant => {
                let text = msg.content.to_transcript_text();
                if !text.is_empty() {
                    items.push(TranscriptItem::AssistantText {
                        text: text.clone(),
                        seq: msg.log_seq,
                        timestamp: msg.log_timestamp,
                        rendered_cache: None,
                    });
                    append_markdown_links(&mut items, &text);
                }
            }
            MessageRole::Tool => {
                if let MessageContent::ToolCalls(ref tc) = msg.content {
                    if !tc.thought.as_deref().unwrap_or("").trim().is_empty() {
                        items.push(TranscriptItem::ThoughtText(
                            tc.thought.as_deref().unwrap().trim().to_string(),
                        ));
                    }
                    if !tc.text.trim().is_empty() {
                        items.push(TranscriptItem::AssistantText {
                            text: tc.text.clone(),
                            seq: msg.log_seq,
                            timestamp: msg.log_timestamp,
                            rendered_cache: None,
                        });
                        append_markdown_links(&mut items, &tc.text);
                    }
                    for r in &tc.tool_results {
                        let raw_call_fallback = if r.call.arguments == Value::Null {
                            String::new()
                        } else {
                            harnx_runtime::utils::pretty_yaml_block(&r.call.arguments)
                        };
                        // Always attempt template rendering, even for zero-arg tools
                        // (raw_call_fallback may be empty but a call_template can still render).
                        let body = match harnx_runtime::tool::render_call_for_display(
                            &r.call,
                            &r.call.arguments,
                            &raw_call_fallback,
                            decl_map,
                        ) {
                            Some(rendered) => Some(crate::types::ToolCallBody::Markdown(rendered)),
                            None if !raw_call_fallback.is_empty() => {
                                Some(crate::types::ToolCallBody::Yaml(raw_call_fallback))
                            }
                            None => None,
                        };
                        items.push(TranscriptItem::ToolCall {
                            tool_name: r.call.name.clone(),
                            body: body.clone(),
                            seq: msg.log_seq,
                            timestamp: msg.log_timestamp,
                            // Historical tool calls from session history are already complete.
                            // Set final_elapsed_ms to 0 so no timer is shown.
                            id: r.call.id.clone(),
                            start_anchor: std::time::Instant::now(),
                            final_elapsed_ms: Some(0),
                            rendered_cache: None,
                            title: None,
                            status: Some(harnx_core::event::ToolStatus::Completed),
                            kind: None,
                            locations: vec![],
                            usage: None,
                            coalesce_key: r.coalesce_key.clone(),
                        });
                        // Extract links from Markdown tool call body
                        if let Some(crate::types::ToolCallBody::Markdown(md)) = body {
                            append_markdown_links(&mut items, &md);
                        }
                        if let Some(key) =
                            cluster.and_then(|cluster| subagent_key_from_output(&r.output, cluster))
                        {
                            let progress = subagent_progress_from_output(&r.output)
                                .map(crate::types::SubAgentInvocationProgress::new);
                            let invocation_id = progress
                                .as_ref()
                                .map(|progress| progress.snapshot.invocation_id.clone());
                            let status = progress.as_ref().map_or(
                                crate::types::SubAgentStatus::Completed,
                                |progress| {
                                    crate::types::SubAgentStatus::from_progress(
                                        progress.snapshot.status,
                                    )
                                },
                            );
                            if let Some(item) =
                                subagent_reply_item_from_output(&r.output, &key, r.call.id.clone())
                            {
                                if let TranscriptItem::ToolResultMarkdown { ref text, .. } = item {
                                    let item_text = text.clone();
                                    items.push(item);
                                    append_markdown_links(&mut items, &item_text);
                                } else {
                                    items.push(item);
                                }
                            }
                            items.push(TranscriptItem::SubAgentSession {
                                key,
                                status,
                                invocation_id,
                                progress,
                                tool_call_id: r.call.id.clone(),
                            });
                            continue;
                        }
                        let raw_result_fallback = harnx_core::tool::extract_user_display_text(
                            &r.output,
                        )
                        .unwrap_or_else(|| harnx_runtime::utils::pretty_yaml_block(&r.output));
                        let rendered_result = harnx_runtime::tool::render_result_for_display(
                            &r.call,
                            &r.output,
                            &raw_result_fallback,
                            decl_map,
                        );
                        items.extend(crate::tool_transcript::owned_tool_result_items(
                            &r.output,
                            rendered_result.as_deref(),
                            r.call.id.as_deref(),
                        ));
                        // Published surfaces ride the reconstructed tool
                        // result; place their rows next to it.
                        push_published_surface_items(&mut items, &r.user_surfaces);
                    }
                }
            }
        }
    }
    items
}

pub(crate) fn subagent_response_from_output(output: &serde_json::Value) -> Option<&str> {
    output.get("response").and_then(|r| r.as_str())
}

pub(crate) fn subagent_reply_item_from_output(
    output: &serde_json::Value,
    key: &crate::types::MonitoredSessionKey,
    tool_call_id: Option<String>,
) -> Option<TranscriptItem> {
    let response = subagent_response_from_output(output)?;
    let trimmed = response.trim_end_matches('\n');
    if trimmed.is_empty() {
        return None;
    }
    Some(TranscriptItem::ToolResultMarkdown {
        full_detail: None,
        subagent_reply_owner: Some((
            key.clone(),
            subagent_progress_from_output(output).map(|p| p.invocation_id),
        )),
        text: crate::strip_ansi(trimmed).to_string(),
        rendered_cache: None,
        tool_call_id,
    })
}

pub(crate) fn subagent_key_from_output(
    output: &serde_json::Value,
    cluster: &str,
) -> Option<crate::types::MonitoredSessionKey> {
    let marker = output.get("sub_agent")?;
    let agent = marker.get("agent")?.as_str()?;
    let session_id = marker.get("session_id")?.as_str()?;
    if agent.trim().is_empty() || session_id.trim().is_empty() {
        return None;
    }
    Some(crate::types::MonitoredSessionKey {
        cluster: cluster.to_string(),
        agent: agent.to_string(),
        session_id: session_id.to_string(),
    })
}

/// Extract handoff marker from tool result output for static navigation row.
/// Used by both live and restored session transcript construction.
pub(crate) fn handoff_key_from_output(output: &serde_json::Value) -> Option<(String, String)> {
    let marker = output.get("handoff")?;
    let agent = marker.get("agent")?.as_str()?;
    let session_id = marker.get("session_id")?.as_str()?;
    if agent.trim().is_empty() || session_id.trim().is_empty() {
        return None;
    }
    Some((agent.to_string(), session_id.to_string()))
}

pub(crate) fn subagent_progress_from_output(
    output: &serde_json::Value,
) -> Option<harnx_core::event::SubAgentProgress> {
    serde_json::from_value(output.get("sub_agent_progress")?.clone()).ok()
}

fn flatten_transcript_item_to_compaction_lines(item: &TranscriptItem, lines: &mut Vec<String>) {
    match item {
        TranscriptItem::UserText { text, .. }
        | TranscriptItem::AssistantText { text, .. }
        | TranscriptItem::SystemText(text)
        | TranscriptItem::ErrorText(text)
        | TranscriptItem::ToolFailure { text, .. }
        | TranscriptItem::ThoughtText(text)
        | TranscriptItem::StatusLine(text)
        | TranscriptItem::AttachmentHeader(text)
        | TranscriptItem::AttachmentItem(text)
        | TranscriptItem::AttachmentPreviewLine(text)
        | TranscriptItem::MutationNotice(text) => lines.extend(text.lines().map(str::to_string)),
        // Full raw text, not the compact one-liner: this flattening feeds the
        // archived-compaction detail view, which is where the full note must
        // stay readable once the transcript row is archived.
        TranscriptItem::RuntimeNote { text, .. } => lines.extend(text.lines().map(str::to_string)),
        TranscriptItem::ToolCall {
            tool_name, body, ..
        } => {
            lines.push(format!("name: {tool_name}"));
            match body {
                Some(crate::types::ToolCallBody::Yaml(body))
                | Some(crate::types::ToolCallBody::Markdown(body)) => {
                    lines.extend(body.lines().map(str::to_string));
                }
                None => {}
            }
        }
        TranscriptItem::ToolResultMarkdown { text, .. } => {
            lines.extend(text.lines().map(str::to_string));
        }
        TranscriptItem::Plan(entries) => {
            for entry in entries {
                lines.push(format!("- [{}] {}", entry.status, entry.content));
            }
        }
        TranscriptItem::SourceHeading(source) => {
            lines.push(crate::render_helpers::source_heading(source));
        }
        TranscriptItem::CompactionMarker { text, .. } => lines.push(text.clone()),
        TranscriptItem::SubAgentSession { key, status, .. } => lines.push(format!(
            "sub-agent {} [{}] {}",
            key.agent,
            key.session_id,
            status.label()
        )),
        TranscriptItem::MarkdownLink { text, url } => {
            lines.push(format!("{text}: {url}"));
        }
        TranscriptItem::HandoffSession { agent, session_id } => {
            lines.push(format!("handoff {} [{session_id}]", agent));
        }
        TranscriptItem::UserSurface {
            surface_id,
            payload,
            resolved,
        } => push_surface_compaction_lines(surface_id, payload, resolved.as_deref(), lines),
    }
}

/// Transcript rows for surfaces carried by a reconstructed tool result, so
/// history rebuild places them next to their tool result like the live path.
fn push_published_surface_items(items: &mut Vec<TranscriptItem>, payloads: &[serde_json::Value]) {
    for payload in payloads {
        if let Some(surface_id) = harnx_runtime::surfaces::surface_id_of(payload) {
            items.push(TranscriptItem::UserSurface {
                surface_id,
                payload: payload.clone(),
                resolved: None,
            });
        }
    }
}

/// Compaction-view lines for one surface row: headline plus resolution.
fn push_surface_compaction_lines(
    surface_id: &str,
    payload: &serde_json::Value,
    resolved: Option<&str>,
    lines: &mut Vec<String>,
) {
    lines.push(format!(
        "surface {surface_id}: {}",
        crate::surfaces::surface_headline(payload)
    ));
    if let Some(resolved) = resolved {
        lines.push(format!("answered: {resolved}"));
    }
}

fn compaction_section_label(item: &TranscriptItem) -> Option<String> {
    match item {
        TranscriptItem::UserText { .. } => Some("── user ──".to_string()),
        TranscriptItem::RuntimeNote { .. } => Some("── runtime note ──".to_string()),
        TranscriptItem::AssistantText { .. } => Some("── assistant ──".to_string()),
        TranscriptItem::ToolCall { tool_name, .. } => Some(format!("── tool call: {tool_name} ──")),
        TranscriptItem::ToolResultMarkdown { .. } => Some("── tool result ──".to_string()),
        TranscriptItem::ThoughtText(_) => Some("── thinking ──".to_string()),
        _ => None,
    }
}

fn append_message_compaction_detail_sections(
    detail_sections: &mut Vec<String>,
    message: &Message,
    decl_map: &HashMap<String, ToolDeclaration>,
) {
    use harnx_core::message::MessageRole;

    if message.role == MessageRole::System {
        let text = message.content.to_text();
        if !text.is_empty() {
            detail_sections.push(format!(
                "── system ──
{text}"
            ));
        }
        return;
    }

    for item in messages_to_transcript_items(std::slice::from_ref(message), decl_map) {
        if let Some(label) = compaction_section_label(&item) {
            let mut section_lines = vec![label];
            flatten_transcript_item_to_compaction_lines(&item, &mut section_lines);
            detail_sections.push(section_lines.join(
                "
",
            ));
        }
    }
}

/// Build a compaction marker for display in the transcript.
/// Uses display-safe summary (strips trailing recovery note).
fn build_compaction_marker_for_display(
    compressed_messages: &[Message],
    summary_text: String,
    decl_map: &HashMap<String, ToolDeclaration>,
) -> TranscriptItem {
    let from_seq = compressed_messages
        .iter()
        .filter_map(|msg| msg.log_seq)
        .min();
    let to_seq = compressed_messages
        .iter()
        .filter_map(|msg| msg.log_seq)
        .max();
    // Build detail text with archived messages for ENTER view
    let archived_count = compressed_messages.len();
    let mut detail_sections = Vec::new();
    if !summary_text.is_empty() {
        detail_sections.push(format!("── summary ──\n{summary_text}"));
    }
    detail_sections.push(format!("archived messages: {archived_count}"));
    for message in compressed_messages {
        append_message_compaction_detail_sections(&mut detail_sections, message, decl_map);
    }
    let detail_text = detail_sections.join("\n\n");
    TranscriptItem::CompactionMarker {
        text: "─── session compacted ───".to_string(),
        summary_text,
        from_seq,
        to_seq,
        detail_text,
    }
}

/// Build the transcript for a (possibly compacted) session view.
///
/// Shows: compaction marker (with display-safe summary) → kept messages → later activity.
/// Archived messages (`compressed_messages`) are NOT rendered inline — they remain
/// available through the detail view (ENTER on marker). The marker sequence matches
/// `harnx_core::transcript_view::default_view` for the same session log.
/// Shared by local and remote resume paths to keep layout in lockstep.
pub(crate) fn build_transcript_with_compaction(
    compressed_messages: &[Message],
    active_messages: &[Message],
    compaction_summary: Option<&str>,
    decl_map: &HashMap<String, ToolDeclaration>,
) -> Vec<TranscriptItem> {
    build_transcript_with_compaction_for_cluster(
        compressed_messages,
        active_messages,
        compaction_summary,
        decl_map,
        None,
    )
}

pub(crate) fn build_transcript_with_compaction_for_cluster(
    compressed_messages: &[Message],
    active_messages: &[Message],
    compaction_summary: Option<&str>,
    decl_map: &HashMap<String, ToolDeclaration>,
    cluster: Option<&str>,
) -> Vec<TranscriptItem> {
    let mut items = Vec::new();
    // Compress can exist without archived messages (for example, a truncated log).
    // The summary still belongs in the default view in that case.
    if compaction_summary.is_some() || !compressed_messages.is_empty() {
        let display_summary =
            harnx_core::compaction_summary::display_summary(compaction_summary.unwrap_or_default())
                .to_owned();
        items.push(build_compaction_marker_for_display(
            compressed_messages,
            display_summary,
            decl_map,
        ));
    }
    items.extend(messages_to_transcript_items_for_cluster(
        active_messages,
        decl_map,
        cluster,
    ));
    items
}

struct SessionHistoryContext {
    source: SessionHistorySource,
    declarations: HashMap<String, ToolDeclaration>,
}

enum SessionHistorySource {
    Local {
        compressed_messages: Vec<Message>,
        messages: Vec<Message>,
        compaction_summary: Option<String>,
    },
    Remote {
        agent: String,
        cluster: String,
        session_id: String,
    },
}

fn prepare_session_history(config: &GlobalConfig) -> Option<SessionHistoryContext> {
    let cfg = config.read();
    let session = cfg.session.as_ref()?;
    // A NATS-backed session is deliberately only an identity in the local
    // Config, so its session ID is enough to select the remote history load.
    let session_agent = cfg.remote_agent.clone().or_else(|| {
        cfg.agent.as_ref().map(|agent| {
            (
                agent.name().to_string(),
                cfg.default_cluster_key().to_string(),
            )
        })
    });
    #[cfg(test)]
    let session_agent = cfg
        .remote_agent
        .is_some()
        .then_some(session_agent)
        .flatten();

    // Spell handoff tool declaration names relative to the active package so
    // the restored transcript matches what the agent actually saw (#709).
    let active_pkg = cfg.active_package();
    let (declarations, _handoff_targets) =
        cfg.tool_declarations_for_use_tools(Some("*"), active_pkg.as_deref());
    let declarations = declarations
        .into_iter()
        .map(|declaration| (declaration.name.clone(), declaration))
        .collect();
    let source = match session_agent {
        Some((agent, cluster)) => SessionHistorySource::Remote {
            agent,
            cluster,
            session_id: session.id().to_string(),
        },
        None => SessionHistorySource::Local {
            compressed_messages: session.compressed_messages.clone(),
            messages: session.messages.clone(),
            compaction_summary: session.compaction_summary.clone(),
        },
    };
    Some(SessionHistoryContext {
        source,
        declarations,
    })
}

pub(crate) async fn load_session_history_transcript_items(
    config: &GlobalConfig,
    abort_signal: Option<&harnx_runtime::utils::AbortSignal>,
) -> Result<Vec<TranscriptItem>> {
    let Some(context) = prepare_session_history(config) else {
        return Ok(vec![]);
    };
    match context.source {
        SessionHistorySource::Local {
            compressed_messages,
            messages,
            compaction_summary,
        } => Ok(build_transcript_with_compaction(
            &compressed_messages,
            &messages,
            compaction_summary.as_deref(),
            &context.declarations,
        )),
        SessionHistorySource::Remote {
            agent,
            cluster,
            session_id,
        } => {
            let state = crate::session_history_loader::load_remote_session_history(
                config,
                agent,
                cluster.clone(),
                session_id,
                abort_signal,
            )
            .await?;
            let mut transcript = build_transcript_with_compaction_for_cluster(
                &state.compressed_messages,
                &state.messages,
                state.compaction_summary.as_deref(),
                &context.declarations,
                Some(&cluster),
            );
            transcript.extend(state.replay_warnings.into_iter().map(|warning| {
                TranscriptItem::ErrorText(format!("Session history warning: {warning}"))
            }));
            Ok(transcript)
        }
    }
}

#[cfg(test)]
pub(crate) async fn session_history_transcript_items(config: &GlobalConfig) -> Vec<TranscriptItem> {
    match load_session_history_transcript_items(config, None).await {
        Ok(transcript) => transcript,
        Err(error) => vec![TranscriptItem::ErrorText(format!(
            "Failed to load session history: {error:#}"
        ))],
    }
}

fn next_tool_confirmation_id() -> u64 {
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Ensures a remote confirmation modal cannot outlive the request that owns
/// it. The event carries an identity so cleanup never dismisses a newer modal.
struct ToolConfirmationDismissGuard {
    event_tx: tokio::sync::mpsc::UnboundedSender<TuiEvent>,
    confirmation_id: u64,
}

impl Drop for ToolConfirmationDismissGuard {
    fn drop(&mut self) {
        let _ = self
            .event_tx
            .send(TuiEvent::ToolConfirmation(ToolConfirmationEvent::Dismiss {
                confirmation_id: self.confirmation_id,
            }));
    }
}

/// Convert a worker-side NATS confirmation request into a TUI modal event,
/// then asynchronously wait for the user's decision without blocking the
/// TUI event loop.
pub(crate) fn nats_tool_confirmation_handler(
    event_tx: tokio::sync::mpsc::UnboundedSender<TuiEvent>,
    closed: Arc<std::sync::atomic::AtomicBool>,
    origin: (String, String),
) -> Arc<harnx_runtime::nats_tool_confirmation::ToolConfirmationHandler> {
    Arc::new(move |request| {
        let event_tx = event_tx.clone();
        let closed = closed.clone();
        let (origin_session_id, cluster) = origin.clone();
        Box::pin(async move {
            let (reply_tx, reply_rx) = tokio::sync::oneshot::channel::<bool>();
            let confirmation_id = next_tool_confirmation_id();
            let event = TuiEvent::ToolConfirmation(ToolConfirmationEvent::Show {
                confirmation_id,
                origin_session_id,
                cluster,
                tool_call_id: request.tool_call_id,
                tool_name: request.tool_name,
                arguments: Box::new(request.arguments),
                reason: request.reason,
                reply: ToolConfirmationReply::Routed {
                    reply: reply_tx,
                    closed,
                },
            });
            if event_tx.send(event).is_err() {
                return false;
            }
            let _dismiss = ToolConfirmationDismissGuard {
                event_tx,
                confirmation_id,
            };
            // Wait for user input without a deadline or a blocking thread.
            // Dropping this future also drops the receiver on cancellation.
            reply_rx.await.unwrap_or(false)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ToolCallBody, TranscriptItem};
    use harnx_core::message::{
        ImageUrl, Message, MessageContent, MessageContentPart, MessageContentToolCalls, MessageRole,
    };
    use harnx_core::tool::{ToolCall, ToolResult};
    use harnx_runtime::tool::ToolDeclaration;
    use serde_json::json;
    use std::collections::HashMap;

    #[test]
    fn messages_to_transcript_marks_image_attachments() {
        let messages = vec![
            Message::new(
                MessageRole::User,
                MessageContent::Array(vec![MessageContentPart::ImageUrl {
                    image_url: ImageUrl {
                        url: "cid:user-image".to_string(),
                    },
                }]),
            ),
            Message::new(
                MessageRole::Assistant,
                MessageContent::Array(vec![
                    MessageContentPart::Text {
                        text: "caption".to_string(),
                    },
                    MessageContentPart::ImageUrl {
                        image_url: ImageUrl {
                            url: "cid:assistant-image".to_string(),
                        },
                    },
                ]),
            ),
        ];

        let items = messages_to_transcript_items(&messages, &HashMap::new());

        assert_eq!(items.len(), 2);
        assert!(matches!(
            &items[0],
            TranscriptItem::UserText { text, .. }
                if text == "[image attachment: cid:user-image]"
        ));
        assert!(matches!(
            &items[1],
            TranscriptItem::AssistantText { text, .. }
                if text == "caption\n\n[image attachment: cid:assistant-image]"
        ));
    }

    #[test]
    fn messages_to_transcript_uses_markdown_when_template_exists() {
        let mut decl_map: HashMap<String, ToolDeclaration> = HashMap::new();
        let decl = ToolDeclaration {
            coalesce: None,
            prompt: None,
            name: "bash_exec".to_string(),
            description: String::new(),
            parameters: Default::default(),
            mcp_tool_name: Some("bash_exec".to_string()),
            mcp_server_name: None,
            call_template: Some("${{ args.command }}".to_string()),
            result_template: None,
            idempotent_hint: None,
            read_only_hint: None,
            kind: None,
        };
        decl_map.insert(decl.name.clone(), decl);

        let call = ToolCall::new(
            "bash_exec".to_string(),
            json!({"command": "ls -la"}),
            Some("call-1".to_string()),
            None,
        );
        let tool_result = ToolResult::new(call, json!({"output": "file.txt"}));
        let tc = MessageContentToolCalls::new(vec![tool_result], String::new(), None);
        let messages = vec![Message {
            role: MessageRole::Tool,
            content: MessageContent::ToolCalls(tc),
            id: None,
            log_seq: None,
            log_timestamp: None,
        }];

        let items = messages_to_transcript_items(&messages, &decl_map);

        let tool_call_item = items.iter().find(|item| {
            matches!(item, TranscriptItem::ToolCall { tool_name, .. } if tool_name == "bash_exec")
        });
        assert!(
            tool_call_item.is_some(),
            "expected ToolCall transcript item"
        );
        match tool_call_item.unwrap() {
            TranscriptItem::ToolCall {
                body: Some(ToolCallBody::Markdown(rendered)),
                ..
            } => {
                assert!(
                    rendered.contains("ls -la"),
                    "rendered body should contain command: got {rendered:?}"
                );
            }
            TranscriptItem::ToolCall { body, .. } => {
                panic!("expected ToolCallBody::Markdown, got {body:?}");
            }
            _ => panic!("wrong item type"),
        }
    }

    #[test]
    fn messages_to_transcript_falls_back_to_yaml_when_no_template() {
        let decl = ToolDeclaration {
            coalesce: None,
            prompt: None,
            name: "no_template_tool".to_string(),
            description: String::new(),
            parameters: Default::default(),
            mcp_tool_name: Some("no_template_tool".to_string()),
            mcp_server_name: None,
            call_template: None,
            result_template: None,
            idempotent_hint: None,
            read_only_hint: None,
            kind: None,
        };
        let mut decl_map = HashMap::new();
        decl_map.insert(decl.name.clone(), decl);

        let call = ToolCall::new(
            "no_template_tool".to_string(),
            json!({"key": "value"}),
            Some("call-2".to_string()),
            None,
        );
        let tool_result = ToolResult::new(call, json!({"output": "ok"}));
        let tc = MessageContentToolCalls::new(vec![tool_result], String::new(), None);
        let messages = vec![Message {
            role: MessageRole::Tool,
            content: MessageContent::ToolCalls(tc),
            id: None,
            log_seq: None,
            log_timestamp: None,
        }];

        let items = messages_to_transcript_items(&messages, &decl_map);

        let tool_call_item = items.iter().find(|item| {
            matches!(item, TranscriptItem::ToolCall { tool_name, .. } if tool_name == "no_template_tool")
        });
        assert!(
            tool_call_item.is_some(),
            "expected ToolCall transcript item"
        );
        match tool_call_item.unwrap() {
            TranscriptItem::ToolCall {
                body: Some(ToolCallBody::Yaml(_)),
                ..
            } => {}
            TranscriptItem::ToolCall { body, .. } => {
                panic!("expected ToolCallBody::Yaml fallback, got {body:?}");
            }
            _ => panic!("wrong item type"),
        }
    }

    #[test]
    fn durable_subagent_marker_becomes_completed_row_instead_of_result_body() {
        let call = ToolCall::new(
            "researcher_session_prompt".to_string(),
            json!({"message": "investigate"}),
            Some("call-child".to_string()),
            None,
        );
        let result = ToolResult::new(
            call,
            json!({
                "response": "child response",
                "sub_agent": {
                    "agent": "researcher",
                    "session_id": "child-session"
                }
            }),
        );
        let messages = vec![Message {
            role: MessageRole::Tool,
            content: MessageContent::ToolCalls(MessageContentToolCalls::new(
                vec![result],
                String::new(),
                None,
            )),
            id: None,
            log_seq: Some(7),
            log_timestamp: None,
        }];

        let items =
            messages_to_transcript_items_for_cluster(&messages, &HashMap::new(), Some("remote"));
        assert_eq!(
            items.len(),
            3,
            "tool call, result body, and compact child row"
        );

        // Check ToolCall
        assert!(matches!(&items[0], TranscriptItem::ToolCall { .. }));

        // Check ToolResultMarkdown
        assert!(matches!(
            &items[1],
            TranscriptItem::ToolResultMarkdown { text, .. } if text == "child response"
        ));

        // Check SubAgentSession
        assert!(matches!(
            &items[2],
            TranscriptItem::SubAgentSession {
                key,
                status: crate::types::SubAgentStatus::Completed,
                ..
            }
                if key.cluster == "remote"
                    && key.agent == "researcher"
                    && key.session_id == "child-session"
        ));
    }

    #[test]
    fn test_subagent_response_from_output() {
        let output = json!({
            "response": "the reply text",
            "sub_agent": {
                "agent": "researcher",
                "session_id": "child-session"
            }
        });
        assert_eq!(
            super::subagent_response_from_output(&output),
            Some("the reply text")
        );

        let missing = json!({
            "sub_agent": {
                "agent": "researcher",
                "session_id": "child-session"
            }
        });
        assert_eq!(super::subagent_response_from_output(&missing), None);

        let wrong_type = json!({
            "response": {"not": "string"}
        });
        assert_eq!(super::subagent_response_from_output(&wrong_type), None);
    }

    #[tokio::test]
    async fn try_resume_async_hooks_erased_resumes_pending_context() {
        use crate::test_utils::TuiTestHarness;

        let mut harness = TuiTestHarness::new().await;
        *harness.tui().pending_async_context.lock().await = Some("finish the sweep".to_string());

        harness.tui().try_resume_async_hooks_erased().await.unwrap();

        assert!(harness.tui().pending_async_context.lock().await.is_none());
        assert!(harness.tui().app.llm_busy);
        assert!(matches!(
            harness.tui().app.transcript.last(),
            Some(TranscriptItem::SystemText(text)) if text == "↩ Async resume: finish the sweep"
        ));

        harness.drain_and_settle().await.unwrap();
    }

    #[tokio::test]
    async fn try_resume_async_hooks_erased_noop_without_pending_context() {
        use crate::test_utils::TuiTestHarness;

        let mut harness = TuiTestHarness::new().await;
        let transcript_len = harness.tui().app.transcript.len();

        harness.tui().try_resume_async_hooks_erased().await.unwrap();

        assert!(!harness.tui().app.llm_busy);
        // No resume item was appended: Tui::init seeds the transcript, so
        // compare lengths rather than expecting an empty vec.
        assert_eq!(harness.tui().app.transcript.len(), transcript_len);

        harness.drain_and_settle().await.unwrap();
    }
}

#[cfg(test)]
#[path = "lifecycle/confirmation_tests.rs"]
mod confirmation_tests;

#[cfg(test)]
mod markdown_link_tests {
    use super::*;

    #[test]
    fn markdown_link_contributes_text_and_url_to_footprint() {
        let items = vec![TranscriptItem::MarkdownLink {
            text: "Docs".into(),
            url: "https://example.com".into(),
        }];
        assert_eq!(
            transcript_footprint(&items),
            (1, 4 + "https://example.com".len())
        );
    }

    #[test]
    fn compaction_detail_serializes_markdown_link() {
        let mut lines = Vec::new();
        flatten_transcript_item_to_compaction_lines(
            &TranscriptItem::MarkdownLink {
                text: "Docs".into(),
                url: "https://example.com".into(),
            },
            &mut lines,
        );
        assert_eq!(lines, vec!["Docs: https://example.com"]);
    }

    #[test]
    fn compaction_detail_serializes_full_runtime_note_text() {
        // The archived-compaction detail view must keep the full raw note:
        // the transcript row only shows the compact one-liner.
        let mut lines = Vec::new();
        flatten_transcript_item_to_compaction_lines(
            &TranscriptItem::RuntimeNote {
                text: "[Runtime note] multi line note\nsecond line".into(),
                compact: "multi line note".into(),
                seq: None,
                timestamp: None,
            },
            &mut lines,
        );
        assert_eq!(lines, vec!["[Runtime note] multi line note", "second line"]);
    }

    #[tokio::test]
    async fn initial_agent_banner_restores_markdown_link() {
        let config = crate::tests::test_config();
        {
            let mut guard = config.write();
            let agent = harnx_runtime::config::Agent::new(
                harnx_core::agent_config::AgentConfig::from_markdown(
                    "banner-agent",
                    "---\ndescription: '[Banner Link](https://banner.com)'\n---\nPrompt",
                )
                .unwrap(),
            );
            guard.agent = Some(agent);
        }

        let entries = Tui::build_initial_transcript(&config).await;
        assert!(entries.iter().any(|item| matches!(
            item,
            TranscriptItem::MarkdownLink { text, url }
                if text == "Banner Link" && url == "https://banner.com"
        )));
    }
}
