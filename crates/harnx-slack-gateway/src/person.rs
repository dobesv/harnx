// SPDX-License-Identifier: MIT OR Apache-2.0

//! Who a Slack user is to harnx, and what they may use.

use anyhow::{Context, Result};
use harnx_core::{
    access_rules::{AccessRules, CallerView},
    user_aliases::UserAliases,
    user_principals::{from_resolved, UserPrincipals},
};
use harnx_runtime::nats_session_metadata::{session_properties, SessionMetadataStore};
use std::sync::Arc;

/// A Slack user, with everything `users.yaml` says about them.
pub struct Person {
    /// `slack:<team>:<user>`. The sessions they start belong to this ID.
    pub user_id: String,
    /// What a new session keeps about them. It may leave some out, so access isn't decided by it.
    pub principals: UserPrincipals,
    users: Vec<String>,
    groups: Vec<String>,
    roles: Vec<String>,
}

pub struct People {
    /// `None` lets everyone use everything.
    rules: Option<Arc<AccessRules>>,
    aliases: Option<Arc<UserAliases>>,
    metadata: SessionMetadataStore,
}

impl People {
    pub fn new(
        rules: Option<Arc<AccessRules>>,
        aliases: Option<Arc<UserAliases>>,
        metadata: SessionMetadataStore,
    ) -> Self {
        Self {
            rules,
            aliases,
            metadata,
        }
    }

    pub fn resolve(&self, team: &str, user: &str) -> Person {
        let user_id = format!("slack:{team}:{user}");
        let [users, groups, roles] = self.names(&user_id);
        Person {
            principals: from_resolved(Some(&user_id), Some(&users), &groups, &roles),
            user_id,
            users,
            groups,
            roles,
        }
    }

    /// Who the ID stands for, and their groups and roles.
    fn names(&self, user_id: &str) -> [Vec<String>; 3] {
        let Some(aliases) = &self.aliases else {
            return [vec![user_id.to_owned()], Vec::new(), Vec::new()];
        };
        let known = aliases.expand_caller(user_id);
        [known.as_slice(), known.groups(), known.roles()].map(<[String]>::to_vec)
    }

    /// Whether the person may start a session with the agent.
    pub fn may_start(&self, person: &Person, agent: &str) -> bool {
        self.allows(person, |rules, caller| {
            rules.can_create_session(agent, caller)
        })
    }

    /// Whether the person may use this session of the agent. It has to exist.
    pub async fn may_use(&self, person: &Person, agent: &str, storage_key: &str) -> Result<bool> {
        let session = self.metadata.get(storage_key).await?;
        let session = session.context("the session is gone")?;
        let properties = session_properties(&session.metadata)?;
        let owner = properties.text("user_id");
        Ok(self.allows(person, |rules, caller| {
            rules.can_access_session(agent, caller, owner)
        }))
    }

    fn allows(
        &self,
        person: &Person,
        check: impl FnOnce(&AccessRules, CallerView<'_>) -> bool,
    ) -> bool {
        let Some(rules) = &self.rules else {
            return true;
        };
        let [users, groups, roles] = [&person.users, &person.groups, &person.roles]
            .map(|names| names.iter().map(String::as_str).collect::<Vec<_>>());
        let caller = CallerView {
            users: &users,
            groups: &groups,
            roles: &roles,
        };
        check(rules, caller)
    }
}
