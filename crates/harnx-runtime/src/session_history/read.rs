//! The pure half of a session-history read: argument parsing, the `call_id`
//! projection and the `jaq` step, wrapped around the bounded reader that
//! `session_load` uses for a child session. Sharing that reader means reading
//! your own session and reading a child's are cut the same way, and whatever
//! a preview leaves out is listed in `omitted_ranges` and recoverable with
//! `entry_index` + `byte_offset`. Unlike `session_load`, this tool fits its
//! final provider response (the JSON text block, plus `structuredContent` in
//! script mode) to the budget resolved in the sibling `budget` module.

use super::body::RoundCheck;
use super::budget::{ContextHeadroom, HistoryBudget, ReadKind};
use crate::nats_worker::session_read::{
    fit_read_window, validate_read_window, LoadedWindow, ReadMode, ReadOptions, ResolvedRead,
};
use harnx_core::session::SessionLogEntry;
use harnx_core::tool::ToolProviderOutput;
use serde_json::{Map, Value};

/// Most refits of one page before giving up. Each refit shrinks the inner
/// budget in proportion to the overrun, so a handful is normally enough.
const MAX_REFITS: usize = 32;

/// One validated history request.
#[derive(Debug)]
pub(crate) struct HistoryRead {
    read: ResolvedRead,
    budget: HistoryBudget,
    call_id: Option<String>,
    jaq: Option<String>,
    navigation: Option<super::navigation::HistoryNavigation>,
    /// `view: "body"`: one result's text instead of a page of entries.
    body: Option<super::body::BodyRead>,
}

impl HistoryRead {
    /// Parse the tool's flat arguments. `call_id` and `jaq` belong to this
    /// tool; every other key is the reader's, which rejects unknown ones.
    // qual:allow(iosp) reason: "Argument validation: route body reads, then reject invalid navigation and continuation combinations in order."
    pub(crate) fn parse(arguments: Value) -> Result<Self, String> {
        let mut arguments = match arguments {
            Value::Object(arguments) => arguments,
            Value::Null => Map::new(),
            _ => return Err("arguments must be a JSON object".to_string()),
        };
        // A strict-mode model sends null for every parameter it leaves out,
        // including ones only another view uses.
        arguments.retain(|_, value| !value.is_null());
        let call_id = take_string(&mut arguments, "call_id")?;
        let jaq = take_string(&mut arguments, "jaq")?;
        // Body view comes first: its offset and limit count body lines, and
        // it takes none of the navigation or continuation options.
        if super::body::requested(&arguments) {
            return Self::body(call_id, jaq.is_some(), arguments);
        }
        super::body::reject_outside_body(&arguments)?;
        let navigation = super::navigation::HistoryNavigation::extract(&mut arguments)?;
        let mut options: ReadOptions = serde_json::from_value(Value::Object(arguments))
            .map_err(|error| format!("invalid arguments: {error}"))?;
        if let Some(navigation) = &navigation {
            navigation.configure(&mut options, jaq.is_some())?;
        }
        let supplied = options.max_output_bytes.map(|bytes| bytes as usize);
        // This tool's own default, validated by the shared reader like an
        // explicit value.
        options.max_output_bytes = Some(
            options
                .max_output_bytes
                .unwrap_or(super::budget::HISTORY_DEFAULT_MAX_OUTPUT_BYTES as u64),
        );
        let read = options.resolve().map_err(flat)?;
        if jaq.is_some() && matches!(read.mode, ReadMode::Continuation { .. }) {
            return Err(
                "jaq cannot be combined with entry_index and byte_offset: a continuation \
                 returns one entry's text, not an events array"
                    .to_string(),
            );
        }
        Ok(Self {
            read,
            budget: HistoryBudget::resolve(supplied, None),
            call_id,
            jaq,
            navigation,
            body: None,
        })
    }

    fn body(
        call_id: Option<String>,
        jaq: bool,
        arguments: Map<String, Value>,
    ) -> Result<Self, String> {
        let supplied = arguments
            .get("max_output_bytes")
            .and_then(Value::as_u64)
            .map(|bytes| bytes as usize);
        let (body, read) = super::body::BodyRead::parse(call_id.clone(), jaq, arguments)?;
        Ok(Self {
            read,
            budget: HistoryBudget::resolve(supplied, None),
            call_id,
            jaq: None,
            navigation: None,
            body: Some(body),
        })
    }

    /// Pair a body read's id-less results as replay does for a session
    /// whose agent instructions are `nonempty` or not.
    pub(crate) fn set_agent_instructions(&mut self, nonempty: bool) {
        if let Some(body) = &mut self.body {
            body.set_agent_instructions(nonempty);
        }
    }

