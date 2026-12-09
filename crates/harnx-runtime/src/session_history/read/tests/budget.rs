//! Every read path's final provider response, the JSON text block plus the
//! `structuredContent` copy a script gets, fits the effective budget, and a
//! cursor followed under the tightest budget always moves forward.

use super::*;
use crate::nats_worker::session_read::render_event_text;
use crate::session_history::budget::{response_len, ContextHeadroom};

/// Text where nearly every byte grows when escaped, twice: quotes and
/// backslashes, control characters (`\u0001` is six bytes, seven once the
/// text block escapes it again), newlines and multibyte characters.
fn dense(bytes: usize) -> String {
    let unit = "\"\\\u{1}\né漢😀\t<>";
    unit.repeat(bytes / unit.len() + 1)
}

/// Message text that starts with its position, so entries differ.
fn numbered(i: usize, text: &str) -> String {
    format!("{i} {text}")
}

/// One large dense result, whose preview a page cuts to a quarter of the
/// budget, followed by many small dense messages that fill the rest.
fn dense_round() -> Vec<SessionLogEntry> {
    let mut entries = vec![
        message(MessageRole::User, "seeded"),
        tool_calls(&[("d1", "bash")]),
        tool_results(&[("d1", "bash", &dense(200_000))]),
    ];
    entries.extend((0..300).map(|i| message(MessageRole::Assistant, &numbered(i, &dense(1_500)))));
    entries
}

/// A session past its compaction threshold: every read gets the 4 KiB floor.
fn past_threshold() -> Option<ContextHeadroom> {
    Some(ContextHeadroom {
        threshold_tokens: 150_000,
        used_tokens: 400_000,
    })
}

fn request(arguments: Value, headroom: Option<ContextHeadroom>) -> HistoryRead {
    let mut request = HistoryRead::parse(arguments).expect("valid arguments");
    request.limit_to_headroom(headroom);
    request
}

fn respond(
    entries: &[SessionLogEntry],
    arguments: Value,
    headroom: Option<ContextHeadroom>,
    structured: bool,
) -> Result<Value, String> {
    let request = request(arguments, headroom);
    request.page(window(entries, &request), structured)
}

fn assert_fits(page: &Value, structured: bool, budget: usize) {
    let size = response_len(page, structured);
    assert!(size <= budget, "response is {size} bytes, budget {budget}");
}

#[test]
fn dense_pages_and_continuations_fit_in_plain_and_script_mode() {
    let entries = dense_round();
    let full = render_event_text(&entries[2]);
    let middle = (full.len() / 2..)
        .find(|at| full.is_char_boundary(*at))
        .unwrap();
    for structured in [false, true] {
        for budget in [1_024usize, 4_096, 32_768, 100_000] {
            let page = respond(
                &entries,
                json!({"max_output_bytes": budget}),
                None,
                structured,
            )
            .unwrap();
            assert_fits(&page, structured, budget);
            // A page filled close to its budget, not shrunk to nothing.
            let size = response_len(&page, structured);
            assert!(size > budget * 3 / 5, "{size} of {budget}");
            assert!(!page["events"].as_array().unwrap().is_empty());

            let rest = respond(
                &entries,
                json!({
                    "entry_index": 3,
                    "byte_offset": middle,
                    "max_output_bytes": budget,
                }),
                None,
                structured,
            )
            .unwrap();
            assert_fits(&rest, structured, budget);
            let size = response_len(&rest, structured);
            assert!(size > budget * 3 / 5, "continuation {size} of {budget}");
        }
    }
}

