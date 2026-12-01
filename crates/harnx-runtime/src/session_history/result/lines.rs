use super::{fits, ResultRead};
use serde_json::{json, Value};
use std::collections::VecDeque;

const MATCH_PREFIX_BYTES: usize = 80;

struct LineFit {
    base: Value,
    next: Option<Value>,
    budget: usize,
    structured: bool,
}

#[derive(Clone)]
struct SourceLine<'a> {
    number: usize,
    text: &'a str,
    hit: Option<(usize, usize)>,
}

pub(super) struct ResultLines<'a> {
    rows: Vec<SourceLine<'a>>,
    more: bool,
}

impl<'a> ResultLines<'a> {
    // qual:allow(iosp) — single-pass context merging retains only preceding context and one page of borrowed lines, avoiding an index proportional to source line count.
    pub(super) fn new(text: &'a str, request: &ResultRead) -> Result<Self, String> {
        if text.len() > crate::nats_worker::session_read::SCAN_BYTE_LIMIT {
            return Err("result body exceeds the 8 MiB processing limit; use ordinary YAML byte reads or explicit structural source reads".into());
        }
        let offset = request.offset.unwrap_or(1);
        let context = request.context.unwrap_or(0);
        let limit = request
            .limit
            .unwrap_or(crate::nats_worker::session_read::DEFAULT_READ_LIMIT as usize);
        let mut rows = Vec::new();
        let mut before = VecDeque::new();
        let mut after = 0;
        let mut last = 0;
        for (position, text) in text.split_inclusive('\n').enumerate() {
            let number = position + 1;
            if number < offset.saturating_sub(context) {
                continue;
            }
            let hit = request
                .regex
                .as_ref()
                .map(|regex| regex.find(text))
                .transpose()
                .map_err(|e| format!("grep evaluation failed: {e}; simplify the pattern"))?
                .flatten()
                .map(|m| (m.start(), m.end()));
            let line = SourceLine { number, text, hit };
            if hit.is_some() {
                after = number.saturating_add(context);
                for prior in before.drain(..) {
                    Self::push(&mut rows, prior, offset, &mut last);
                }
            }
            if request.regex.is_none() || hit.is_some() || number <= after {
                Self::push(&mut rows, line.clone(), offset, &mut last);
            }
            before.push_back(line);
            if before.len() > context {
                before.pop_front();
            }
            if rows.len() > limit {
                break;
            }
        }
        let more = rows.len() > limit;
        rows.truncate(limit);
        Ok(Self { rows, more })
    }

