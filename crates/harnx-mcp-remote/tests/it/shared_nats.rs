//! Default (shared NATS) mode: the real binary registers one global tool
//! server on a real NATS broker in front of a mock Streamable-HTTP upstream.

pub(crate) mod fixture;
pub(crate) mod upstream;

mod auth_modes;
mod catalog;
mod lifecycle;
mod patches;
mod scenario;
mod secrecy;
mod startup_retry;
