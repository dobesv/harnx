// SPDX-License-Identifier: MIT OR Apache-2.0

//! `POST .../submissions` and what browsers get of reviews that take submissions. Every scenario
//! runs on the NATS store and on the file store.

mod agents;
mod checks;
pub(crate) mod desk;
mod feedback;
mod limits;
mod loose_plan;
mod lost_write;
mod notices;
mod responses;
mod retries;
mod switched_off;
