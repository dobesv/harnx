//! Reserve space for matching lines before spending the remaining bytes on context.
use super::{passage::Passage, ranking, Search, MAX_CONTEXT, MAX_HITS};
use crate::script_result::script_result;
use crate::script_search::{match_item, prefixed};
use crate::server::{
    format_size, json, path_prefix, CallToolResult, ContentBlock, ErrorData, ResultStyle, Role,
    SearchFilesParams, SearchLine, Value, DEFAULT_MAX_BYTES,
};
use harnx_toolset_server::content::WithAudience;

const SYNTAX_HITS: usize = 10;
const NOTICE_SPACE: usize = 1024;

impl Passage {
    fn row(&self, style: ResultStyle, line: usize, text: &str) -> Value {
        let is_match = line == self.line;
        if style == ResultStyle::Script {
            let mut row = match_item(&self.path, line, text, is_match);
            if is_match {
                row["group"] = json!(self.group);
                if let Some(name) = &self.symbol {
                    row["symbol"] = json!(name);
                }
            }
            return row;
        }
        let row = SearchLine::Row {
            path: self.path.clone(),
            line,
            text: text.to_owned(),
            is_match,
        };
        Value::String(row.model_text())
    }

    fn heading(&self) -> String {
        match &self.symbol {
            Some(name) => format!("[{}] {name}", self.group),
            None => format!("[{}]", self.group),
        }
    }
}

impl Search {
    pub(super) fn render(
        &self,
        selected: ranking::Selection,
        direct: Option<&[u8]>,
        style: ResultStyle,
    ) -> Result<CallToolResult, ErrorData> {
        let given = self.params.path.as_deref();
        let prefix = path_prefix(given, &self.path);
        let mut passages = Vec::new();
        for (i, hit) in selected.hits.into_iter().enumerate() {
            self.budget.check()?;
            let name = hit.path.display().to_string();
            let path = match (style, direct, given) {
                (ResultStyle::Script, Some(_), Some(file)) => file.to_owned(),
                (ResultStyle::Script, _, _) => prefixed(prefix.as_deref(), &name),
                _ => name,
            };
            let reopened;
            let bytes = match direct {
                Some(bytes) => bytes,
                None => {
                    reopened = self.reopen(&hit)?;
                    &reopened
                }
            };
            passages.push(self.passage(hit, bytes, path, i < SYNTAX_HITS));
        }
        Ok(finish(passages, selected.total, style, &self.params))
    }
}

fn row_size(row: &Value) -> usize {
    // Model lines share a JSON string. The two quotes on a serialized line
    // pay for the escaped newline. Structured rows need one array separator.
    row.to_string().len() + usize::from(!row.is_string())
}

fn fit(passages: &mut Vec<Passage>, style: ResultStyle) -> bool {
    let mut remaining = DEFAULT_MAX_BYTES - NOTICE_SPACE;
    let mut cut = false;
    passages.retain(|p| {
        let mut size = row_size(&p.row(style, p.line, &p.text));
        if style == ResultStyle::Model {
            size += row_size(&Value::String(p.heading()));
        }
        cut |= size > remaining;
        remaining = remaining.saturating_sub(size);
        !cut
    });
    for p in passages {
        let mut lines = std::mem::take(&mut p.context);
        lines.sort_by_key(|(n, _)| n.abs_diff(p.line));
        for (line, text) in lines {
            let size = row_size(&p.row(style, line, &text));
            if size > remaining {
                cut = true;
                break;
            }
            remaining -= size;
            p.context.push((line, text));
        }
    }
    cut
}

fn finish(
    mut passages: Vec<Passage>,
    total: usize,
    style: ResultStyle,
    params: &SearchFilesParams,
) -> CallToolResult {
    let mut notes = Vec::new();
    if params.max_results.is_some_and(|n| n > MAX_HITS) {
        notes.push(format!("max_results capped at {MAX_HITS} files"));
    }
    if params.context_lines.is_some_and(|n| n > MAX_CONTEXT) {
        notes.push(format!("context_lines capped at {MAX_CONTEXT} per side"));
    }
    if fit(&mut passages, style) {
        notes.push(format!(
            "output truncated to {}",
            format_size(DEFAULT_MAX_BYTES)
        ));
    }
    let summary = if total == 0 {
        "No matches found".to_string()
    } else {
        format!(
            "Ranked search selected {} of {total} matching files",
            passages.len()
        )
    };
    if passages.len() < total {
        notes.push(summary.clone());
    }
    let mut rows = Vec::new();
    for mut p in passages {
        if style == ResultStyle::Model {
            rows.push(Value::String(p.heading()));
        }
        let mut lines = std::mem::take(&mut p.context);
        lines.push((p.line, std::mem::take(&mut p.text)));
        lines.sort_by_key(|(line, _)| *line);
        rows.extend(lines.iter().map(|(line, text)| p.row(style, *line, text)));
    }
    if style == ResultStyle::Script {
        return script_result(
            json!({"matches":rows,"notes":notes,"exit_code":i32::from(total == 0)}),
            summary,
        );
    }
    if total == 0 {
        notes.push(summary.clone());
    }
    let output = rows
        .iter()
        .filter_map(Value::as_str)
        .chain(notes.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    CallToolResult::success(vec![
        ContentBlock::text(output).with_audience(vec![Role::Assistant]),
        ContentBlock::text(summary).with_audience(vec![Role::User]),
    ])
}
