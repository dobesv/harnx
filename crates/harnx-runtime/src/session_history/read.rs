//! The pure half of a session-history read: argument parsing, the `call_id`
//! projection and the `jaq` step, wrapped around the bounded reader that
//! `session_load` uses for a child session. Sharing that reader means reading
//! your own session and reading a child's are cut the same way: the whole
//! serialized page fits `max_output_bytes`, and whatever a preview leaves out
//! is listed in `omitted_ranges` and recoverable with `entry_index` +
//! `byte_offset`.

use crate::nats_worker::session_read::{
    fit_read_window, validate_read_window, LoadedWindow, ReadMode, ReadOptions, ResolvedRead,
};
use harnx_core::session::SessionLogEntry;
use serde_json::{Map, Value};

/// One validated history request.
#[derive(Debug)]
pub(crate) struct HistoryRead {
    read: ResolvedRead,
    call_id: Option<String>,
    jaq: Option<String>,
    navigation: Option<super::navigation::HistoryNavigation>,
    result: Option<super::result::ResultRead>,
}

impl HistoryRead {
    /// Remove this tool's projection/navigation controls, then validate the
    /// remaining flat arguments with the shared bounded reader.
    pub(crate) fn parse(arguments: Value) -> Result<Self, String> {
        let mut arguments = match arguments {
            Value::Object(arguments) => arguments,
            Value::Null => Map::new(),
            _ => return Err("arguments must be a JSON object".to_string()),
        };
        let jaq = take_string(&mut arguments, "jaq")?;
        let result = super::result::extract(&mut arguments, jaq.is_some())?;
        let call_id = take_string(&mut arguments, "call_id")?;
        let navigation = super::navigation::HistoryNavigation::extract(&mut arguments)?;
        let mut options: ReadOptions = serde_json::from_value(Value::Object(arguments))
            .map_err(|error| format!("invalid arguments: {error}"))?;
        if let Some(navigation) = &navigation {
            navigation.configure(&mut options, jaq.is_some())?;
        }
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
            call_id,
            jaq,
            navigation,
            result,
        })
    }

    /// What to load from the log for this request.
    pub(crate) fn resolved(&self) -> &ResolvedRead {
        &self.read
    }

    pub(crate) async fn render(
        &self,
        window: LoadedWindow,
        session: &str,
        structured: bool,
    ) -> Result<Value, String> {
        if let Some(result) = &self.result {
            return super::result::render(
                result,
                window,
                &self.read,
                self.call_id.as_deref(),
                structured,
            )
            .await;
        }
        match &self.navigation {
            Some(navigation) => {
                navigation
                    .page(
                        self.project(window)?,
                        &self.read,
                        session,
                        self.call_id.as_deref(),
                        structured,
                    )
                    .await
            }
            None => self.page(window),
        }
    }

    /// Turn the loaded window into the tool's result page.
    pub(crate) fn page(&self, window: LoadedWindow) -> Result<Value, String> {
        let window = self.project(window)?;
        validate_read_window(&window, &self.read).map_err(flat)?;
        let outcome = fit_read_window(&window, &self.read, 0).map_err(flat)?;
        if outcome.stalled {
            return Err(format!(
                "session history result does not fit max_output_bytes {}: no entry text could \
                 be delivered; retry with a larger max_output_bytes",
                self.read.max_output_bytes
            ));
        }
        self.apply_jaq(outcome.value)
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
    /// is measured against the same budget as the page it came from, so an
    /// expression can't be used to get around the cap.
    fn apply_jaq(&self, mut page: Value) -> Result<Value, String> {
        let Some(expression) = self.jaq.as_deref() else {
            return Ok(page);
        };
        let events = page["events"].take();
        page["events"] = harnx_core::jaq::eval_filter_checked(expression, events)?;
        let size = page.to_string().len();
        if size > self.read.max_output_bytes {
            return Err(format!(
                "jaq output makes the result {size} bytes, over max_output_bytes {}; select \
                 less in the expression or lower limit",
                self.read.max_output_bytes
            ));
        }
        Ok(page)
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
