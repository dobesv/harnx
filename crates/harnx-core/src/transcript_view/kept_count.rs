use super::ViewEntry;

pub(super) fn proven_count<T: ViewEntry>(compaction_seq: u64, after: &[T]) -> Option<usize> {
    // A receipt immediately after Compress proves no messages were re-logged.
    // EOF doesn't: the reader may have caught compaction between appends.
    // For nonempty spans, even stable IDs aren't universal provenance. Client
    // admissions can interleave, and live kept messages can lose their IDs.
    let entry = after.first()?;
    (compaction_seq.checked_add(1) == Some(entry.sequence()) && entry.proves_zero_kept())
        .then_some(0)
}
