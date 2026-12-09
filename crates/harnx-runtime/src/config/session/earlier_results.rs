//! The list of large tool results a compaction removed, added to the summary
//! the model is given.
//!
//! A summary keeps little of a large result, and a model that cannot tell
//! what it already fetched fetches it again. The list names each archived
//! result and where it sits in the log. It is rebuilt from the archived
//! messages for every request, so the log holds no copy of it, and it only
//! changes when a compaction archives more.

use harnx_core::loop_guard::{
    read_arguments, search_arguments, HISTORY_TOOL, RESULT_REPEAT_MIN_BYTES, SEARCH_PLACEHOLDER,
};
use harnx_core::message::{Message, MessageContent};
use harnx_core::safety::format_size;
use harnx_core::tool::ToolResult;
use std::collections::HashSet;

/// At most this many results are listed, the most recent ones.
pub(crate) const LISTED_RESULTS_MAX: usize = 40;

/// The whole note, guidance and omission line included, never grows past this
/// many bytes.
pub(crate) const LIST_MAX_BYTES: usize = 6 * 1024;

/// A call's arguments are cut to this many characters.
const ARGUMENTS_MAX_CHARS: usize = 160;

struct Listed<'a> {
    result: &'a ToolResult,
    entry: Option<usize>,
    bytes: usize,
}

impl Listed<'_> {
    // `history_tool`: the agent can read the result back, so say how.
    fn line(&self, history_tool: bool) -> String {
        let call = &self.result.call;
        let arguments = call.arguments.to_string();
        let shown: String = arguments.chars().take(ARGUMENTS_MAX_CHARS).collect();
        let cut = if shown.len() < arguments.len() {
            "…"
        } else {
            ""
        };
        let found = self.entry.is_some() || call.id.is_some();
        let read = if history_tool && found {
            let read = read_arguments(self.entry, call.id.as_deref());
            match search_arguments(self.entry, call.id.as_deref()) {
                // The search form first; the whole read only as the fallback.
                Some(search) => format!(
                    ": search with {search}, or bounded read of the call and result with {read}"
                ),
                None => format!(": read with {read}"),
            }
        } else {
            String::new()
        };
        format!(
            "- {} {shown}{cut} ({}){read}\n",
            call.name,
            format_size(self.bytes)
        )
    }
}

impl Listed<'_> {
    // Whether the row hands out the search form.
    fn searchable(&self, history_tool: bool) -> bool {
        history_tool && self.result.call.id.is_some()
    }
}

// The line saying how many of the oldest results are left out.
fn omission(count: usize) -> String {
    format!("({count} older results are not listed.)\n")
}

// The closing instructions. `searchable`: some listed row carries a search
// form, so say how to use it; index-only rows get no grep hint.
fn guidance(history_tool: bool, searchable: bool) -> String {
    if !history_tool {
        return String::new();
    }
    let search = if searchable {
        format!(
            "Search a result before reading it: use its `search with` args, replacing \
             {SEARCH_PLACEHOLDER} with a regex (`context` adds surrounding lines). "
        )
    } else {
        String::new()
    };
    format!(
        "{search}Read with `{HISTORY_TOOL}` and the shown args; a bounded read of a call and \
         result may cut previews, and `view=outline` discovers IDs for `select` + \
         `content_pointer`. Repeated bodies become pointers."
    )
}

struct ByteCount(usize);

impl std::io::Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// Size without building the string: the archive can hold megabytes.
fn json_len(value: &serde_json::Value) -> usize {
    let mut count = ByteCount(0);
    match serde_json::to_writer(&mut count, value) {
        Ok(()) => count.0,
        Err(_) => 0,
    }
}

// A result worth listing: large, the tool's own, and not itself a read of
// the log.
fn listable(result: &ToolResult) -> Option<usize> {
    if result.call.name == HISTORY_TOOL || result.output.get("loop_guard").is_some() {
        return None;
    }
    Some(json_len(&result.output)).filter(|bytes| *bytes >= RESULT_REPEAT_MIN_BYTES)
}

fn archived_results(archived: &[Message]) -> Vec<Listed<'_>> {
    // A round compaction kept once is archived again by the next one, under
    // the same call ids.
    let mut seen = HashSet::new();
    let mut listed: Vec<Listed<'_>> = Vec::new();
    for message in archived {
        let MessageContent::ToolCalls(round) = &message.content else {
            continue;
        };
        for result in &round.tool_results {
            if let Some(id) = &result.call.id {
                if !seen.insert(id.as_str()) {
                    continue;
                }
            }
            let Some(bytes) = listable(result) else {
                continue;
            };
            // The same call made again replaces its earlier line.
            listed.retain(|earlier| {
                earlier.result.call.name != result.call.name
                    || earlier.result.call.arguments != result.call.arguments
            });
            listed.push(Listed {
                result,
                entry: message.log_seq,
                bytes,
            });
        }
    }
    listed
}

