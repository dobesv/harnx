// SPDX-License-Identifier: MIT OR Apache-2.0

//! The Slack Web API calls the gateway makes.

use super::{
    chunk::{encode, Chunk},
    SlackFailure, ThreadRef,
};
use crate::{cli::Settings, metrics};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use slack_morphism::{errors::SlackClientError, prelude::*};
use std::{future::Future, sync::Arc, time::Duration};

type ClientResult<T> = Result<T, SlackClientError>;

const CALL_TIMEOUT: Duration = Duration::from_secs(15);

/// The Slack Web API.
#[derive(Clone)]
pub struct Slack {
    client: SlackHyperClient,
    token: Arc<SlackApiToken>,
    call_timeout: Duration,
}

/// The parts of an answer the gateway uses. The library's own types also decode the whole message,
/// so a block they don't know would make a call that worked look like a failure.
#[derive(Deserialize)]
struct Answer {
    /// Missing when something other than Slack answered: the library decodes HTTP 200 without JSON
    /// as `{}`.
    #[serde(default)]
    ok: bool,
    /// The message the call was about.
    ts: Option<String>,
    /// Where to connect for Socket Mode.
    url: Option<String>,
    permalink: Option<String>,
}

impl Answer {
    fn into_ts(self) -> Result<String, SlackFailure> {
        self.ts.ok_or_else(SlackFailure::unreadable)
    }
}

impl Slack {
    /// Slack as the app's bot user.
    pub fn new(settings: &Settings) -> Result<Self> {
        Self::with_token(settings, &settings.bot_token)
    }

    /// Slack as the app itself, which can open Socket Mode connections and nothing else.
    pub(super) fn for_app(settings: &Settings) -> Result<Self> {
        Self::with_token(settings, &settings.app_token)
    }

    fn with_token(settings: &Settings, token: &str) -> Result<Self> {
        Ok(Self {
            client: open_client(settings)?,
            token: Arc::new(SlackApiToken::new(token.into())),
            call_timeout: CALL_TIMEOUT,
        })
    }

    /// Ask Slack whether it takes the token.
    pub async fn check_token(&self) -> Result<(), SlackFailure> {
        self.call("auth.test", &serde_json::json!({})).await?;
        Ok(())
    }

    /// Give up on a call after this long instead of 15 s.
    pub fn with_call_timeout(mut self, call_timeout: Duration) -> Self {
        self.call_timeout = call_timeout;
        self
    }

