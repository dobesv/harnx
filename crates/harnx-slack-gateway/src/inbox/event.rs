// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the gateway keeps of a DM.

use crate::slack::ThreadRef;
use serde::{de::IgnoredAny, Deserialize, Serialize};
use slack_morphism::prelude::SlackPushEventCallback;

/// A message a person sent to the app.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DmEvent {
    pub event_id: String,
    pub team: String,
    pub user: String,
    pub thread: ThreadRef,
    pub ts: String,
    /// As Slack sent it, with its markup and escapes.
    pub text: String,
    pub has_files: bool,
}

/// The parts of a message event the gateway uses. They are optional so that a missing one can be
/// told from a message that isn't for the gateway.
#[derive(Deserialize)]
struct Message {
    channel_type: Option<String>,
    subtype: Option<String>,
    bot_id: Option<String>,
    channel: Option<String>,
    user: Option<String>,
    ts: Option<String>,
    thread_ts: Option<String>,
    text: Option<String>,
    files: Option<Vec<IgnoredAny>>,
}

impl Message {
    /// Whether a person wrote this in a DM. Edits, deletions and notices have other subtypes.
    fn is_dm(&self) -> bool {
        self.channel_type.as_deref() == Some("im")
            && self.bot_id.is_none()
            && matches!(
                self.subtype.as_deref(),
                None | Some("file_share" | "thread_broadcast" | "me_message")
            )
    }

    /// `None` when there is nobody to act for or no thread to answer in.
    fn into_dm(self, event_id: String, team: String) -> Option<DmEvent> {
        let present = |id: &String| !id.is_empty();
        let ts = self.ts.filter(present)?;
        Some(DmEvent {
            event_id,
            team: Some(team).filter(present)?,
            user: self.user.filter(present)?,
            thread: ThreadRef {
                channel: self.channel.filter(present)?,
                ts: self.thread_ts.filter(present).unwrap_or_else(|| ts.clone()),
            },
            ts,
            text: self.text.unwrap_or_default(),
            // The library can have dropped the files.
            has_files: self.subtype.as_deref() == Some("file_share")
                || self.files.is_some_and(|files| !files.is_empty()),
        })
    }
}

/// The DM in an event, or `None` when the event isn't one the gateway answers.
pub fn dm_from_push(event: &SlackPushEventCallback) -> Option<DmEvent> {
    let event_id = event.event_id.to_string();
    // Goes through JSON because the library doesn't know every kind of event.
    let body = serde_json::to_value(&event.event).ok()?;
    if body["type"] != "message" {
        return None;
    }
    let Ok(message) = serde_json::from_value::<Message>(body) else {
        log::warn!("ignoring the unreadable Slack message {event_id}");
        return None;
    };
    if !message.is_dm() {
        return None;
    }
    let dm = message.into_dm(event_id.clone(), event.team_id.to_string());
    if dm.is_none() {
        log::warn!("dropping the Slack DM {event_id}, which lacks a user, team, channel or time");
    }
    dm
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use slack_morphism::prelude::SlackEventCallbackBody;

    /// An event with this body from the team `T1`.
    fn push(body: Value) -> SlackPushEventCallback {
        serde_json::from_value(json!({
            "team_id": "T1",
            "api_app_id": "A1",
            "event_id": "E1",
            "event_time": 1_800_000_000,
            "event": body,
        }))
        .unwrap()
    }

    /// A plain DM with these fields added, or removed where the value is null.
    fn dm_with(fields: Value) -> SlackPushEventCallback {
        let mut body = json!({
            "type": "message",
            "channel": "D1",
            "channel_type": "im",
            "user": "U1",
            "ts": "1700000000.000100",
            "text": "hello",
        });
        let body_fields = body.as_object_mut().unwrap();
        for (name, value) in fields.as_object().unwrap() {
            body_fields.insert(name.clone(), value.clone());
        }
        body_fields.retain(|_, value| !value.is_null());
        push(body)
    }

    fn expected() -> DmEvent {
        DmEvent {
            event_id: "E1".into(),
            team: "T1".into(),
            user: "U1".into(),
            thread: ThreadRef {
                channel: "D1".into(),
                ts: "1700000000.000100".into(),
            },
            ts: "1700000000.000100".into(),
            text: "hello".into(),
            has_files: false,
        }
    }

    #[test]
    fn a_dm_becomes_an_event() {
        let reply = DmEvent {
            thread: ThreadRef {
                channel: "D1".into(),
                ts: "1600000000.000100".into(),
            },
            ..expected()
        };
        let with_file = DmEvent {
            has_files: true,
            ..expected()
        };
        let file = json!([{ "id": "F1" }]);
        // The library can't read this address and then gives up on the text too.
        let odd_file = json!([{ "id": "F1", "url_private": "" }]);
        for (fields, wanted) in [
            (json!({}), expected()),
            (json!({ "thread_ts": "1600000000.000100" }), reply.clone()),
            (json!({ "thread_ts": "" }), expected()),
            (json!({ "subtype": "me_message" }), expected()),
            (
                json!({ "subtype": "thread_broadcast", "thread_ts": "1600000000.000100" }),
                reply,
            ),
            (
                json!({ "subtype": "file_share", "files": file }),
                with_file.clone(),
            ),
            (
                json!({ "subtype": "file_share", "files": odd_file }),
                DmEvent {
                    text: String::new(),
                    ..with_file
                },
            ),
        ] {
            assert_eq!(
                dm_from_push(&dm_with(fields.clone())),
                Some(wanted),
                "{fields}"
            );
        }
    }

    /// The library passes on what it can't read as it came.
    #[test]
    fn a_dm_the_library_cannot_read_becomes_an_event_too() {
        let event = dm_with(json!({ "user_profile": { "real_name": 7 } }));
        assert!(matches!(event.event, SlackEventCallbackBody::Unknown(_)));
        assert_eq!(dm_from_push(&event), Some(expected()));
    }

    #[test]
    fn other_events_are_ignored() {
        for fields in [
            json!({ "bot_id": "B1" }),
            json!({ "subtype": "bot_message" }),
            json!({ "subtype": "message_changed", "user": null, "text": null }),
            json!({ "subtype": "message_deleted", "user": null, "text": null }),
            json!({ "subtype": "invented_later" }),
            json!({ "channel_type": "channel" }),
            json!({ "channel_type": "mpim" }),
            json!({ "channel_type": null }),
            json!({ "user": null }),
            json!({ "user": "" }),
            json!({ "channel": null }),
            json!({ "ts": "" }),
        ] {
            assert_eq!(dm_from_push(&dm_with(fields.clone())), None, "{fields}");
        }
        for body in [
            json!({ "type": "invented_later", "text": "hello" }),
            json!({ "type": "app_home_opened", "user": "U1", "channel": "D1" }),
            json!("not an object"),
        ] {
            assert_eq!(dm_from_push(&push(body.clone())), None, "{body}");
        }
        let mut no_team = dm_with(json!({}));
        no_team.team_id = "".into();
        assert_eq!(dm_from_push(&no_team), None);
    }
}
