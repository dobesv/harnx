// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a DM says, and to which agent.

use super::markup;
use crate::{
    inbox::DmEvent,
    records::ThreadRecord,
    route::{parse_route, Route},
};

const ONLY_FILES: &str = "I can't read files here yet. Please send your message as text.";
/// For a forwarded message, for example.
const NO_TEXT: &str = "I can only read text here. Please send your message as text.";

#[derive(Debug, PartialEq)]
pub(super) struct Message {
    pub agent: String,
    /// The prompt, which isn't blank.
    pub text: String,
}

/// Read a message in a thread with this record. The error is the answer to one without a prompt.
///
/// A prefix counts only in the message that starts the session, also when that one is handled
/// again.
pub(super) fn read(
    event: &DmEvent,
    record: Option<&ThreadRecord>,
    default_agent: &str,
) -> Result<Message, String> {
    let typed = markup::plain(&event.text);
    let route = match record {
        Some(record) if record.first_message != event.ts => Route::Default(&typed),
        _ => parse_route(&typed),
    };
    let (named, text) = match route {
        Route::Named { agent, text } => (Some(agent), text),
        Route::Default(text) => (None, text),
    };
    if text.trim().is_empty() {
        return Err(match named {
            Some(agent) => format!("Add your message after `harnx/{agent}:`."),
            None if event.has_files => ONLY_FILES.to_owned(),
            None => NO_TEXT.to_owned(),
        });
    }
    let recorded = record.map(|record| record.agent.as_str());
    Ok(Message {
        agent: recorded.or(named).unwrap_or(default_agent).to_owned(),
        text: text.to_owned(),
    })
}

/// The same for an agent that is missing and one that the person may not use, so that nobody can
/// find out which agents there are.
pub(super) fn no_agent(name: &str) -> String {
    format!("There's no agent called `{name}`, or you don't have access to it.")
}
