//! Building and reloading test sessions from captured log entries, the way a
//! worker restart rebuilds a session from its log.

use crate::config::session::{self, Session};
use crate::config::session_persistence::SessionAppendSink;
use crate::config::{Config, GlobalConfig};
use harnx_core::session::SessionLogEntry;
use std::sync::Arc;

/// A session named `name` replayed from `entries`, with `instructions` as its
/// agent instructions and its appends going to `sink`.
pub(crate) fn replayed_session(
    config: &Config,
    name: &str,
    instructions: &str,
    entries: &[(usize, SessionLogEntry)],
    sink: Arc<dyn SessionAppendSink>,
) -> Session {
    let mut base = session::new(config, name, None).unwrap();
    base.agent_instructions = instructions.into();
    let mut replayed =
        session::replay_nats_entries_into_session(entries, name, base, false).unwrap();
    // `runtime` holds the sink as `Arc<dyn Any>` around an
    // `Arc<dyn SessionAppendSink>`, which is what persistence downcasts to.
    replayed.runtime = Some(Arc::new(sink));
    replayed
}

/// Replace `config`'s session with a fresh replay of `entries`, keeping its
/// id, agent instructions and append sink.
pub(crate) fn reload_session(
    config: &GlobalConfig,
    name: &str,
    entries: &[(usize, SessionLogEntry)],
) {
    let base = {
        let guard = config.read();
        let previous = guard.session.as_ref().unwrap();
        let mut base = session::new(&guard, name, None).unwrap();
        base.id = previous.id.clone();
        base.agent_instructions = previous.agent_instructions.clone();
        base.runtime = previous.runtime.clone();
        base
    };
    let loaded = session::replay_nats_entries_into_session(entries, name, base, false).unwrap();
    config.write().session = Some(loaded);
}
