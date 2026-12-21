// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{login_required, Auth, VerifiedBrowser};
use crate::error::Result;
use axum::http::HeaderMap;

impl Auth {
    /// The OAuth auth layer's check for one request, run once before routing. Protected routes
    /// get the verified browser. Other mutations (logout) need a live session, the origin and
    /// the CSRF token, but not a usable access token.
    pub(crate) async fn check_request(
        &self,
        mutation: bool,
        protected: bool,
        headers: &HeaderMap,
    ) -> Result<Option<VerifiedBrowser>> {
        if protected {
            return self.verify(headers, mutation).await.map(Some);
        }
        if mutation {
            check_mutation(self, headers).await?;
        }
        Ok(None)
    }
}

async fn check_mutation(auth: &Auth, headers: &HeaderMap) -> Result<()> {
    auth.check_origin(headers)?;
    let key = auth.session_key(headers)?;
    let session = auth
        .storage
        .sessions
        .read::<super::session::BrowserSession>(&key)
        .await?
        .ok_or_else(login_required)?;
    // Logout must work even after access-token expiry or an ambiguous refresh.
    if session.value.expires <= chrono::Utc::now() {
        return Err(login_required());
    }
    auth.check_csrf(headers, &session.value)
}
