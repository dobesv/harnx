// SPDX-License-Identifier: MIT OR Apache-2.0

//! GitHub pull request tools for harnx sessions. The first feature is PR watching: the
//! `watch` module reads a pull request with conditional REST requests, works out what is
//! new since the last poll and renders it as one prompt for the watching session.
//!
//! `pr_ref` (which pull request a tool call names) and `credentials` (which GitHub
//! credentials the server uses) are shared by every tool in the server. `tools` is the
//! `github_pr` toolset, `poller` delivers what changed to watching sessions, `webhook`
//! receives GitHub deliveries that pull matching watches' next poll forward, and
//! `server` wires them up for the binary.

pub mod cli;
pub mod config;
pub mod credentials;
pub mod metrics;
pub mod poller;
pub mod pr_ref;
pub mod server;
pub mod tools;
pub mod watch;
pub mod webhook;
