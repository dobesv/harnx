// SPDX-License-Identifier: MIT OR Apache-2.0

//! GitHub REST client core shared by harnx servers: PAT and App credentials with
//! per-repository installation lookup, a send boundary with rate-limit classification,
//! conditional requests and a pluggable request policy.
//!
//! ```no_run
//! # async fn demo() -> anyhow::Result<()> {
//! use harnx_github::{ApiBase, Backend, ClientOptions, Github, GithubRequest, RepoContext, RequestOptions};
//!
//! let options = ClientOptions {
//!     api: ApiBase::from_url_str("http://ghproxy.internal/")?,
//!     follow_redirects: false,
//!     ..ClientOptions::default()
//! };
//! let github = Github::new(Backend::Pat(None), options)?;
//! let repo = RepoContext::ByName { owner: "octo", name: "hello" };
//! let credential = github.scoped_credential(repo).await?;
//! let url = github.api_url(&["repos", "octo", "hello", "pulls", "1"]);
//! let mut request = GithubRequest::new(reqwest::Method::GET, url);
//! request.options = RequestOptions {
//!     max_body_bytes: Some(8 << 20),
//!     ..RequestOptions::if_none_match("\"abc\"")?
//! };
//! let response = github.send_with(&credential, request).await?;
//! if !response.is_not_modified() {
//!     println!("new ETag {:?}", response.etag());
//! }
//! # Ok(()) }
//! ```

mod base;
mod client;
mod credentials;
mod error;
mod installations;
mod limits;
mod policy;
mod rate_limit;
mod retry;
mod secret;
mod transport;

pub use base::ApiBase;
pub use client::{ClientOptions, Github};
pub use credentials::Backend;
pub use error::{Error, Result};
pub use installations::{Credential, RepoContext};
pub use limits::DEFAULT_MAX_BODY_BYTES;
pub use policy::{Bucket, NoopPolicy, Paused, RequestPolicy, ResponseRate};
pub use rate_limit::{RateLimit, Throttle, WaitSource, DEFAULT_RETRY_SECONDS};
pub use retry::RetryableError;
pub use secret::{read_token_file, Secret};
pub use transport::{GithubRequest, GithubResponse, RequestOptions};
