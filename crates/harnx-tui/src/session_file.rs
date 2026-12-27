//! `--session-file`: tells the program that started the TUI which session is
//! open, so it can open that session again.
use anyhow::{Context, Result};
use harnx_runtime::config::GlobalConfig;
use serde::Serialize;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct OpenSession {
    /// As `--agent` takes it; null for a session without a named agent.
    agent: Option<String>,
    session_id: String,
}

pub(crate) struct SessionFile {
    path: PathBuf,
    last: Option<OpenSession>,
}

impl SessionFile {
    pub(crate) fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            last: None,
        }
    }

    /// Record the session that `config` has open. While it has none, the file
    /// keeps the last one.
    pub(crate) fn follow(&mut self, config: &GlobalConfig) {
        let config = config.read();
        let Some(session) = config.session.as_ref() else {
            return;
        };
        let session = OpenSession {
            agent: config.active_agent_ref(),
            session_id: session.id().to_string(),
        };
        drop(config);
        let updated = self
            .update(session)
            .with_context(|| format!("can't write the session file {}", self.path.display()));
        if let Err(error) = updated {
            log::warn!("{error:#}");
        }
    }

    /// Record a session unless it was the last one. A failed write isn't
    /// repeated: this runs on every tick, and the path won't get better.
    fn update(&mut self, session: OpenSession) -> Result<()> {
        if self.last.as_ref() == Some(&session) {
            return Ok(());
        }
        let written = replace_file(&self.path, &serde_json::to_vec(&session)?);
        self.last = Some(session);
        written
    }
}

/// Replace the file in one step, so a reader never sees half of it.
fn replace_file(path: &Path, content: &[u8]) -> Result<()> {
    let folder = match path.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    };
    let mut draft = tempfile::NamedTempFile::new_in(folder)?;
    draft.write_all(content)?;
    draft.persist(path)?;
    Ok(())
}
