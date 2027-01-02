// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a call adds to a streamed message.

use crate::rows::RowStatus;
use slack_morphism::prelude::*;
use url::Url;

/// Slack refuses a link without a text.
const LINK_TEXT: &str = "session";

pub enum Chunk<'a> {
    Text(&'a str),
    Row(RowUpdate),
    /// What stands above the message's rows.
    PlanTitle(&'a str),
}

/// What changes in a row. Slack replaces the title and the status, and appends the rest.
#[derive(Clone, Debug, PartialEq)]
pub struct RowUpdate {
    pub id: String,
    pub title: String,
    pub status: RowStatus,
    /// Only the new part.
    pub details: Option<String>,
    pub link: Option<String>,
}

pub(super) fn encode(chunks: &[Chunk<'_>]) -> Vec<SlackStreamChunk> {
    chunks.iter().map(encode_one).collect()
}

fn encode_one(chunk: &Chunk<'_>) -> SlackStreamChunk {
    match chunk {
        Chunk::Text(text) => SlackStreamChunk::MarkdownText {
            text: (*text).into(),
        },
        Chunk::PlanTitle(title) => SlackStreamChunk::PlanUpdate {
            title: (*title).into(),
        },
        Chunk::Row(row) => SlackStreamChunk::TaskUpdate {
            id: row.id.clone().into(),
            title: row.title.clone(),
            hide_title: None,
            icon: None,
            status: match row.status {
                RowStatus::Running => SlackTaskCardStatus::InProgress,
                RowStatus::Done => SlackTaskCardStatus::Complete,
                RowStatus::Failed => SlackTaskCardStatus::Error,
            },
            details: row.details.clone(),
            output: None,
            sources: row.link.as_deref().and_then(source).map(|it| vec![it]),
        },
    }
}

/// `None` for a link that isn't a URL. The row is worth showing without it.
fn source(link: &str) -> Option<SlackTaskCardSource> {
    let url = Url::parse(link).ok()?;
    Some(SlackUrlSourceElement::new(url, LINK_TEXT.into()).into())
}