    fn push(rows: &mut Vec<SourceLine<'a>>, line: SourceLine<'a>, offset: usize, last: &mut usize) {
        if line.number >= offset && line.number > *last {
            *last = line.number;
            rows.push(line);
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub(super) fn fit(
        &self,
        base: Value,
        next: Option<Value>,
        request: &ResultRead,
        budget: usize,
        structured: bool,
    ) -> Result<Value, String> {
        let rendered: Vec<_> = self
            .rows
            .iter()
            .map(|line| Self::row(line, request, None))
            .collect::<Result<_, _>>()?;
        let whole = self.page(base.clone(), rendered.clone(), next.clone(), request);
        if fits(&whole, budget, structured) {
            return Ok(whole);
        }
        let mut low = 1;
        let mut high = rendered.len().saturating_sub(1);
        let mut best = None;
        while low <= high {
            let mid = low + (high - low) / 2;
            let page = self.page(
                base.clone(),
                rendered[..mid].to_vec(),
                next.clone(),
                request,
            );
            if fits(&page, budget, structured) {
                best = Some(page);
                low = mid + 1;
            } else {
                high = mid - 1;
            }
        }
        if let Some(page) = best {
            return Ok(page);
        }
        let line = self.rows.first().ok_or("result has no source lines")?;
        self.fit_line(
            line,
            request,
            LineFit {
                base,
                next,
                budget,
                structured,
            },
        )
    }

    fn row(
        line: &SourceLine<'_>,
        request: &ResultRead,
        cap: Option<usize>,
    ) -> Result<Value, String> {
        let start = if request.grep.is_some() && cap.is_some() {
            line.hit
                .map_or(0, |(start, _)| start.saturating_sub(MATCH_PREFIX_BYTES))
        } else if line.number == request.offset.unwrap_or(1) {
            request.line_byte_offset.unwrap_or(0)
        } else {
            0
        };
        let mut start = start;
        if request.grep.is_some() {
            while !line.text.is_char_boundary(start) {
                start -= 1;
            }
        } else if start > line.text.len() || !line.text.is_char_boundary(start) {
            return Err(
                "line_byte_offset must be a UTF-8 boundary within the selected line".into(),
            );
        }
        let mut end = cap.map_or(line.text.len(), |n| {
            start.saturating_add(n).min(line.text.len())
        });
        while !line.text.is_char_boundary(end) {
            end -= 1;
        }
        let mut row = json!({"line":line.number,"text":&line.text[start..end],"byte_start":start,"byte_end":end,"line_bytes":line.text.len(),"complete":start == 0 && end == line.text.len(),"matched":line.hit.is_some()});
        if let Some((hit_start, hit_end)) = line.hit {
            row["match_start"] = hit_start.into();
            row["match_end"] = hit_end.into();
        }
        Ok(row)
    }

    // qual:allow(iosp) — binary byte fitting measures each candidate with its exact continuation metadata to preserve the whole-envelope budget.
    fn fit_line(
        &self,
        line: &SourceLine<'_>,
        request: &ResultRead,
        fit: LineFit,
    ) -> Result<Value, String> {
        let LineFit {
            base,
            next,
            budget,
            structured,
        } = fit;
        let mut low = 1;
        let mut high = line.text.len().min(budget);
        let mut best = None;
        while low <= high {
            let mid = low + (high - low) / 2;
            let row = Self::row(line, request, Some(mid))?;
            let page = self.page(base.clone(), vec![row], next.clone(), request);
            if fits(&page, budget, structured) {
                best = Some(page);
                low = mid + 1;
            } else {
                high = mid - 1;
            }
        }
        let page = best.ok_or("result metadata exceeds max_output_bytes; increase the budget")?;
        let row = &page["events"][0]["lines"][0];
        if row["text"] == ""
            || line
                .hit
                .is_some_and(|(start, _)| row["byte_end"].as_u64().unwrap_or(0) <= start as u64)
        {
            return Err(
                "a result character or grep match window does not fit; increase max_output_bytes"
                    .into(),
            );
        }
        Ok(page)
    }

    fn page(
        &self,
        mut base: Value,
        rows: Vec<Value>,
        next: Option<Value>,
        request: &ResultRead,
    ) -> Value {
        let last = rows.last();
        let continuation = if let Some(last) = last {
            let line = last["line"].as_u64().unwrap_or(1) as usize;
            let end = last["byte_end"].as_u64().unwrap_or(0) as usize;
            let partial = end < last["line_bytes"].as_u64().unwrap_or(0) as usize;
            if request.grep.is_none() && partial {
                Some(request.cursor(
                    base["index"].as_u64().unwrap_or(0),
                    base["result_offset"].as_u64().unwrap_or(0) as usize,
                    line,
                    end,
                ))
            } else if self.more || rows.len() < self.rows.len() {
                Some(request.cursor(
                    base["index"].as_u64().unwrap_or(0),
                    base["result_offset"].as_u64().unwrap_or(0) as usize,
                    line.saturating_add(1),
                    0,
                ))
            } else {
                next
            }
        } else {
            next
        };
        let mut recovery = request.cursor(
            base["index"].as_u64().unwrap_or(0),
            base["result_offset"].as_u64().unwrap_or(0) as usize,
            rows.first().and_then(|r| r["line"].as_u64()).unwrap_or(1) as usize,
            0,
        );
        if let Some(args) = recovery.as_object_mut() {
            args.remove("grep");
            args.remove("context");
        }
        let partial = rows.iter().any(|r| r["complete"] == false);
        base["lines"] = json!(rows);
        base["read_arguments"] = recovery;
        json!({"view":"result","events":[base],"truncated":continuation.is_some() || partial,"next_index":continuation.as_ref().map(|args|args["index_min"].clone()),"continuation":continuation})
    }
}
