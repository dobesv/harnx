// SPDX-License-Identifier: MIT OR Apache-2.0

//! A Slack server for tests. It keeps the messages it is sent and enforces the rules for streamed
//! messages that Slack documents.

mod rows;
mod sockets;
mod tests;

use axum::{
    extract::{Path, Query, State, WebSocketUpgrade},
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{any, post},
    Json, Router,
};
use harnx_slack_gateway::slack::ThreadRef;
pub use rows::FakeRow;
use rows::Plan;
use serde_json::{json, Value};
use sockets::Sockets;
pub use sockets::{Acked, Hangup};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use url::Url;

/// Most characters in a streamed message, or in the text of a posted one.
const MAX_CHARACTERS: usize = 12_000;

/// The path of the address for a WebSocket.
pub const LINK: &str = "link";

/// What to answer in place of doing what a call asks. Every answer with a body repeats the
/// request in it, token included, so that a test can see whether a caller lets that out.
#[derive(Clone, Copy, Debug)]
pub enum FakeAnswer {
    /// HTTP 200 with this error code.
    Code(&'static str),
    /// HTTP 429 that asks to wait this many seconds.
    RateLimited(u64),
    /// No answer.
    Hang,
    /// No answer, although the call did what it asks.
    Lost,
    /// This HTTP status with a body that isn't in Slack's format.
    Status(u16),
    /// HTTP 200 with a web page, as a proxy may answer.
    Html,
    /// HTTP 200 with `ok: false` and no error code.
    NotOk,
}

pub struct FakeSlack {
    /// The API address, for `Settings::slack_api_url`.
    pub url: Url,
    server: Arc<Server>,
}

impl FakeSlack {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = Arc::new(Server {
            socket_url: format!("ws://{address}/{LINK}?ticket=1"),
            workspace: Mutex::default(),
            sockets: Sockets::default(),
        });
        let router = Router::new()
            .route("/api/{method}", post(answer_json).get(answer_query))
            .route(&format!("/{LINK}"), any(open_socket))
            .with_state(server.clone());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            url: format!("http://{address}/api").parse().unwrap(),
            server,
        }
    }

    /// Give this answer to the next call of `method`. Answers for one method queue up. The method
    /// [`LINK`] stands for opening a WebSocket, which takes only [`FakeAnswer::Hang`] and
    /// [`FakeAnswer::Status`].
    pub fn fail_next(&self, method: &str, answer: FakeAnswer) {
        let mut workspace = self.server.workspace();
        let answers = workspace.answers.entry(method.to_owned()).or_default();
        answers.push_back(answer);
    }

    /// Slack has a problem with this method until [`Self::stop_failing`].
    pub fn break_down(&self, method: &str) {
        for _ in 0..1_000 {
            self.fail_next(method, FakeAnswer::Status(503));
        }
    }

    /// Give this answer to every call that has rows.
    pub fn fail_rows(&self, answer: FakeAnswer) {
        self.server.workspace().rows_answer = Some(answer);
    }

    /// Answer all further calls as usual.
    pub fn stop_failing(&self) {
        let mut workspace = self.server.workspace();
        workspace.answers.clear();
        workspace.rows_answer = None;
    }

    /// End every open stream, as Slack does after 10 minutes.
    pub fn expire_streams(&self) {
        let mut workspace = self.server.workspace();
        let messages = workspace.messages.iter_mut();
        for message in messages.filter(|message| message.streaming) {
            message.streaming = false;
            message.plan.finish();
        }
    }

    /// The text of each of the app's messages in a thread, oldest first.
    pub fn thread_text(&self, thread: &ThreadRef) -> Vec<String> {
        self.of_messages(thread, |message| message.text.clone())
    }

    /// The rows of each of the app's messages in a thread, oldest first.
    pub fn rows(&self, thread: &ThreadRef) -> Vec<Vec<FakeRow>> {
        self.of_messages(thread, |message| message.plan.rows.clone())
    }

    /// What stands above the rows of each of the app's messages in a thread, oldest first.
    pub fn headings(&self, thread: &ThreadRef) -> Vec<Option<String>> {
        self.of_messages(thread, |message| message.plan.heading())
    }

    fn of_messages<T>(&self, thread: &ThreadRef, part: impl Fn(&Message) -> T) -> Vec<T> {
        let workspace = self.server.workspace();
        let messages = workspace.messages.iter();
        messages
            .filter(|message| message.thread == *thread)
            .map(part)
            .collect()
    }

    /// The threads that begin with a message of the app, oldest first.
    pub fn own_threads(&self) -> Vec<ThreadRef> {
        let workspace = self.server.workspace();
        let messages = workspace.messages.iter();
        messages
            .filter(|message| message.thread.ts == message.ts)
            .map(|message| message.thread.clone())
            .collect()
    }

    /// The arguments of each call of `method`, also of those that failed.
    pub fn calls(&self, method: &str) -> Vec<Value> {
        let workspace = self.server.workspace();
        workspace.calls.get(method).cloned().unwrap_or_default()
    }

    /// Make every call take this long, so that calls can overlap.
    pub fn slow_down(&self, call_time: Duration) {
        self.server.workspace().call_time = call_time;
    }

    /// Each time a call wrote to a thread while another was still writing to it: the thread, the
    /// method of the earlier call and that of the later one.
    pub fn overlapping_writes(&self) -> Vec<(ThreadRef, String, String)> {
        self.server.workspace().overlaps.clone()
    }

    /// Send an Events API event to one of the open Socket Mode connections and wait up to 3 s for
    /// it to be acknowledged. Waits for a connection first when none is open.
    pub async fn send_event(&self, event_id: &str, event: Value) -> Acked {
        self.server.sockets.send_event(event_id, event).await
    }

    /// The same for a frame of any other kind.
    pub async fn send_frame(&self, frame: Value) -> Acked {
        self.server.sockets.send_frame(frame).await
    }

    /// End all open Socket Mode connections this way.
    pub fn hang_up(&self, hangup: Hangup) {
        self.server.sockets.hang_up(hangup);
    }

    /// Accept new Socket Mode connections without a greeting, until this is called with `false`.
    pub fn be_silent(&self, silent: bool) {
        self.server.sockets.be_silent(silent);
    }

    /// Socket Mode connections that get events now, and those opened so far.
    pub fn connections(&self) -> (usize, usize) {
        (self.server.sockets.open(), self.server.sockets.opened())
    }
}

