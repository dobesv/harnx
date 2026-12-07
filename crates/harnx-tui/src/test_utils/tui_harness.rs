//! Test harness for TUI rendering tests using ratatui::TestBackend.
//!
//! This module provides [`TuiTestHarness`] which allows testing TUI rendering
//! without a real terminal. It uses [`ratatui::backend::TestBackend`] to capture
//! rendered output.

use crate::types::Tui;
use harnx_runtime::config::{Config, GlobalConfig};
use harnx_runtime::test_utils::SyncHarness;

use harnx_runtime::config::ConfigLock;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use std::sync::Arc;

/// A test harness for TUI rendering tests.
///
/// This harness creates a TUI with a [`TestBackend`] that captures rendered
/// output to an in-memory buffer. The rendered output can be inspected for
/// assertions or snapshot testing.
///
/// # Example
///
/// ```ignore
/// use crate::test_utils::TuiTestHarness;
///
/// #[tokio::test]
/// async fn test_basic_render() {
///     let mut harness = TuiTestHarness::new().await;
///     harness.render();
///     let output = harness.screen_contents();
///     assert!(output.contains("some expected text"));
/// }
/// ```
pub struct TuiTestHarness {
    tui: Tui,
    pub(crate) terminal: Terminal<TestBackend>,
    sync: SyncHarness,
}

impl TuiTestHarness {
    /// Create a new test harness with default configuration.
    pub async fn new() -> Self {
        Self::with_size(80, 24).await
    }

    /// Create a new test harness with a specific terminal size.
    pub async fn with_size(width: u16, height: u16) -> Self {
        let config = Self::create_test_config();
        Self::with_config_and_size(config, width, height).await
    }

    /// Create a test harness with a specific configuration.
    pub async fn with_config(config: GlobalConfig) -> Self {
        Self::with_config_and_size(config, 80, 24).await
    }

    pub(crate) async fn with_config_and_size(
        config: GlobalConfig,
        width: u16,
        height: u16,
    ) -> Self {
        let tui = Tui::init(&config).await.unwrap();

        let backend = TestBackend::new(width, height);
        let terminal = Terminal::new(backend).unwrap();

        Self {
            tui,
            terminal,
            sync: SyncHarness::new(),
        }
    }

    fn create_test_config() -> GlobalConfig {
        Arc::new(ConfigLock::new(Config::default()))
    }

    /// Get the current screen contents as a string.
    pub fn screen_contents(&self) -> String {
        let buffer = self.terminal.backend().buffer();

        let mut contents = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                let cell = &buffer[(x, y)];
                contents.push_str(cell.symbol());
            }
            if y < buffer.area.height - 1 {
                contents.push('\n');
            }
        }
        contents
    }

    /// Screen contents with a one-column gutter marking highlighted rows:
    /// `▌` before each row holding a reversed-style cell, a space before
    /// the others. Lets a text snapshot show which rows a selection covers.
    // qual:test_helper
    pub fn screen_contents_marking_highlight(&self) -> String {
        let buffer = self.terminal.backend().buffer();
        let width = buffer.area.width;
        self.screen_contents()
            .lines()
            .enumerate()
            .map(|(y, line)| {
                let highlighted = (0..width).any(|x| {
                    buffer[(x, y as u16)]
                        .style()
                        .add_modifier
                        .contains(ratatui::style::Modifier::REVERSED)
                });
                format!("{}{line}", if highlighted { '▌' } else { ' ' })
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Render the TUI to the test backend.
    pub fn render(&mut self) {
        let _ = self.terminal.draw(|frame| self.tui.draw(frame));
    }

    /// Get a reference to the underlying TUI for direct manipulation.
    pub fn tui(&mut self) -> &mut Tui {
        &mut self.tui
    }

    /// Get a reference to the sync harness for wait conditions.
    pub fn sync(&self) -> &SyncHarness {
        &self.sync
    }

    /// Drain any remaining events and allow the spawned prompt task to finish.
    ///
    /// Disconnects the global AgentEvent sink first so stale spawned tasks
    /// can't inject events into the next test's Tui, then drains remaining
    /// events from the channel.
    pub async fn drain_and_settle(&mut self) -> anyhow::Result<()> {
        // Disconnect the global AgentEvent sink first. Any stale spawned
        // task emitting an AgentEvent after this will find no sink
        // instead of injecting events into the next test's Tui.
        harnx_core::sink::clear_agent_event_sink();

        // Drain any events already in the channel
        let mut quiet_count = 0;
        while quiet_count < 3 {
            let mut drained_any = false;
            while let Ok(event) = self.tui.event_rx.try_recv() {
                self.tui.handle_tui_event(event).await?;
                drained_any = true;
            }
            if drained_any {
                quiet_count = 0;
            } else {
                quiet_count += 1;
            }
            tokio::task::yield_now().await;
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        Ok(())
    }

    /// Process events and wait until screen contains expected text.
    ///
    /// This helper drains pending TUI events on each poll iteration, so that
    /// events arriving asynchronously (e.g. from a spawned prompt task) are
    /// processed into transcript entries before checking screen contents.
    pub async fn wait_until_screen_contains(
        &mut self,
        expected: &str,
        timeout_duration: std::time::Duration,
    ) -> anyhow::Result<()> {
        let expected = expected.to_string();
        let deadline = tokio::time::Instant::now() + timeout_duration;

        loop {
            if tokio::time::Instant::now() >= deadline {
                return Err(anyhow::anyhow!(
                    "timed out waiting for screen to contain {:?}",
                    expected
                ));
            }

            // Drain any pending events so they get processed into the transcript
            while let Ok(event) = self.tui.event_rx.try_recv() {
                self.tui.handle_tui_event(event).await?;
            }

            self.render();
            if self.screen_contents().contains(&expected) {
                return Ok(());
            }

            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use insta::assert_snapshot;

    #[tokio::test]
    async fn harness_renders_initial_screen() {
        let mut harness = TuiTestHarness::new().await;
        harness.render();
        let contents = harness.screen_contents();
        assert!(
            contents.contains("Input"),
            "Initial screen should contain the Input area"
        );
    }

    #[tokio::test]
    async fn screen_contents_snapshot() {
        let mut harness = TuiTestHarness::with_size(40, 10).await;
        harness.render();
        let contents = harness.screen_contents();
        // Normalize: trim trailing whitespace and mask the harnx version so
        // the snapshot stays stable across releases.
        let trimmed: String = contents
            .lines()
            .map(|line| line.trim_end())
            .collect::<Vec<_>>()
            .join("\n");
        let re = fancy_regex::Regex::new(r"harnx \d+\.\d+\.\d+(?:[-+][\w.-]*)?").unwrap();
        let normalized = re.replace_all(&trimmed, "harnx [VERSION]").into_owned();
        insta::with_settings!({
            description => "Basic TUI render test"
        }, {
            assert_snapshot!("screen_contents_snapshot", normalized);
        });
    }
}