/// The text to add after the summary, or `None` when no large result was
/// archived. `history_tool` says whether the agent can read one back.
pub(crate) fn earlier_results_note(archived: &[Message], history_tool: bool) -> Option<String> {
    let listed = archived_results(archived);
    if listed.is_empty() {
        return None;
    }
    let total = listed.len();
    let header = "Large tool results from before this summary, oldest first. The summary holds \
                  little of each, and calling the tool again returns the same content, so look \
                  here before fetching something again.\n";
    let candidates: Vec<(String, bool)> = listed
        .iter()
        .rev()
        .take(LISTED_RESULTS_MAX)
        .map(|item| (item.line(history_tool), item.searchable(history_tool)))
        .collect();
    // The guidance depends on the rows that stay, so reserve for the longest
    // form of it, and for the omission line at its widest.
    let reserved = header.len() + guidance(history_tool, true).len() + omission(total).len();
    let mut lines: Vec<&str> = Vec::new();
    let mut searchable = false;
    let mut used = reserved;
    // Newest first while filling the budget, oldest first on the page.
    for (line, can_search) in &candidates {
        if used + line.len() > LIST_MAX_BYTES {
            break;
        }
        used += line.len();
        searchable |= can_search;
        lines.push(line);
    }
    lines.reverse();
    let mut note = String::from(header);
    if lines.len() < total {
        note.push_str(&omission(total - lines.len()));
    }
    note.extend(lines);
    note.push_str(&guidance(history_tool, searchable));
    Some(note)
}

#[cfg(test)]
mod tests {
    use super::*;
    use harnx_core::message::{MessageContentToolCalls, MessageRole};
    use harnx_core::tool::ToolCall;
    use serde_json::{json, Value};

    fn large(seed: &str) -> Value {
        json!({"content": [{"type": "text", "text": seed.repeat(RESULT_REPEAT_MIN_BYTES)}]})
    }

    fn round(entry: Option<usize>, results: Vec<(&str, &str, Value, Value)>) -> Message {
        let results = results
            .into_iter()
            .map(|(id, tool, arguments, output)| {
                ToolResult::new(
                    ToolCall::new(tool.to_string(), arguments, Some(id.to_string()), None),
                    output,
                )
            })
            .collect();
        let content =
            MessageContent::ToolCalls(MessageContentToolCalls::new(results, String::new(), None));
        let mut message = Message::new(MessageRole::Tool, content);
        message.log_seq = entry;
        message
    }

    fn fetch(id: &str, entry: usize, url: &str) -> Message {
        round(
            Some(entry),
            vec![(id, "fetch", json!({"url": url}), large("f"))],
        )
    }

    #[test]
    fn lists_each_large_result_with_the_arguments_that_read_it_back() {
        let archived = vec![
            fetch("c1", 4, "https://example.test/a"),
            round(None, vec![("c2", "grep", json!({"q": "x"}), large("g"))]),
        ];
        let note = earlier_results_note(&archived, true).unwrap();
        // The search form comes first, the bounded read of the call and result second.
        assert!(
            note.contains(
                "- fetch {\"url\":\"https://example.test/a\"} (8.0KB): search with \
                 {\"call_id\":\"c1\",\"index_min\":3,\"view\":\"body\",\"grep\":\"<regex>\"}, \
                 or bounded read of the call and result with \
                 {\"index_min\":3,\"limit\":2,\"call_id\":\"c1\"}\n"
            ),
            "{note}"
        );
        // A message that never got a log entry is found by its call id.
        assert!(
            note.contains(
                "search with {\"call_id\":\"c2\",\"view\":\"body\",\"grep\":\"<regex>\"}, \
                 or bounded read of the call and result with {\"call_id\":\"c2\"}\n"
            ),
            "{note}"
        );
        assert!(note.contains(HISTORY_TOOL));
        assert!(note.contains("Search a result before reading it"), "{note}");
        assert!(note.contains("previews"), "{note}");
        assert!(!note.contains("whole result"), "{note}");
    }