struct Server {
    socket_url: String,
    workspace: Mutex<Workspace>,
    sockets: Sockets,
}

impl Server {
    fn workspace(&self) -> MutexGuard<'_, Workspace> {
        self.workspace.lock().unwrap()
    }

    fn apply(&self, method: &str, token: &str, call: &Value) -> Result<Value, &'static str> {
        let opens_socket = method == "apps.connections.open";
        if !token.starts_with(if opens_socket { "xapp-" } else { "xoxb-" }) {
            return Err("not_allowed_token_type");
        }
        match method {
            "auth.test" => Ok(json!({ "ok": true, "user_id": "U9", "team_id": "T1" })),
            "apps.connections.open" => Ok(json!({ "ok": true, "url": self.socket_url })),
            "agents.sessions.setStatus" => Ok(json!({ "ok": true, "status": call["status"] })),
            "chat.getPermalink" => {
                let [channel, ts] =
                    ["channel", "message_ts"].map(|name| call[name].as_str().unwrap_or_default());
                if channel.is_empty() || ts.is_empty() {
                    return Err("missing_argument");
                }
                let permalink = permalink(&ThreadRef {
                    channel: channel.into(),
                    ts: ts.into(),
                });
                Ok(json!({ "ok": true, "channel": channel, "permalink": permalink }))
            }
            _ => {
                let ts = self.workspace().write(method, call)?;
                Ok(json!({ "ok": true, "channel": call["channel"], "ts": ts }))
            }
        }
    }
}

#[derive(Default)]
struct Workspace {
    messages: Vec<Message>,
    calls: HashMap<String, Vec<Value>>,
    answers: HashMap<String, VecDeque<FakeAnswer>>,
    /// See [`FakeSlack::fail_rows`].
    rows_answer: Option<FakeAnswer>,
    call_time: Duration,
    /// The calls that are writing to a thread right now, by thread and method.
    writing: Vec<(ThreadRef, String)>,
    overlaps: Vec<(ThreadRef, String, String)>,
}

