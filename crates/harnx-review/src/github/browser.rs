// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{credentials, Github, RepoContext, Secret};
use crate::{
    auth::BrowserActor,
    error::{Error, Result},
};
use harnx_github::Credential;
use serde::Deserialize;

impl Github {
    /// Caller identity comes only from GitHub's authenticated /user endpoint.
    pub async fn browser_user(&self, token: &Secret) -> Result<BrowserActor> {
        #[derive(Deserialize)]
        struct UserIdentity {
            id: u64,
            login: String,
        }
        let user: UserIdentity = self
            .get_with(
                self.api_url(&["user"]),
                &Credential::supplied(token.clone()),
            )
            .await?;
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
        let url = &self.api_url(&["repositories", &id.to_string()]);
        let supplied = credentials::supplied(token);
        let (identity, installation) = self
            .with_credential(
                supplied.as_ref(),
                RepoContext::ById(id),
                |credential| async move {
                    let identity: RepoIdentity = self.get_with(url.clone(), &credential).await?;
                    Ok((identity, credential.resolved_installation()))
                },
            )
            .await?;
        if identity.id != id {
            return Err(Error::forbidden());
        }
        let (owner, name) = identity
            .full_name
            .split_once('/')
            .ok_or_else(Error::upstream)?;
        let name = crate::model::RepoName::new(owner, name).map_err(|_| Error::upstream())?;
        if let Some(installation) = installation {
            // That installation's token just read this id under this name (checked above).
            self.bind_installation(id, &name, installation);
        }
        let repository = self.authorize_with_token(&name, reference, token).await?;
        if repository.id != id {
            return Err(Error::forbidden());
        }
        Ok(repository)
    }
}
