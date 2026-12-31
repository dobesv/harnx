// SPDX-License-Identifier: MIT OR Apache-2.0

//! One Socket Mode connection. Every wait for Slack in here has a limit.

use super::SocketTimings;
use crate::slack::{Slack, SlackFailure};
use anyhow::{Context, Result};
use async_nats::rustls::{self, crypto::ring, ClientConfig};
use futures_util::{SinkExt, StreamExt};
use hyper_rustls::ConfigBuilderExt;
use std::{future::Future, sync::Arc, time::Duration};
use tokio::{
    net::TcpStream,
    time::{timeout, timeout_at, Instant},
};
use tokio_tungstenite::{
    connect_async_tls_with_config,
    tungstenite::{self, Bytes, Message, Utf8Bytes},
    Connector, MaybeTlsStream, WebSocketStream,
};

/// How long sending a frame may take. It takes long only when Slack doesn't read.
const SEND_TIME: Duration = Duration::from_secs(5);
/// How long to say goodbye.
const CLOSE_TIME: Duration = Duration::from_secs(1);

/// Why there is no connection any more. Never names the address, which works like a password.
#[derive(Debug, thiserror::Error)]
pub enum Lost {
    #[error("no address to connect to: {0}")]
    NoAddress(SlackFailure),
    #[error("can't connect: {0}")]
    NotConnected(String),
    #[error("Slack didn't answer in time")]
    TooSlow,
    #[error("Slack didn't say hello")]
    NotGreeted,
    #[error("Slack gives no sign of life")]
    Silent,
    #[error("the connection was closed")]
    Closed,
    /// With the code Slack gives as the reason.
    #[error("Slack asked to disconnect ({0})")]
    Asked(String),
}

impl Lost {
    /// Slack replaces each connection every few hours, which is no reason to worry.
    pub fn level(&self) -> log::Level {
        match self {
            Self::Asked(reason) if reason == "warning" || reason == "refresh_requested" => {
                log::Level::Info
            }
            _ => log::Level::Warn,
        }
    }

    /// How long Slack asks to wait before the next try.
    pub fn retry_after(&self) -> Duration {
        match self {
            Self::NoAddress(SlackFailure::RateLimited { retry_after }) => *retry_after,
            _ => Duration::ZERO,
        }
    }
}

pub fn tls_config() -> Result<Arc<ClientConfig>> {
    let config = ClientConfig::builder_with_provider(Arc::new(ring::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_native_roots()
        .context("load the system's root certificates")?
        .with_no_client_auth();
    Ok(Arc::new(config))
}

pub struct Connection {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    ping: Duration,
    next_ping: Instant,
    silence: Duration,
    /// When Slack last sent anything.
    heard: Instant,
}

impl Connection {
    /// Open a connection and wait for Slack's greeting, after which it sends events.
    pub async fn open(
        slack: &Slack,
        tls: Arc<ClientConfig>,
        timings: &SocketTimings,
    ) -> Result<Self, Lost> {
        let address = slack.open_socket().await.map_err(Lost::NoAddress)?;
        let connecting = async {
            let tls = Some(Connector::Rustls(tls));
            let (socket, _) = connect_async_tls_with_config(&address, None, false, tls)
                .await
                .map_err(not_connected)?;
            let mut connection = Self {
                socket,
                ping: timings.ping,
                next_ping: Instant::now() + timings.ping,
                silence: timings.silence,
                heard: Instant::now(),
            };
            connection.wait_for_greeting().await?;
            Ok(connection)
        };
        within(timings.connect, connecting).await
    }

    async fn wait_for_greeting(&mut self) -> Result<(), Lost> {
        let frame = self.next().await?;
        let frame: serde_json::Value = serde_json::from_str(&frame).unwrap_or_default();
        match frame["type"].as_str() {
            Some("hello") => Ok(()),
            _ => Err(Lost::NotGreeted),
        }
    }

    /// The next frame with text. Nothing is lost when this is dropped before it is done.
    pub async fn next(&mut self) -> Result<Utf8Bytes, Lost> {
        loop {
            let Ok(message) = timeout_at(self.next_ping, self.socket.next()).await else {
                self.ping().await?;
                continue;
            };
            self.heard = Instant::now();
            match message {
                Some(Ok(Message::Text(frame))) => return Ok(frame),
                // The answers to pings are among these.
                Some(Ok(message)) if !message.is_close() => {}
                _ => return Err(Lost::Closed),
            }
        }
    }

    /// Ask for a sign of life, unless there was none for too long.
    async fn ping(&mut self) -> Result<(), Lost> {
        if self.heard.elapsed() >= self.silence {
            return Err(Lost::Silent);
        }
        self.next_ping = Instant::now() + self.ping;
        self.send(Message::Ping(Bytes::new())).await
    }

    pub async fn send(&mut self, message: impl Into<Message>) -> Result<(), Lost> {
        let sent = async {
            let sent = self.socket.send(message.into()).await;
            sent.map_err(|_| Lost::Closed)
        };
        within(SEND_TIME, sent).await
    }

    pub async fn close(mut self) {
        // The connection may be broken already, and nothing depends on this.
        let _ = timeout(CLOSE_TIME, self.socket.close(None)).await;
    }
}

async fn within<T>(time: Duration, step: impl Future<Output = Result<T, Lost>>) -> Result<T, Lost> {
    timeout(time, step).await.unwrap_or(Err(Lost::TooSlow))
}

/// Only says what kind of error it is, because the error itself can contain the address.
fn not_connected(error: tungstenite::Error) -> Lost {
    Lost::NotConnected(match error {
        tungstenite::Error::Http(answer) => format!("HTTP {}", answer.status().as_u16()),
        tungstenite::Error::Io(error) => describe_io(&error),
        _ => "connection error".into(),
    })
}

/// TLS errors come as I/O errors too, and their kind says nothing about them.
// qual:allow(coupling, deh) reason: "The WebSocket library hands on a TLS error only inside this."
fn describe_io(error: &std::io::Error) -> String {
    let tls = error.get_ref().and_then(|inner| inner.downcast_ref());
    match tls {
        Some(rustls::Error::InvalidCertificate(_)) => "TLS certificate not accepted".into(),
        Some(_) => "TLS error".into(),
        None => error.kind().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_nats::rustls::{CertificateError, Error};
    use tokio::{io::AsyncWriteExt, net::TcpListener};

    /// How the library reports an error from TLS.
    fn from_tls(error: Error) -> tungstenite::Error {
        std::io::Error::new(std::io::ErrorKind::InvalidData, error).into()
    }

    #[test]
    fn a_certificate_problem_is_named() {
        let error = from_tls(Error::InvalidCertificate(CertificateError::UnknownIssuer));
        assert_eq!(
            not_connected(error).to_string(),
            "can't connect: TLS certificate not accepted"
        );
    }

    #[tokio::test]
    async fn a_tls_failure_is_named_without_the_address() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let answer = b"HTTP/1.1 400 Bad Request\r\n\r\n";
            socket.write_all(answer).await.unwrap();
            // Closing now could reset the connection before the answer is read.
            std::future::pending::<()>().await;
        });
        let url = format!("wss://{address}/link?ticket=1");
        let tls = Some(Connector::Rustls(tls_config().unwrap()));
        let connected = connect_async_tls_with_config(url, None, false, tls).await;
        let lost = not_connected(connected.err().unwrap()).to_string();
        assert_eq!(lost, "can't connect: TLS error");
    }
}
