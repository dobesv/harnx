//! Command reply ownership, prompt queueing and observer disconnect handling.

use super::{ActiveRun, PendingPrompt, PromptResult, SessionActor, SessionPromptOptions};
use std::collections::VecDeque;
use tokio::time::Sleep;

impl SessionActor {
    pub(super) async fn handle_prompt(
        &mut self,
        text: String,
        options: SessionPromptOptions,
        reap_sleep: &mut std::pin::Pin<&mut Sleep>,
    ) -> PromptResult {
        match self.prepare_prompt_options(&text, options).await {
            Ok(options) => {
                self.start_or_enqueue_prompt(text, options, reap_sleep)
                    .await
            }
            Err(rejected) => rejected,
        }
    }

    pub(super) async fn broadcast_attachment_metadata(&mut self) {
        self.refresh_history_snapshot().await;
        self.publish_attachment_metadata();
    }

    pub(super) async fn answer_prompt(
        &mut self,
        text: String,
        options: SessionPromptOptions,
        reply: tokio::sync::oneshot::Sender<PromptResult>,
        reap_sleep: &mut std::pin::Pin<&mut Sleep>,
    ) {
        let result = self.handle_prompt(text, options, reap_sleep).await;
        let _ = reply.send(result);
    }

    async fn prepare_prompt_options(
        &mut self,
        text: &str,
        options: SessionPromptOptions,
    ) -> Result<SessionPromptOptions, PromptResult> {
        match self.actor_config.call_fn.is_some() {
            true => Ok(options),
            false => self.prepare_durable_prompt(text, options).await,
        }
    }

    async fn prepare_durable_prompt(
        &mut self,
        text: &str,
        mut options: SessionPromptOptions,
    ) -> Result<SessionPromptOptions, PromptResult> {
        options.admitted = Some(match self.admit_prompt(text, &options).await {
            Ok(admitted) => admitted,
            Err(error) => return Err(self.reject_admission(error).await),
        });
        match options.attachment_refs.is_empty() {
            true => {}
            false => self.broadcast_attachment_metadata().await,
        }
        Ok(options)
    }

    async fn start_or_enqueue_prompt(
        &mut self,
        text: String,
        options: SessionPromptOptions,
        reap_sleep: &mut std::pin::Pin<&mut Sleep>,
    ) -> PromptResult {
        let message_id = options
            .admitted
            .as_ref()
            .map(|admitted| crate::ag_ui_sync::wire_message_id(admitted.user_msg_id()).to_string());
        match &self.active_run {
            Some(active_run) => enqueue_active_prompt(
                &mut self.pending,
                active_run,
                PendingPrompt { text, options },
                message_id,
            ),
            None => {
                self.start_accepted_prompt(text, options, message_id, reap_sleep)
                    .await
            }
        }
    }

    async fn start_accepted_prompt(
        &mut self,
        text: String,
        options: SessionPromptOptions,
        message_id: Option<String>,
        reap_sleep: &mut std::pin::Pin<&mut Sleep>,
    ) -> PromptResult {
        let run_id = self.start_run(text, options, reap_sleep).await;
        PromptResult::Accepted {
            run_id: run_id.to_string(),
            message_id,
        }
    }

    pub(super) async fn handle_unsubscribe(&mut self, reap_sleep: &mut std::pin::Pin<&mut Sleep>) {
        self.subscribers = self.subscribers.saturating_sub(1);
        self.release_unused_external_follow().await;
        if let (0, false) = (self.subscribers, self.is_running()) {
            self.arm_reap(reap_sleep)
        }
    }

    async fn release_unused_external_follow(&mut self) {
        if let (0, true, true) = (
            self.subscribers,
            self.following_external,
            self.pending.is_empty(),
        ) {
            self.release_external_follow().await
        }
    }

    async fn release_external_follow(&mut self) {
        // Dropping observation never sets the worker's abort signal.
        self.run_done_task = None;
        self.active_run = None;
        self.following_external = false;
        self.refresh_history_snapshot().await;
    }
}

fn enqueue_active_prompt(
    pending: &mut VecDeque<PendingPrompt>,
    active_run: &ActiveRun,
    prompt: PendingPrompt,
    message_id: Option<String>,
) -> PromptResult {
    // Test executors support same-turn injection. Real turns queue the
    // complete prompt for a fresh turn after completion.
    let run_id = active_run.run_id.clone();
    let injected = active_run
        .inject_tx
        .as_ref()
        .is_some_and(|tx| tx.try_send(prompt.text.clone()).is_ok());
    if !injected {
        pending.push_back(prompt);
    }
    PromptResult::Enqueued {
        run_id: run_id.to_string(),
        message_id,
    }
}
