use super::*;

fn metadata(archives: Vec<ArchiveBounds>) -> ReplayMetadata {
    let rows = [
        SessionLogEntry::Clear,
        SessionLogEntry::Compress {
            prompt: "summary".into(),
        },
    ];
    let raw: Vec<_> = rows
        .iter()
        .zip(1..)
        .map(|(entry, seq)| EntryDescriptor::classify(EntrySource::Raw(seq), entry, &[]))
        .collect();
    ReplayMetadata {
        effective: raw.clone(),
        raw,
        default_view_start: 0,
        compaction: None,
        archives,
        context_tokens: None,
        attention_sequence: 0,
        has_raw_unknown: false,
    }
}

#[test]
fn resolve_compaction_uses_recorded_archive_bounds() {
    let bounds = ArchiveBounds {
        compaction_seq: 2,
        from_seq: 1,
        earlier_compaction: None,
    };
    let mut metadata = metadata(vec![bounds]);
    resolve_compaction(&mut metadata).unwrap();
    assert_eq!(metadata.default_view_start, 2);
    let layout = metadata.compaction.unwrap();
    assert_eq!((layout.from_seq, layout.to_seq), (1, 1));
}

#[test]
fn resolve_compaction_fails_without_recorded_archive_bounds() {
    let mut metadata = metadata(Vec::new());
    let error = resolve_compaction(&mut metadata).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Observer archive bounds missing for compaction 2"
    );
    assert!(metadata.compaction.is_none());
}
