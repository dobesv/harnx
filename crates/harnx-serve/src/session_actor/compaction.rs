use super::*;
use harnx_runtime::nats_session::CompactSubmit;

impl SessionActor {
    /// Handle a manual compaction request from the frontend.
    ///
    /// This submits the durable `CompactRequest` entry and announces it to
    /// workers via `ControlCommand::Compact` + `SessionActivate`. The actual
    /// compaction runs inside a worker that picks up the request.
    pub(super) async fn answer_compact(
        &self,
        reply: tokio::sync::oneshot::Sender<Result<CompactSubmit, String>>,
    ) {
        let result = self.submit_compaction().await;
        let _ = reply.send(result);
    }

    /// Submit a compaction request via the frontend session.
    ///
    /// The actor is a frontend context — it must submit the durable request +
    /// activation, NOT compact locally. The worker picks this up and runs
    /// the actual compaction.
    // qual:allow(iosp) — Local observer controls pin before submission; remote compatibility controls retain their existing reader.
    async fn submit_compaction(&self) -> Result<CompactSubmit, String> {
        // Injected test executor runs in-process: no NATS session.
        // Return a simulated response.
        if self.actor_config.call_fn.is_some() {
            return Ok(CompactSubmit::Submitted {
                compaction_id: uuid::Uuid::new_v4().to_string(),
            });
        }

        let session = self
            .control_session()
            .await
            .map_err(compaction_control_error)?
            .ok_or_else(|| "session not found".to_string())?;
        let session = session
            .with_observer_reads_pinned(self.observer.as_ref().map(|read| read.replay.cut()))
            .await
            .map_err(compaction_control_error)?
            // Interrupts skip the worker lock on purpose; a compaction needs
            // the worker, so it waits for one like a prompt does.
            .with_worker_route(
                &self.actor_config.local_worker,
                harnx_runtime::utils::create_abort_signal(),
            )
            .await
            .map_err(compaction_control_error)?;
        session
            .with_external_admission()
            .request_compaction(Some("web".to_string()))
            .await
            .map_err(compaction_control_error)
    }
}

fn compaction_control_error(error: anyhow::Error) -> String {
    format!("{error:#}")
}

// Runs a real local worker, which is Unix-only like the other worker tests.
#[cfg(test)]
#[cfg(unix)]
mod tests;
