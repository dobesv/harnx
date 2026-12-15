//! The production [`ServerLauncher`], which runs real tool-server processes.

use super::super::tool_supervisor::{ToolServerStartConfig, ToolServerSupervisor};
use super::ServerLauncher;
use crate::config::ToolServerConfig;
use async_trait::async_trait;
use std::collections::HashMap;
use tokio::sync::Mutex;

/// Production [`ServerLauncher`]: wraps [`ToolServerSupervisor`]. `stop`
/// explicitly calls `ToolServerSupervisor::shutdown` rather than relying on a
/// bare drop, so the child's registration and any co-located hook
/// registrations are actually removed before the process is gone.
pub struct SupervisorLauncher {
    start: ToolServerStartConfig,
    running: Mutex<HashMap<String, ToolServerSupervisor>>,
}

impl SupervisorLauncher {
    pub fn new(start: ToolServerStartConfig) -> Self {
        Self {
            start,
            running: Mutex::new(HashMap::new()),
        }
    }
}

#[async_trait]
impl ServerLauncher for SupervisorLauncher {
    async fn start(&self, server: &ToolServerConfig) -> anyhow::Result<()> {
        let supervisor =
            ToolServerSupervisor::start_local(self.start.clone(), std::slice::from_ref(server))
                .await?;
        // `start_local` treats a server that never registers as a soft
        // failure (it logs and returns `Ok` with the server recorded as
        // unregistered) so a batch of many servers isn't all-or-nothing. That
        // collapsing is wrong here: the reconciler needs to know this one
        // server failed so it doesn't count it as running.
        let unregistered = supervisor.unregistered_servers();
        if !unregistered.is_empty() {
            // Dropping the supervisor kills whatever child it did spawn.
            anyhow::bail!(
                "tool server '{}' did not register: {}",
                server.name,
                unregistered.join(", ")
            );
        }
        self.running
            .lock()
            .await
            .insert(server.name.clone(), supervisor);
        Ok(())
    }

    async fn stop(&self, config_name: &str) {
        // `shutdown` (not a bare drop) is what actually deregisters: it waits
        // for each child to exit and lets its monitor's own exit path remove
        // the tool registration, then shuts down co-located hook supervisors,
        // which have no `Drop` at all.
        // Drop the map lock before shutdown so unrelated starts/stops don't
        // wait behind this child's exit and deregistration.
        let supervisor = self.running.lock().await.remove(config_name);
        if let Some(supervisor) = supervisor {
            supervisor.shutdown().await;
        }
    }
}
