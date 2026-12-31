// SPDX-License-Identifier: MIT OR Apache-2.0

//! Tests that start their own nats-server.

mod inbox;
// The worker is wrapped in a shell script.
#[cfg(unix)]
mod local_worker;
mod prompt;
mod records;
mod service;
mod startup;
mod sync;
