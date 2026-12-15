// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{Github, RepoContext};
use crate::model::{PrLinks, PullRequest, Repository};
use serde::Deserialize;
use url::Url;

impl Github {
    pub async fn pr_links(
        &self,
        repo: &Repository,
        base: Option<&str>,
        head: Option<&str>,
        remote_matches: bool,
    ) -> PrLinks {
        let (Some(base), Some(head)) = (base, head) else {
            return PrLinks::default();
        };
        #[derive(Deserialize)]
        struct Identity {
            id: u64,
        }
        #[derive(Deserialize)]
        struct Base {
            repo: Identity,
        }
        #[derive(Deserialize)]
        struct Pr {
            number: u64,
            state: String,
            base: Base,
        }
        let mut url = self.api_url(&["repos", &repo.name.owner, &repo.name.name, "pulls"]);
        url.query_pairs_mut()
            .append_pair("state", "all")
            .append_pair("head", &format!("{}:{head}", repo.name.owner))
            .append_pair("base", base)
            .append_pair("per_page", "1");
        match self
            .get::<Vec<Pr>>(url, RepoContext::Repository(repo), None)
            .await
        {
            Ok(prs) if prs.iter().all(|pr| pr.base.repo.id == repo.id) => {
                let pull_request = prs.first().map(|pr| PullRequest {
                    number: pr.number,
                    state: pr.state.clone(),
                    url: format!(
                        "https://github.com/{}/pull/{}",
                        repo.name.full_name(),
                        pr.number
                    ),
                });
                let open_url = if pull_request.is_none() && remote_matches {
                    open_pr_url(repo, base, head)
                } else {
                    None
                };
                PrLinks {
                    pull_request,
                    open_url,
                    unavailable: false,
                }
            }
            _ => PrLinks {
                unavailable: true,
                ..PrLinks::default()
            },
        }
    }
}

fn open_pr_url(repo: &Repository, base: &str, head: &str) -> Option<String> {
    let mut url = Url::parse("https://github.com/").ok()?;
    url.path_segments_mut().ok()?.extend([
        repo.name.owner.as_str(),
        repo.name.name.as_str(),
        "compare",
        &format!("{base}...{head}"),
    ]);
    url.query_pairs_mut().append_pair("expand", "1");
    Some(url.into())
}