#[test]
fn jaq_output_is_measured_as_the_response_it_becomes() {
    let entries = dense_round();
    for structured in [false, true] {
        let near = respond(
            &entries,
            json!({"jaq": "map(.text)", "max_output_bytes": 8_192}),
            None,
            structured,
        )
        .unwrap();
        assert_fits(&near, structured, 8_192);
        let over = respond(
            &entries,
            json!({"jaq": "map(.text + .text + .text)", "max_output_bytes": 8_192}),
            None,
            structured,
        )
        .unwrap_err();
        assert!(over.contains("over max_output_bytes 8192"), "{over}");

        // A budget between the bare page's size and the response's: only
        // measuring the whole response (escaping, script copy) rejects it.
        // One short entry, so every budget here reads the same page.
        let short = [message(MessageRole::User, "seeded")];
        let quotes = json!({"jaq": "[range(1500)] | map(\"\\\"\") | add"});
        let mut roomy = quotes.clone();
        roomy["max_output_bytes"] = json!(307_200);
        let page = respond(&short, roomy, None, structured).unwrap();
        let (bare, whole) = (page.to_string().len(), response_len(&page, structured));
        let between = (bare + whole) / 2;
        assert!(
            bare < between && between < whole,
            "{bare} {between} {whole}"
        );
        let mut tight = quotes.clone();
        tight["max_output_bytes"] = json!(between);
        let over = respond(&short, tight, None, structured).unwrap_err();
        assert!(
            over.contains(&format!("over max_output_bytes {between}")),
            "{over}"
        );
        let mut exact = quotes;
        exact["max_output_bytes"] = json!(whole);
        let page = respond(&short, exact, None, structured).unwrap();
        assert_fits(&page, structured, whole);

        let clamped = respond(
            &entries,
            json!({"jaq": "map(.text + .text + .text)"}),
            past_threshold(),
            structured,
        )
        .unwrap_err();
        assert!(clamped.contains("compaction threshold"), "{clamped}");
    }
}

#[test]
fn the_default_is_32_kib_and_300_kib_is_honoured_with_room() {
    let entries = dense_round();
    let roomy = Some(ContextHeadroom {
        threshold_tokens: 1_000_000,
        used_tokens: 10_000,
    });
    for structured in [false, true] {
        let default = respond(&entries, json!({}), roomy, structured).unwrap();
        assert_fits(&default, structured, 32_768);
        assert!(default.get("budget").is_none());

        let large = respond(
            &entries,
            json!({"max_output_bytes": 307_200}),
            roomy,
            structured,
        )
        .unwrap();
        assert_fits(&large, structured, 307_200);
        assert!(response_len(&large, structured) > 131_072);
        assert!(large.get("budget").is_none());
    }
}

#[test]
fn a_clamped_read_reports_its_budget_and_threshold_zero_does_not_clamp() {
    let entries = dense_round();
    for structured in [false, true] {
        let page = respond(
            &entries,
            json!({"max_output_bytes": 65_536}),
            past_threshold(),
            structured,
        )
        .unwrap();
        assert_fits(&page, structured, 4_096);
        assert_eq!(
            page["budget"],
            json!({"requested": 65_536, "applied": 4_096, "reason": "context_headroom"})
        );

        // 40k tokens left: a quarter of 132,000 bytes is 33,000.
        let near = Some(ContextHeadroom {
            threshold_tokens: 150_000,
            used_tokens: 110_000,
        });
        let page = respond(
            &entries,
            json!({"max_output_bytes": 65_536}),
            near,
            structured,
        )
        .unwrap();
        assert_fits(&page, structured, 33_000);
        assert_eq!(page["budget"]["applied"], 33_000);

        let disabled = Some(ContextHeadroom {
            threshold_tokens: 0,
            used_tokens: 10_000_000,
        });
        let page = respond(
            &entries,
            json!({"max_output_bytes": 65_536}),
            disabled,
            structured,
        )
        .unwrap();
        assert!(page.get("budget").is_none());
        assert!(response_len(&page, structured) > 32_768);
    }
}

/// Follow the legacy cursors from a clamped page's omitted range to the end
/// of the entry: every step fits 4 KiB, advances, and the slices put back
/// together are the entry's text.
#[test]
fn legacy_continuations_make_progress_under_the_4_kib_clamp() {
    // Big enough for dozens of 4 KiB steps, small enough to re-render fast.
    let entries = vec![
        message(MessageRole::User, "seeded"),
        tool_calls(&[("d1", "bash")]),
        tool_results(&[("d1", "bash", &dense(60_000))]),
    ];
    let full = render_event_text(&entries[2]);
    for structured in [false, true] {
        let page = respond(&entries, json!({}), past_threshold(), structured).unwrap();
        assert_fits(&page, structured, 4_096);
        let range = &page["omitted_ranges"][0];
        let mut offset = range["start"].as_u64().unwrap() as usize;
        let mut rebuilt = full[..offset].to_string();
        let mut calls = 0;
        loop {
            let rest = respond(
                &entries,
                json!({"entry_index": 3, "byte_offset": offset}),
                past_threshold(),
                structured,
            )
            .unwrap();
            assert_fits(&rest, structured, 4_096);
            assert_eq!(rest["budget"]["applied"], 4_096);
            let text = rest["text"].as_str().unwrap();
            assert!(!text.is_empty(), "no progress at {offset}");
            rebuilt.push_str(text);
            calls += 1;
            assert!(calls < 1_000, "too many calls");
            match rest["continuation"]["byte_offset"].as_u64() {
                Some(next) => {
                    assert!(next as usize > offset);
                    offset = next as usize;
                }
                None => break,
            }
        }
        assert_eq!(rebuilt, full);
        assert!(calls > 30, "only {calls} continuation steps");
    }
}

