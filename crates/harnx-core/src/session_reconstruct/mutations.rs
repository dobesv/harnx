//! Shared mutation traversal for payloads and payload-free source references.

use crate::session::SessionLogEntry;

/// Apply one physical row to logical order. `map` receives `None` for a raw
/// row, or its original replacement-document ordinal (including malformed gaps).
/// Replacement mutations are rows, not recursively executed commands.
///
/// Keeping selection and replacement parsing here prevents observer descriptors
/// from drifting from canonical worker replay. `T` need not contain any payload.
pub fn apply_log_mutation<T>(
    effective: &mut Vec<(usize, T)>,
    seq: usize,
    entry: &SessionLogEntry,
    name: &str,
    mut map: impl FnMut(Option<usize>, &SessionLogEntry) -> T,
) {
    match entry {
        SessionLogEntry::Rewind { after_seq } => {
            if !effective.iter().any(|(existing, _)| existing == after_seq) {
                log::warn!("Skipping rewind entry #{seq} in session {name}: after_seq {after_seq} not present in replay state");
                return;
            }
            // Effective order may be [3, 3, 2]; this is not positional truncation.
            effective.retain(|(existing, _)| existing <= after_seq);
        }
        SessionLogEntry::EditEntries {
            from,
            to,
            replacements,
        } => {
            let Some(range) = edit_range(effective, seq, *from, *to, name) else {
                return;
            };
            let parsed = replacements.iter().enumerate().filter_map(|(ordinal, document)| {
                match serde_yaml::from_str::<SessionLogEntry>(document) {
                    Ok(entry) => Some((seq, map(Some(ordinal), &entry))),
                    Err(error) => {
                        log::warn!("Skipping replacement #{ordinal} in edit_entries entry #{seq} for session {name}: {error}");
                        None
                    }
                }
            }).collect::<Vec<_>>();
            effective.splice(range, parsed);
        }
        // These physical records cannot shift logical transcript positions.
        SessionLogEntry::TurnEnd { .. }
        | SessionLogEntry::AdmissionClosed { .. }
        | SessionLogEntry::Unknown => {}
        _ => effective.push((seq, map(None, entry))),
    }
}

fn edit_range<T>(
    effective: &[(usize, T)],
    seq: usize,
    from: usize,
    to: usize,
    name: &str,
) -> Option<std::ops::RangeInclusive<usize>> {
    if from > to {
        log::warn!(
            "Skipping edit_entries entry #{seq} in session {name}: invalid range [{from}, {to}]"
        );
        return None;
    }
    // Deliberately no `to >= seq` check: addressing is by existing rows.
    let Some(start) = effective.iter().position(|(existing, _)| *existing == from) else {
        log::warn!("Skipping edit_entries entry #{seq} in session {name}: from seq {from} not present in replay state");
        return None;
    };
    let Some(end) = effective.iter().rposition(|(existing, _)| *existing == to) else {
        log::warn!("Skipping edit_entries entry #{seq} in session {name}: to seq {to} not present in replay state");
        return None;
    };
    if start > end {
        log::warn!("Skipping edit_entries entry #{seq} in session {name}: range [{from}, {to}] not in replay order");
        return None;
    }
    Some(start..=end)
}