    #[test]
    fn a_row_with_no_call_id_keeps_the_whole_read_and_gets_no_grep_hint() {
        let index_only = ToolResult::new(
            ToolCall::new("fetch".to_string(), json!({"url": "a"}), None, None),
            large("f"),
        );
        let content = MessageContent::ToolCalls(MessageContentToolCalls::new(
            vec![index_only],
            String::new(),
            None,
        ));
        let mut message = Message::new(MessageRole::Tool, content);
        message.log_seq = Some(6);
        let note = earlier_results_note(&[message], true).unwrap();
        assert!(
            note.contains(": read with {\"index_min\":5,\"limit\":2}\n"),
            "{note}"
        );
        assert!(!note.contains("grep"), "{note}");
        assert!(!note.contains("body"), "{note}");
        assert!(!note.contains("search"), "{note}");
        assert!(note.contains(HISTORY_TOOL), "{note}");
    }

    #[test]
    fn leaves_out_small_results_guard_pointers_and_history_reads() {
        let pointer = json!({"loop_guard": "unchanged", "note": "x".repeat(20_000)});
        let archived = vec![round(
            Some(1),
            vec![
                ("c1", "poll", json!({}), json!({"status": "running"})),
                ("c2", "fetch", json!({"url": "a"}), pointer),
                ("c3", HISTORY_TOOL, json!({"limit": 5}), large("h")),
            ],
        )];
        assert_eq!(earlier_results_note(&archived, true), None);
    }

    #[test]
    fn a_round_archived_twice_and_a_call_made_twice_are_listed_once() {
        let archived = vec![
            fetch("c1", 4, "a"),
            // Kept by one compaction, then archived by the next.
            fetch("c1", 9, "a"),
            // The model fetched it again later.
            fetch("c2", 15, "a"),
        ];
        let note = earlier_results_note(&archived, true).unwrap();
        assert_eq!(note.matches("- fetch ").count(), 1, "{note}");
        assert!(note.contains("\"call_id\":\"c2\""), "{note}");
    }

    #[test]
    fn the_list_is_bounded_and_keeps_the_most_recent() {
        let archived: Vec<Message> = (0..200)
            .map(|i| fetch(&format!("c{i}"), i, &format!("https://example.test/{i}")))
            .collect();
        let note = earlier_results_note(&archived, false).unwrap();
        let listed = note.matches("- fetch ").count();
        assert!(listed <= LISTED_RESULTS_MAX, "{listed}");
        assert!(note.len() <= LIST_MAX_BYTES, "{}", note.len());
        assert!(note.contains(&format!("({} older results are not listed.)", 200 - listed)));
        assert!(note.contains("https://example.test/199\""), "{note}");
        assert!(!note.contains("https://example.test/0\""), "{note}");
        // Without the history tool the note does not send the agent to it,
        // or hand it arguments for a tool it cannot call.
        assert!(!note.contains(HISTORY_TOOL));
        assert!(!note.contains("read with"), "{note}");
    }

    #[test]
    fn the_whole_footer_stays_within_its_size_and_item_limits() {
        // Rows that carry both argument forms are long, so rows are dropped
        // before the guidance and omission line push the note past the limit.
        for results in [3, 12, 40, 200] {
            let archived: Vec<Message> = (0..results)
                .map(|i| {
                    fetch(
                        &format!("call-{i}"),
                        10 + i,
                        &format!("https://example.test/{i}"),
                    )
                })
                .collect();
            for history_tool in [true, false] {
                let note = earlier_results_note(&archived, history_tool).unwrap();
                assert!(
                    note.len() <= LIST_MAX_BYTES,
                    "{results} results, history tool {history_tool}: {} bytes",
                    note.len()
                );
                // The newest result always survives; the omission line counts the rest.
                let last = results - 1;
                assert!(
                    note.contains(&format!("https://example.test/{last}\"")),
                    "{note}"
                );
                let listed = note
                    .lines()
                    .filter(|line| line.starts_with("- fetch "))
                    .count();
                assert!(listed <= LISTED_RESULTS_MAX, "{listed}");
                if listed < results {
                    assert!(
                        note.contains(&format!(
                            "({} older results are not listed.)",
                            results - listed
                        )),
                        "{note}"
                    );
                }
            }
        }
        // The list fills its budget rather than stopping early.
        let archived: Vec<Message> = (0..200)
            .map(|i| fetch(&format!("c{i}"), i, &format!("u{i}")))
            .collect();
        let note = earlier_results_note(&archived, true).unwrap();
        assert!(
            note.len() > LIST_MAX_BYTES - 1024,
            "the budget is actually used: {}",
            note.len()
        );
    }

    #[test]
    fn long_arguments_are_cut() {
        let script = "x".repeat(1_000);
        let archived = vec![round(
            Some(2),
            vec![("c1", "bash", json!({"script": script}), large("o"))],
        )];
        let note = earlier_results_note(&archived, true).unwrap();
        assert!(note.contains("…"), "{note}");
        assert!(!note.contains(&"x".repeat(ARGUMENTS_MAX_CHARS)), "{note}");
    }
}
