// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::{limits, secret::Secret};
use chrono::{DateTime, Utc};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};

pub(crate) struct CachedToken {
    pub(crate) value: Secret,
    pub(crate) expires: DateTime<Utc>,
}

type TokenSlot = Arc<tokio::sync::Mutex<Option<CachedToken>>>;

/// One slot per installation id. Holding the slot's lock while minting makes concurrent
/// refreshes of the same installation share one request.
#[derive(Default)]
pub(crate) struct TokenSlots {
    slots: Mutex<HashMap<u64, TokenSlot>>,
}

impl TokenSlots {
    pub(crate) fn slot(&self, installation: u64) -> TokenSlot {
        // A panic while holding this lock can't leave the map half-updated.
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        if !slots.contains_key(&installation) && slots.len() >= limits::APP_TOKEN_SLOTS {
            prune_idle_slots(&mut slots);
        }
        slots.entry(installation).or_default().clone()
    }
}

/// Drop slots nobody holds whose token would be re-minted anyway. A slot that's cloned
/// elsewhere (or locked, which implies a clone) is kept so single-flight minting holds;
/// the map lock stops new clones while this runs. Once the map reaches the prune threshold,
/// insertion reclaims slots with no holder and no reusable token (missing or inside the
/// refresh window). Insertion proceeds even if no slots are reclaimed.
fn prune_idle_slots(slots: &mut HashMap<u64, TokenSlot>) {
    let usable_after = Utc::now() + chrono::Duration::seconds(limits::APP_TOKEN_REFRESH_SECONDS);
    slots.retain(|_, slot| {
        Arc::strong_count(slot) > 1
            || slot.try_lock().map_or(true, |cached| {
                cached
                    .as_ref()
                    .is_some_and(|token| token.expires > usable_after)
            })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(expires_in: chrono::Duration) -> Option<CachedToken> {
        Some(CachedToken {
            value: Secret::new("ghs_test".into()).unwrap(),
            expires: Utc::now() + expires_in,
        })
    }

    #[test]
    fn a_full_token_map_drops_idle_slots_with_expired_tokens() {
        let slots = TokenSlots::default();
        let cap = limits::APP_TOKEN_SLOTS as u64;
        for installation in 0..cap {
            let expires_in = match installation {
                1 => chrono::Duration::hours(1),
                // Inside the refresh window: would be re-minted, so it's idle too.
                2 => chrono::Duration::minutes(1),
                _ => chrono::Duration::hours(-1),
            };
            *slots.slot(installation).try_lock().unwrap() = token(expires_in);
        }
        let in_use = slots.slot(0);
        *slots.slot(3).try_lock().unwrap() = None;

        slots.slot(cap);
        let mut kept: Vec<u64> = slots.slots.lock().unwrap().keys().copied().collect();
        kept.sort_unstable();
        assert_eq!(kept, [0, 1, cap], "kept the held slot and the live token");
        drop(in_use);
    }
}
