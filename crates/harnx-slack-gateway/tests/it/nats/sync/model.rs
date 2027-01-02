// SPDX-License-Identifier: MIT OR Apache-2.0

//! A model that says what a test tells it to, when the test tells it to.

use harnx_core::{
    event::{AgentEvent, ContentBlock, ModelEvent},
    sink::emit_agent_event,
    tool::ToolCall,
};
use harnx_runtime::{agent_loop::AgentCallFn, client::CompletionTokenUsage};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::sync::Semaphore;

/// One model call.
#[derive(Default)]
pub struct Answer {
    /// Said live, one after the other. Before each one, and before the end, the model waits for
    /// [`Model::go`].
    pieces: Vec<String>,
    /// The full text, if it isn't just the pieces.
    full: Option<String>,
    /// Streamed before everything else, and given with the full text.
    pub thought: Option<String>,
    tool_calls: Vec<ToolCall>,
    /// The call fails with this in the end.
    failure: Option<String>,
}

impl Answer {
    pub fn live(pieces: &[&str]) -> Self {
        Self {
            pieces: pieces.iter().map(|piece| piece.to_string()).collect(),
            ..Self::default()
        }
    }

    /// Said all at once, without live text and without waiting.
    pub fn whole(text: &str) -> Self {
        Self {
            full: Some(text.into()),
            ..Self::default()
        }
    }

    pub fn with_full(mut self, text: &str) -> Self {
        self.full = Some(text.into());
        self
    }

    pub fn failing(mut self, message: &str) -> Self {
        self.failure = Some(message.into());
        self
    }

    pub fn with_call(self, name: &str, arguments: serde_json::Value) -> Self {
        self.with_call_as(&format!("call-{name}"), name, arguments)
    }

    /// The same with this ID, for several calls of one tool.
    pub fn with_call_as(mut self, id: &str, name: &str, arguments: serde_json::Value) -> Self {
        let call = ToolCall::new(name.into(), arguments, Some(id.into()), None);
        self.tool_calls.push(call);
        self
    }
}

// qual:allow(srp, god_struct) reason: "What the test plans and what the model does meet only inside a closure."
pub struct Model {
    answers: Mutex<VecDeque<Answer>>,
    /// What to answer to a prompt when nothing is planned.
    respond: Mutex<fn(&str) -> Answer>,
    steps: Semaphore,
    calls: AtomicUsize,
    finished: AtomicUsize,
}

impl Model {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::default(),
            respond: Mutex::new(|_| Answer::whole("Done.")),
            steps: Semaphore::new(0),
            calls: AtomicUsize::new(0),
            finished: AtomicUsize::new(0),
        })
    }

    /// What to answer after everything planned so far. A call without a plan gets "Done."
    pub fn plan(&self, answer: Answer) {
        self.answers.lock().unwrap().push_back(answer);
    }

    /// Have calls without a plan answer by what the prompt says.
    pub fn respond(&self, respond: fn(&str) -> Answer) {
        *self.respond.lock().unwrap() = respond;
    }

    /// Let the model take one step.
    pub fn go(&self) {
        self.go_on(1);
    }

    /// Let the model take this many steps, whatever sessions they are in.
    pub fn go_on(&self, steps: usize) {
        self.steps.add_permits(steps);
    }

    /// Calls that began.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// Calls that ended.
    pub fn finished(&self) -> usize {
        self.finished.load(Ordering::SeqCst)
    }

    pub fn call_fn(self: &Arc<Self>) -> AgentCallFn {
        let model = self.clone();
        Arc::new(move |input, _config, _abort| {
            let model = model.clone();
            let prompt = input.text();
            Box::pin(async move {
                let answer = model.answers.lock().unwrap().pop_front();
                let answer = answer.unwrap_or_else(|| (model.respond.lock().unwrap())(&prompt));
                model.calls.fetch_add(1, Ordering::SeqCst);
                if let Some(thought) = &answer.thought {
                    let blocks = vec![ContentBlock::Text(thought.clone())];
                    emit_agent_event(AgentEvent::Model(ModelEvent::ThoughtChunk { blocks }));
                }
                for piece in &answer.pieces {
                    model.step().await;
                    say(piece);
                }
                if !answer.pieces.is_empty() {
                    model.step().await;
                }
                model.finished.fetch_add(1, Ordering::SeqCst);
                if let Some(message) = answer.failure {
                    anyhow::bail!(message);
                }
                let text = answer.full.unwrap_or_else(|| answer.pieces.concat());
                let usage = CompletionTokenUsage::default();
                Ok((text, answer.thought, answer.tool_calls, usage))
            })
        })
    }

    async fn step(&self) {
        let step = tokio::time::timeout(Duration::from_secs(120), self.steps.acquire());
        step.await
            .expect("the test forgot the model")
            .unwrap()
            .forget();
    }
}

fn say(text: &str) {
    let blocks = vec![ContentBlock::Text(text.into())];
    emit_agent_event(AgentEvent::Model(ModelEvent::MessageChunk { blocks }));
}