    /// Start a message that grows, as a reply to `user` of `team`. Returns the message's `ts`.
    pub async fn start_stream(
        &self,
        thread: &ThreadRef,
        user: &str,
        team: &str,
        chunks: &[Chunk<'_>],
    ) -> Result<String, SlackFailure> {
        let request = SlackApiChatStartStreamRequest::new(thread.channel.clone().into())
            .with_thread_ts(thread.ts.clone().into())
            .with_recipient_user_id(user.into())
            .with_recipient_team_id(team.into())
            .with_task_display_mode(SlackStreamTaskDisplayMode::Plan)
            .with_chunks(encode(chunks));
        self.call("chat.startStream", &request).await?.into_ts()
    }

    /// Add to the message `ts` that [`Self::start_stream`] started.
    pub async fn append_stream(
        &self,
        thread: &ThreadRef,
        ts: &str,
        chunks: &[Chunk<'_>],
    ) -> Result<(), SlackFailure> {
        let request =
            SlackApiChatAppendStreamRequest::new(thread.channel.clone().into(), ts.into())
                .with_chunks(encode(chunks));
        self.call("chat.appendStream", &request).await?;
        Ok(())
    }

    /// Finish the message `ts` with these last chunks, if any. This ends the processing status too.
    pub async fn stop_stream(
        &self,
        thread: &ThreadRef,
        ts: &str,
        last: &[Chunk<'_>],
    ) -> Result<(), SlackFailure> {
        let request = stop_request(thread, ts, last);
        self.call("chat.stopStream", &request).await?;
        Ok(())
    }

    /// The same, but the processing status stays, because an agent goes on in another message.
    pub async fn leave_stream(
        &self,
        thread: &ThreadRef,
        ts: &str,
        last: &[Chunk<'_>],
    ) -> Result<(), SlackFailure> {
        let request =
            stop_request(thread, ts, last).with_session_status(SlackAgentSessionStatus::Processing);
        self.call("chat.stopStream", &request).await?;
        Ok(())
    }

    /// Post a whole message. Returns its `ts`.
    pub async fn post(&self, thread: &ThreadRef, text: &str) -> Result<String, SlackFailure> {
        let request = message(&thread.channel, text).with_thread_ts(thread.ts.clone().into());
        self.call("chat.postMessage", &request).await?.into_ts()
    }

    /// Post a message outside a thread. Returns its `ts`, which is also that of its thread.
    pub async fn post_new(&self, channel: &str, text: &str) -> Result<String, SlackFailure> {
        let request = message(channel, text);
        self.call("chat.postMessage", &request).await?.into_ts()
    }

    /// The address of the thread's first message.
    pub async fn permalink(&self, thread: &ThreadRef) -> Result<String, SlackFailure> {
        // Slack takes no JSON for this one.
        let arguments = [
            ("channel", Some(&thread.channel)),
            ("message_ts", Some(&thread.ts)),
        ];
        let method = "chat.getPermalink";
        let session = self.client.open_session(&self.token);
        let call = session.http_session_api.http_get(method, &arguments, None);
        let answer = self.finish(method, call).await?;
        answer.permalink.ok_or_else(SlackFailure::unreadable)
    }

    /// Show or end Slack's sign that the agent is working. Slack ends it by itself after an hour.
    pub async fn set_processing(
        &self,
        thread: &ThreadRef,
        processing: bool,
    ) -> Result<(), SlackFailure> {
        let status = if processing {
            SlackAgentSessionStatus::Processing
        } else {
            SlackAgentSessionStatus::Active
        };
        let request = SlackApiAgentsSessionsSetStatusRequest::new(status)
            .with_channel_id(thread.channel.clone().into())
            .with_thread_ts(thread.ts.clone().into());
        self.call("agents.sessions.setStatus", &request).await?;
        Ok(())
    }

    /// The address for one Socket Mode connection. Whoever has it can read the app's events.
    pub(super) async fn open_socket(&self) -> Result<String, SlackFailure> {
        let request = SlackApiAppsConnectionOpenRequest::new();
        let opened = self.call("apps.connections.open", &request).await?;
        opened.url.ok_or_else(SlackFailure::unreadable)
    }

    /// Make a call. Only an answer that says it worked is `Ok`.
    async fn call(
        &self,
        method: &'static str,
        request: &(impl Serialize + Send + Sync),
    ) -> Result<Answer, SlackFailure> {
        let session = self.client.open_session(&self.token);
        let call = session.http_session_api.http_post(method, request, None);
        self.finish(method, call).await
    }

    async fn finish(
        &self,
        method: &'static str,
        call: impl Future<Output = ClientResult<Answer>>,
    ) -> Result<Answer, SlackFailure> {
        let answer = self.wait_for(call).await;
        answer.inspect_err(|failure| metrics::api_error(method, failure))
    }

    async fn wait_for(
        &self,
        call: impl Future<Output = ClientResult<Answer>>,
    ) -> Result<Answer, SlackFailure> {
        let answer = tokio::time::timeout(self.call_timeout, call)
            .await
            .map_err(|_| SlackFailure::timeout())??;
        if answer.ok {
            Ok(answer)
        } else {
            Err(SlackFailure::unreadable())
        }
    }
}

fn message(channel: &str, text: &str) -> SlackApiChatPostMessageRequest {
    let content = SlackMessageContent::new().with_markdown_text(text.into());
    SlackApiChatPostMessageRequest::new(channel.into(), content)
}

fn stop_request(thread: &ThreadRef, ts: &str, last: &[Chunk<'_>]) -> SlackApiChatStopStreamRequest {
    let channel = thread.channel.clone().into();
    let request =
        SlackApiChatStopStreamRequest::new(channel, ts.into(), SlackMessageContent::new());
    if last.is_empty() {
        return request;
    }
    request.with_chunks(encode(last))
}

/// The library's client for the settings' Slack address. It doesn't limit its own rate or try
/// again, because waiting for one thread would hold up the others.
pub fn open_client(settings: &Settings) -> Result<SlackHyperClient> {
    let ring = async_nats::rustls::crypto::ring::default_provider();
    // Only HTTP/1: it closes the connection of a call that timed out. With HTTP/2 every call
    // shares one connection, and when that one hangs, so do all later calls.
    let connector = hyper_rustls::HttpsConnectorBuilder::new()
        .with_provider_and_native_roots(ring)
        .context("load the system's root certificates")?
        .https_or_http()
        .enable_http1()
        .build();
    let mut connector = SlackClientHyperConnector::with_connector(connector);
    if let Some(url) = &settings.slack_api_url {
        connector = connector.with_slack_api_url(url.as_str().trim_end_matches('/'));
    }
    Ok(SlackClient::new(connector))
}