struct Message {
    thread: ThreadRef,
    ts: String,
    text: String,
    plan: Plan,
    streaming: bool,
}

impl Message {
    fn append(&mut self, text: &str) -> Result<(), &'static str> {
        if self.text.chars().count() + text.chars().count() > MAX_CHARACTERS {
            return Err("msg_too_long");
        }
        self.text.push_str(text);
        Ok(())
    }

    /// Add what a call for a stream brings.
    fn stream(&mut self, call: &Value) -> Result<(), &'static str> {
        Plan::check(&call["chunks"])?;
        self.append(&chunk_text(call))?;
        self.plan.update(&call["chunks"]);
        Ok(())
    }
}

impl Workspace {
    /// Do what a call that writes to a thread asks. Returns the message's `ts`.
    fn write(&mut self, method: &str, call: &Value) -> Result<String, &'static str> {
        match method {
            "chat.startStream" => self.add_message(call, "", true),
            "chat.postMessage" => {
                let text = call["markdown_text"].as_str().ok_or("no_text")?;
                self.add_message(call, text, false)
            }
            "chat.appendStream" => {
                let message = self.open_stream(call)?;
                message.stream(call)?;
                Ok(message.ts.clone())
            }
            "chat.stopStream" => {
                let message = self.open_stream(call)?;
                message.stream(call)?;
                message.streaming = false;
                message.plan.finish();
                Ok(message.ts.clone())
            }
            _ => Err("unknown_method"),
        }
    }

    fn add_message(
        &mut self,
        call: &Value,
        text: &str,
        streaming: bool,
    ) -> Result<String, &'static str> {
        let ts = format!("1800000000.{:06}", self.messages.len() + 1);
        let channel = call["channel"].as_str().ok_or("channel_not_found")?;
        let thread_ts = match call["thread_ts"].as_str() {
            Some(thread_ts) => thread_ts.to_owned(),
            None if streaming => return Err("invalid_thread_ts"),
            None => ts.clone(),
        };
        let mut message = Message {
            thread: ThreadRef {
                channel: channel.to_owned(),
                ts: thread_ts,
            },
            ts,
            text: String::new(),
            plan: Plan::default(),
            streaming,
        };
        message.append(text)?;
        if streaming {
            message.stream(call)?;
        }
        let ts = message.ts.clone();
        self.messages.push(message);
        Ok(ts)
    }

    fn open_stream(&mut self, call: &Value) -> Result<&mut Message, &'static str> {
        let mut messages = self.messages.iter_mut();
        let message = messages
            .find(|message| message.thread.channel == call["channel"] && message.ts == call["ts"])
            .ok_or("message_not_found")?;
        if message.streaming {
            Ok(message)
        } else {
            Err("message_not_in_streaming_state")
        }
    }

    /// The thread a call writes to: the one it names, or that of the message it names.
    fn thread_of(&self, call: &Value) -> Option<ThreadRef> {
        let channel = call["channel"].as_str()?;
        if let Some(ts) = call["thread_ts"].as_str() {
            return Some(ThreadRef {
                channel: channel.to_owned(),
                ts: ts.to_owned(),
            });
        }
        let mut messages = self.messages.iter();
        let message = messages.find(|message| message.ts == call["ts"])?;
        Some(message.thread.clone())
    }
}

fn chunk_text(call: &Value) -> String {
    let chunks = call["chunks"].as_array().into_iter().flatten();
    chunks
        .filter(|chunk| chunk["type"] == "markdown_text")
        .filter_map(|chunk| chunk["text"].as_str())
        .collect()
}

/// A call that is writing to a thread. It ends when the caller gives up, too.
struct Writing {
    server: Arc<Server>,
    entry: (ThreadRef, String),
}