    /// The replay that checks a body read's `open_round` against the log,
    /// to load and pass to [`Self::confirm_open_round`].
    pub(crate) fn round_check(&self) -> Option<RoundCheck> {
        self.body.as_ref().and_then(|body| body.round_check())
    }

    /// Accept a body read's `open_round` only as `check` confirmed it.
    pub(crate) fn confirm_open_round(&mut self, check: Option<RoundCheck>) -> Result<(), String> {
        match &mut self.body {
            Some(body) => body.confirm_open_round(check),
            None => Ok(()),
        }
    }

    /// Whether the headroom clamp could lower this read's budget, so the
    /// caller can skip measuring the session when it can't.
    pub(crate) fn headroom_can_lower_budget(&self) -> bool {
        self.budget.clamp_can_lower()
    }

    /// Hold the read to the session's room before compaction.
    pub(crate) fn limit_to_headroom(&mut self, headroom: Option<ContextHeadroom>) {
        self.set_budget(HistoryBudget::resolve(self.budget.supplied, headroom));
    }

    fn set_budget(&mut self, budget: HistoryBudget) {
        self.budget = budget;
        self.read.max_output_bytes = budget.applied;
    }

    /// What to load from the log for this request.
    pub(crate) fn resolved(&self) -> &ResolvedRead {
        &self.read
    }

    /// The provider's response: a body view's plain text (plus fields for a
    /// script), or the JSON page every other read returns.
    pub(crate) async fn respond(
        mut self,
        window: LoadedWindow,
        session: &str,
        structured: bool,
    ) -> Result<ToolProviderOutput, String> {
        if let Some(body) = self.body.take() {
            // Extracting, searching and fitting a large body is CPU work that
            // can run for up to grep's own deadline, so it stays off the
            // async workers.
            let budget = self.budget;
            return tokio::task::spawn_blocking(move || body.respond(window, &budget, structured))
                .await
                .map_err(|error| format!("session history body read failed: {error}"))?
                .map(ToolProviderOutput::new);
        }
        let page = self.render(window, session, structured).await?;
        Ok(crate::tool::session_json_output(page, structured))
    }

    pub(crate) async fn render(
        &self,
        window: LoadedWindow,
        session: &str,
        structured: bool,
    ) -> Result<Value, String> {
        match &self.navigation {
            Some(navigation) => {
                let page = navigation
                    .page(
                        self.project(window)?,
                        &self.read,
                        &super::navigation::NavigationContext::new(
                            session,
                            self.call_id.as_deref(),
                            &self.budget,
                            structured,
                        ),
                    )
                    .await?;
                Ok(self.budget.annotate(page))
            }
            None => self.page(window, structured),
        }
    }

    /// Turn the loaded window into the tool's result page, fitted so the
    /// response the provider returns (`structured` adds `structuredContent`)
    /// is within the budget.
    pub(crate) fn page(&self, window: LoadedWindow, structured: bool) -> Result<Value, String> {
        let window = self.project(window)?;
        validate_read_window(&window, &self.read).map_err(flat)?;
        let page = self.fit(&window, structured)?;
        self.apply_jaq(page, structured)
    }

    /// Fit the page under a shrinking inner budget until the wrapped
    /// response fits. The shared reader measures the bare page; the response
    /// escapes that JSON again into a text block and, for scripts, repeats
    /// it as `structuredContent`, so the inner budget is cut by the overrun
    /// in proportion and the page refitted from the same window. When a
    /// refit rebuilds the same page (it was well under the inner budget and
    /// only the wrapping was over, as with a few small entries in script
    /// mode), the next cut starts below the page's bare size, the size
    /// before the clamp's `budget` field is added, so the reader has to drop
    /// something.
    fn fit(&self, window: &LoadedWindow, structured: bool) -> Result<Value, String> {
        let applied = self.budget.applied;
        let mut inner = applied;
        let mut previous = None;
        for _ in 0..MAX_REFITS {
            let bare_page = fit_read_window(window, &self.read, applied - inner)
                .ok()
                .filter(|outcome| !outcome.stalled)
                .map(|outcome| outcome.value)
                .ok_or_else(|| self.too_small())?;
            // The size the shared reader fitted, before the `budget` field is
            // added. Cutting from the annotated size would leave the inner
            // budget above this page for as many refits as the field has
            // bytes, and the read would run out of refits.
            let bare = bare_page.to_string().len();
            let page = self.budget.annotate(bare_page);
            let size = super::budget::response_len(&page, structured);
            if size <= applied {
                return Ok(page);
            }
            inner = shrunk_inner(
                inner,
                (previous == Some(bare)).then_some(bare),
                size,
                applied,
            );
            previous = Some(bare);
            if inner == 0 {
                break;
            }
        }
        Err(self.too_small())
    }

