// SPDX-License-Identifier: MIT OR Apache-2.0

//! Local mode's access: one harnx-review process per harnx session, started as a tool server.
//!
//! The process binds a loopback port (often `127.0.0.1:0`) and uses the bound address as its
//! public base. The browser acts as the GitHub user who owns the service token, so there is no
//! OAuth; the token is read once at startup and its owner is resolved in the background.
//! Reviews live in the session's NATS (from `HARNX_NATS_*`), so a later instance on another port
//! still finds them. Startup itself is [`crate::runtime::Runtime::start`], shared with OAuth mode.

mod access;

pub use access::{Identity, LocalAccess, RequestGuard};

fn random_hex() -> crate::error::Result<String> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| crate::error::Error::internal())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
