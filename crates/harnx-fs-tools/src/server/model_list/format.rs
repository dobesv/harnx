use super::ListingFacts;
use crate::server::{find_summary, ls_summary, DEFAULT_LS_LIMIT, LS_SCAN_HARD_LIMIT};
use harnx_toolset_server::content::WithAudience;
use rmcp::model::{CallToolResult, ContentBlock, Role};

pub(super) fn legacy(rows: &[String], path: &str, facts: ListingFacts) -> CallToolResult {
    let mut output = rows.join("\n");
    let summary = match facts {
        ListingFacts::Ls {
            scan_count,
            limit_reached,
        } => {
            if rows.is_empty() {
                return CallToolResult::success(vec![ContentBlock::text(format!(
                    "{path} (empty directory)"
                ))]);
            }
            if limit_reached {
                output.push_str(&format!(
                    "\n\n[Truncated at {} entries. Use find_files for targeted search.]",
                    DEFAULT_LS_LIMIT
                ));
            }
            if scan_count >= LS_SCAN_HARD_LIMIT {
                output.push_str(&format!(
                    "\n[Scan stopped at {} entries to prevent excessive I/O.]",
                    LS_SCAN_HARD_LIMIT
                ));
            }
            ls_summary(path, rows.len(), scan_count, limit_reached)
        }
        ListingFacts::Find {
            max_results,
            limit_reached,
            found_any,
        } => {
            if !found_any {
                return CallToolResult::success(vec![ContentBlock::text(
                    "No files found matching pattern",
                )]);
            }
            if limit_reached {
                output.push_str(&format!(
                    "\n\n[Truncated at {max_results} results. Use a more specific pattern.]"
                ));
            }
            find_summary(rows.len(), max_results, limit_reached)
        }
        ListingFacts::NotDirectory => {
            return CallToolResult::error(vec![ContentBlock::text(
                "Not a directory. Use read_file for files.",
            )])
        }
    };
    content_result(output, summary)
}

fn content_result(output: String, summary: String) -> CallToolResult {
    CallToolResult::success(vec![
        ContentBlock::text(output).with_audience(vec![Role::Assistant]),
        ContentBlock::text(summary).with_audience(vec![Role::User]),
    ])
}

pub(super) fn compact_content(
    prefix: &str,
    shown: usize,
    count: usize,
    facts: ListingFacts,
) -> Vec<ContentBlock> {
    compact_content_with_advice(prefix, shown, count, facts, true)
}

pub(super) fn facts_only_content(count: usize, facts: ListingFacts) -> Vec<ContentBlock> {
    let mut content = compact_content_with_advice("", 0, count, facts, false);
    content.truncate(1);
    content
}

fn compact_content_with_advice(
    prefix: &str,
    shown: usize,
    count: usize,
    facts: ListingFacts,
    advice: bool,
) -> Vec<ContentBlock> {
    if matches!(facts, ListingFacts::NotDirectory) {
        return CallToolResult::error(vec![ContentBlock::text(
            "Not a directory. Use read_file for files.",
        )])
        .content;
    }
    let withheld = count - shown;
    let mut notes = Vec::new();
    if withheld > 0 {
        notes.push(format!(
            "{withheld} count-selected entries withheld for response size"
        ));
    }
    append_facts(&mut notes, count, facts);
    if advice && !notes.is_empty() {
        notes.push("Narrow the path or pattern".to_owned());
    }
    let mut output = prefix.to_owned();
    if !notes.is_empty() {
        if !output.is_empty() {
            output.push_str("\n\n");
        }
        output.push_str(&format!("[{}.]", notes.join(". ")));
    }
    content_result(output, format!("Showing {shown} of {count} count-selected entries; {withheld} withheld for response size")).content
}

fn append_facts(notes: &mut Vec<String>, count: usize, facts: ListingFacts) {
    match facts {
        ListingFacts::Ls {
            scan_count,
            limit_reached,
        } => {
            if count == 0 {
                notes.push("Empty directory".to_owned());
            }
            if limit_reached {
                notes.push(format!(
                    "Listing count limit {DEFAULT_LS_LIMIT} reached; more entries exist"
                ));
            }
            if scan_count >= LS_SCAN_HARD_LIMIT {
                notes.push(format!("Scan stopped after {LS_SCAN_HARD_LIMIT} examined entries (including skips); remaining total unknown"));
            }
        }
        ListingFacts::Find {
            max_results,
            limit_reached,
            found_any,
        } => {
            if !found_any {
                notes.push("No files found matching pattern".to_owned());
            }
            if limit_reached {
                notes.push(format!(
                    "Result count limit {max_results} reached; more matches exist, total unknown"
                ));
            }
        }
        ListingFacts::NotDirectory => {}
    }
}
