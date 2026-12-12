use super::{read_bounded, read_strict};
use std::{
    io::Write,
    path::PathBuf,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, ReadBuf};

#[tokio::test]
async fn source_ceiling_accepts_exact_fit_and_rejects_one_more_byte() {
    assert_eq!(read_bounded(&b"abcd"[..], 4).await.unwrap(), b"abcd");
    let error = read_bounded(&b"abcde"[..], 4).await.unwrap_err();
    assert!(error.to_string().contains("4-byte input ceiling"));
    assert!(error
        .to_string()
        .contains("max_output_bytes does not raise"));
}

/// Grow a real file after its first read, when any initial stat is stale.
struct GrowingFile {
    file: tokio::fs::File,
    path: PathBuf,
    bytes_read: usize,
}

impl AsyncRead for GrowingFile {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let poll = Pin::new(&mut self.file).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &poll {
            let read = buf.filled().len() - before;
            if self.bytes_read == 0 && read != 0 {
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&self.path)
                    .unwrap()
                    .write_all(&[b'x'; 128])
                    .unwrap();
            }
            self.bytes_read += read;
        }
        poll
    }
}

#[tokio::test]
async fn source_ceiling_bounds_reads_even_when_file_grows_after_first_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("growing.log");
    std::fs::write(&path, b"abc").unwrap();
    let mut reader = GrowingFile {
        file: tokio::fs::File::open(&path).await.unwrap(),
        path,
        bytes_read: 0,
    };
    let error = read_bounded(&mut reader, 8).await.unwrap_err();
    assert!(error.to_string().contains("8-byte input ceiling"));
    assert_eq!(reader.bytes_read, 9, "must stop at ceiling plus probe byte");
    assert_eq!(std::fs::metadata(&reader.path).unwrap().len(), 131);
}

#[tokio::test]
async fn strict_source_keeps_invalid_utf8_and_unreadable_files_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("invalid.log");
    std::fs::write(&path, b"valid\n\xff\n").unwrap();
    assert_eq!(
        read_strict(&path).await.unwrap_err().kind(),
        std::io::ErrorKind::InvalidData
    );
    assert!(read_strict(&dir.path().join("missing.log")).await.is_err());
}

#[tokio::test]
async fn selected_integrity_command_source_proves_raw_rows_before_display_and_never_waives_read_loss(
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("selected.log");
    std::fs::write(&path, b"\xff\n\x01").unwrap();
    let selected = super::read_command_source(&path, None, Some(1), false)
        .await
        .unwrap();
    assert_eq!(selected, "\x01");
    for (head, tail, grep) in [
        (None, None, false),
        (Some(1), None, false),
        (Some(0), None, true),
    ] {
        assert!(super::read_command_source(&path, head, tail, grep)
            .await
            .is_err());
    }
    std::fs::write(&path, b"valid\n\x01").unwrap();
    let valid = super::read_command_source(&path, None, Some(1), false)
        .await
        .unwrap();
    assert_eq!(
        valid, "valid\n\x01",
        "valid-source formatting order stays unchanged"
    );
    std::fs::remove_file(&path).unwrap();
    assert!(super::read_command_source(&path, Some(0), None, false)
        .await
        .is_err());
}