impl Writing {
    /// `None` for a call that doesn't write to a thread.
    fn begin(server: &Arc<Server>, method: &str, call: &Value) -> Option<Self> {
        let mut workspace = server.workspace();
        let entry = (workspace.thread_of(call)?, method.to_owned());
        let earlier: Vec<_> = workspace
            .writing
            .iter()
            .filter(|(thread, _)| *thread == entry.0)
            .map(|(thread, method)| (thread.clone(), method.clone(), entry.1.clone()))
            .collect();
        workspace.overlaps.extend(earlier);
        workspace.writing.push(entry.clone());
        Some(Self {
            server: server.clone(),
            entry,
        })
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        let mut workspace = self.server.workspace();
        let mut writing = workspace.writing.iter();
        if let Some(index) = writing.position(|entry| *entry == self.entry) {
            workspace.writing.remove(index);
        }
    }
}

/// The link to a thread's first message.
pub fn permalink(thread: &ThreadRef) -> String {
    let ThreadRef { channel, ts } = thread;
    let ts = ts.replace('.', "");
    format!("https://team.slack.example/archives/{channel}/p{ts}")
}

/// `chat.getPermalink` is the only method here whose arguments Slack doesn't take as JSON.
async fn answer_json(
    server: State<Arc<Server>>,
    method: Path<String>,
    headers: HeaderMap,
    Json(call): Json<Value>,
) -> Response {
    let is_read = *method != "chat.getPermalink";
    let call = if is_read { call } else { json!({}) };
    answer_call(server, method, headers, call).await
}

async fn answer_query(
    server: State<Arc<Server>>,
    method: Path<String>,
    headers: HeaderMap,
    Query(call): Query<HashMap<String, String>>,
) -> Response {
    answer_call(server, method, headers, json!(call)).await
}

async fn answer_call(
    State(server): State<Arc<Server>>,
    Path(method): Path<String>,
    headers: HeaderMap,
    call: Value,
) -> Response {
    let authorization = headers.get(header::AUTHORIZATION);
    let authorization = authorization.map_or("", |value| value.to_str().unwrap());
    let (planned, call_time) = {
        let mut workspace = server.workspace();
        let calls = workspace.calls.entry(method.clone()).or_default();
        calls.push(call.clone());
        let planned = workspace.answers.get_mut(&method);
        let planned = planned.and_then(VecDeque::pop_front);
        let rows_answer = workspace.rows_answer.filter(|_| rows::has_rows(&call));
        (planned.or(rows_answer), workspace.call_time)
    };
    let _writing = Writing::begin(&server, &method, &call);
    tokio::time::sleep(call_time).await;

    let request = json!([authorization, call]);
    match planned {
        Some(FakeAnswer::Hang) => std::future::pending().await,
        Some(FakeAnswer::Code(code)) => refusal(code, request),
        Some(FakeAnswer::RateLimited(seconds)) => (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, seconds.to_string())],
            refusal("ratelimited", request),
        )
            .into_response(),
        Some(FakeAnswer::Status(status)) => {
            (StatusCode::from_u16(status).unwrap(), Json(request)).into_response()
        }
        Some(FakeAnswer::Html) => Html(format!("<p>{request}</p>")).into_response(),
        Some(FakeAnswer::NotOk) => Json(json!({ "ok": false, "request": request })).into_response(),
        None | Some(FakeAnswer::Lost) => {
            let token = authorization.trim_start_matches("Bearer ");
            let applied = server.apply(&method, token, &call);
            if planned.is_some() {
                std::future::pending::<()>().await;
            }
            match applied {
                Ok(answer) => Json(answer).into_response(),
                Err(code) => refusal(code, request),
            }
        }
    }
}

fn refusal(code: &str, request: Value) -> Response {
    Json(json!({ "ok": false, "error": code, "request": request })).into_response()
}

async fn open_socket(State(server): State<Arc<Server>>, upgrade: WebSocketUpgrade) -> Response {
    let planned = {
        let mut workspace = server.workspace();
        let answers = workspace.answers.get_mut(LINK);
        answers.and_then(VecDeque::pop_front)
    };
    match planned {
        Some(FakeAnswer::Hang) => std::future::pending::<()>().await,
        Some(FakeAnswer::Status(status)) => {
            return StatusCode::from_u16(status).unwrap().into_response()
        }
        _ => {}
    }
    upgrade.on_upgrade(|socket| async move { server.sockets.serve(socket).await })
}
