// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{Github, Secret};
use crate::{
    auth::BrowserActor,
    error::{Error, Result},
};
use serde::Deserialize;

impl Github {
    /// Caller identity comes only from GitHub's authenticated /user endpoint.
    pub async fn browser_user(&self, token: &Secret) -> Result<BrowserActor> {
        #[derive(Deserialize)]
        struct UserIdentity {
            id: u64,
            login: String,
        }
        let user: UserIdentity = self.get(self.api_url(&["user"]), Some(token)).await?;
        if user.id == 0
            || user.login.is_empty()
            || user.login.len() > crate::policy::GITHUB_LOGIN_BYTES
        {
            return Err(Error::upstream());
        }
        Ok(BrowserActor {
            github_user_id: user.id,
            login: user.login,
        })
    }
}

impl Github {
    /// Immutable-id lookup keeps retained reviews accessible after rename/transfer and old-name reuse.
    pub async fn authorize_id_with_token(
        &self,
        id: u64,
        reference: Option<&str>,
        token: Option<&Secret>,
    ) -> Result<crate::model::Repository> {
        if id == 0 {
            return Err(Error::invalid("repository id must be positive"));
        }
        #[derive(Deserialize)]
        struct RepoIdentity {
            id: u64,
            full_name: String,
        }
        let identity: RepoIdentity = self
            .get(self.api_url(&["repositories", &id.to_string()]), token)
            .await?;
        if identity.id != id {
            return Err(Error::forbidden());
        }
        let (owner, name) = identity
            .full_name
            .split_once('/')
            .ok_or_else(Error::upstream)?;
        let name = crate::model::RepoName::new(owner, name).map_err(|_| Error::upstream())?;
        let repository = self.authorize_with_token(&name, reference, token).await?;
        if repository.id != id {
            return Err(Error::forbidden());
        }
        Ok(repository)
    }
}