/// Sequential paging under the clamp: `next_index` always moves on and
/// every entry is seen.
#[test]
fn sequential_pages_make_progress_under_the_4_kib_clamp() {
    let entries: Vec<_> = (0..40)
        .map(|i| message(MessageRole::User, &numbered(i, &dense(300))))
        .collect();
    for structured in [false, true] {
        let mut start = 1u64;
        let mut seen = Vec::new();
        loop {
            let page = respond(
                &entries,
                json!({"index_min": start}),
                past_threshold(),
                structured,
            )
            .unwrap();
            assert_fits(&page, structured, 4_096);
            let found = indexes(&page);
            assert!(!found.is_empty(), "no progress at {start}");
            seen.extend(found);
            match page["next_index"].as_u64() {
                Some(next) => {
                    assert!(next > start);
                    start = next;
                }
                None => break,
            }
        }
        assert_eq!(seen, (1..=40).collect::<Vec<_>>());
    }
}

#[test]
fn a_script_page_just_over_budget_drops_an_entry_instead_of_failing() {
    // Small entries: the whole window's bare page is far below the budget,
    // but the script response (the page escaped into the text block and
    // repeated as `structuredContent`) is a few bytes over it.
    let entries: Vec<SessionLogEntry> = (0..12)
        .map(|i| message(MessageRole::Assistant, &numbered(i, &"x".repeat(60))))
        .collect();
    let whole = respond(&entries, json!({}), None, true).unwrap();
    let whole_events = whole["events"].as_array().unwrap().len();
    assert_eq!(whole_events, entries.len());
    let size = response_len(&whole, true);
    for over in [1, 7, 40] {
        let budget = size - over;
        let page = respond(&entries, json!({"max_output_bytes": budget}), None, true)
            .unwrap_or_else(|error| panic!("{over} bytes over: {error}"));
        assert_fits(&page, true, budget);
        let events = page["events"].as_array().unwrap().len();
        assert!((1..whole_events).contains(&events), "{events} events");
    }
}

#[test]
fn a_clamped_page_just_over_budget_drops_an_entry_instead_of_failing() {
    // The clamp adds a `budget` field to the page after the shared reader
    // fits it. A window whose bare page fits the clamped budget but whose
    // annotated response is a few bytes over must still drop an entry
    // rather than refit the same page until the refits run out.
    let clamped = request(json!({}), past_threshold()).budget;
    assert!(clamped.clamped());
    let mut checked = [0; 2];
    for (mode, structured) in [false, true].into_iter().enumerate() {
        for (count, width) in [(4, 60), (8, 60), (12, 60), (12, 190)] {
            for pad in 0..400 {
                let mut entries: Vec<SessionLogEntry> = (0..count)
                    .map(|i| message(MessageRole::Assistant, &numbered(i, &"x".repeat(width))))
                    .collect();
                entries.push(message(MessageRole::Assistant, &"y".repeat(pad)));
                let whole = respond(&entries, json!({}), None, structured).unwrap();
                let annotated = response_len(&clamped.annotate(whole), structured);
                if !(clamped.applied + 1..=clamped.applied + 8).contains(&annotated) {
                    continue;
                }
                checked[mode] += 1;
                let page = respond(&entries, json!({}), past_threshold(), structured)
                    .unwrap_or_else(|error| {
                        panic!("{count} entries, pad {pad}, {annotated} bytes: {error}")
                    });
                assert_fits(&page, structured, clamped.applied);
                assert_eq!(page["budget"]["applied"], clamped.applied);
                let events = page["events"].as_array().unwrap().len();
                assert!((1..entries.len()).contains(&events), "{events} events");
            }
        }
    }
    assert!(
        checked.iter().all(|hits| *hits > 0),
        "no window landed just over the clamped budget: {checked:?}"
    );
}
