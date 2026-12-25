// SPDX-License-Identifier: MIT OR Apache-2.0

//! The session identity a call acts for, as the [`SessionHost`](super::host::SessionHost)
//! established it.

use crate::reviews::registrations::{Registration, Route};

/// The session a call acts for.
pub(crate) struct Caller {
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
