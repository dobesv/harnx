// SPDX-License-Identifier: MIT OR Apache-2.0

//! The session identity a call acts for, taken from the worker's attestation.

use crate::reviews::registrations::{Registration, Route};
use harnx_toolset::{ToolInvocationContext, ToolInvokeError};

const MAX_ID_BYTES: usize = 128;

/// The session the worker attested for this call.
pub(super) struct Caller {
    pub storage_key: String,
    pub session_id: String,
    pub agent: Option<String>,
}

impl Caller {
    /// The registration row linking this session to a review generation.
    pub(super) fn into_registration(
        self,
        cluster: String,
        route: Route,
        generation: String,
        session_created_at: chrono::DateTime<chrono::Utc>,
    ) -> Registration {
        Registration {
            v: 1,
            storage_key: self.storage_key,
            session_id: self.session_id,
            agent: self.agent,
            cluster,
            route,
            generation,
            session_created_at,
            registered_at: chrono::Utc::now().to_rfc3339(),
        }
    }
}

/// Machine author name for replies: `harnx.<agent>.<session id>`, limited to the characters
/// and length machine principals allow.
pub(super) fn principal(caller: &Caller) -> String {
    let agent = caller.agent.as_deref().unwrap_or("session");
    let raw = format!("harnx.{agent}.{}", caller.session_id);
    raw.chars()
        .map(|c| match c {
            '/' => '.',
            c if c.is_ascii_alphanumeric() || "_.-".contains(c) => c,
            _ => '-',
        })
        .take(MAX_ID_BYTES)
        .collect()
}

pub(super) fn caller(
    context: &ToolInvocationContext,
) -> std::result::Result<Caller, ToolInvokeError> {
    let unattested = || {
        ToolInvokeError::Recoverable(
            "session_unattested: reviews tools need the calling harnx session; call them from a harnx agent turn".into(),
        )
    };
    let storage_key = context
        .invoking_session_id
        .clone()
        .filter(|key| {
            !key.is_empty()
                && key.len() <= MAX_ID_BYTES
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        .ok_or_else(unattested)?;
    let session = context.invoking_session.clone().ok_or_else(unattested)?;
    Ok(Caller {
        storage_key,
        session_id: session.session_id,
        agent: session.agent,
    })
}