    fn too_small(&self) -> String {
        self.budget
            .too_small("session history result: no entry text", ReadKind::Entries)
    }

    /// Narrow the window to the entries that reference `call_id`, each reduced
    /// to that one call or result. Running before the fit is what makes the
    /// page's byte ranges, and a later continuation's offsets, refer to the
    /// reduced text.
    fn project(&self, window: LoadedWindow) -> Result<LoadedWindow, String> {
        let Some(call_id) = self.call_id.as_deref() else {
            return Ok(window);
        };
        match window {
            LoadedWindow::Sequential {
                entries,
                capped,
                scanned_through,
            } => Ok(LoadedWindow::Sequential {
                entries: project_entries(entries, call_id),
                capped,
                scanned_through,
            }),
            LoadedWindow::Continuation { entries } => {
                let loaded = entries.first().map(|(index, _)| *index);
                let entries = project_entries(entries, call_id);
                match loaded {
                    Some(index) if entries.is_empty() => Err(format!(
                        "entry {index} does not reference call_id {call_id:?}"
                    )),
                    _ => Ok(LoadedWindow::Continuation { entries }),
                }
            }
        }
    }

    /// Replace the page's `events` with the expression's output. The output
    /// is measured as the response it becomes, against the same budget as
    /// the page it came from, so an expression can't get around the cap.
    fn apply_jaq(&self, mut page: Value, structured: bool) -> Result<Value, String> {
        let Some(expression) = self.jaq.as_deref() else {
            return Ok(page);
        };
        let events = page["events"].take();
        page["events"] = harnx_core::jaq::eval_filter_checked(expression, events)?;
        let size = super::budget::response_len(&page, structured);
        if size > self.budget.applied {
            let mut error = format!(
                "jaq output makes the result {size} bytes, over max_output_bytes {}; select \
                 less in the expression or lower limit",
                self.budget.applied
            );
            if self.budget.clamped() {
                error.push_str(&format!(
                    " (the read is limited to {} of the {} bytes requested because the session \
                     is close to its compaction threshold)",
                    self.budget.applied, self.budget.requested
                ));
            }
            return Err(error);
        }
        Ok(page)
    }
}

/// The next inner budget after a page made a response of `size` bytes, over
/// `applied`: the inner budget scaled by the overrun and always lower. With
/// `repeated`, the bare size of a page the last refit rebuilt unchanged, the
/// cut is from that size instead and below it.
fn shrunk_inner(inner: usize, repeated: Option<usize>, size: usize, applied: usize) -> usize {
    let scale = |bytes: usize| (bytes as u128 * applied as u128 / size as u128) as usize;
    let next = scale(inner).min(inner - 1);
    match repeated {
        Some(bare) => next.min(scale(bare)).min(bare.saturating_sub(1)),
        None => next,
    }
}

/// The reader names its options as fields of `session_load`'s `read` object.
/// Here they are the tool's own parameters, and a model told about
/// `read.limit` would nest its arguments under a `read` key this tool rejects.
fn flat(message: String) -> String {
    message.replace("read.", "")
}

/// Remove an optional string argument. `null` is the same as leaving it out,
/// which is what a strict-mode model sends for a parameter it doesn't use.
fn take_string(arguments: &mut Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match arguments.remove(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        Some(_) => Err(format!("{key} must be a string")),
    }
}

fn project_entries(
    entries: Vec<(u64, SessionLogEntry)>,
    call_id: &str,
) -> Vec<(u64, SessionLogEntry)> {
    entries
        .into_iter()
        .filter_map(|(index, entry)| Some((index, project_to_call(entry, call_id)?)))
        .collect()
}

/// The entry with every other call or result of its round removed, or `None`
/// when it doesn't reference `call_id`. The rest of the entry is kept as
/// stored.
fn project_to_call(mut entry: SessionLogEntry, call_id: &str) -> Option<SessionLogEntry> {
    let referenced = match &mut entry {
        SessionLogEntry::ToolCalls { calls, .. } => {
            calls.retain(|call| call.id.as_deref() == Some(call_id));
            !calls.is_empty()
        }
        SessionLogEntry::ToolResults { results, .. } => {
            results.retain(|result| result.id.as_deref() == Some(call_id));
            !results.is_empty()
        }
        _ => false,
    };
    referenced.then_some(entry)
}

#[cfg(test)]
mod tests;
