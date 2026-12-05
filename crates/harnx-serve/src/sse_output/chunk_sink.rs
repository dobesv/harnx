use super::{disconnected, OutputChunk};
use bytes::Bytes;
use std::io::{self, Write};
use tokio::sync::mpsc;

pub(super) struct ChunkSink {
    pub(super) tx: mpsc::Sender<io::Result<OutputChunk>>,
    pub(super) buffer: Vec<u8>,
    pub(super) chunk_bytes: usize,
}

impl Write for ChunkSink {
    fn write(&mut self, mut bytes: &[u8]) -> io::Result<usize> {
        if self.tx.is_closed() {
            return Err(disconnected());
        }
        let len = bytes.len();
        while !bytes.is_empty() {
            let count = bytes.len().min(self.chunk_bytes - self.buffer.len());
            self.buffer.extend_from_slice(&bytes[..count]);
            bytes = &bytes[count..];
            if self.buffer.len() == self.chunk_bytes {
                self.flush()?;
            }
        }
        Ok(len)
    }
    fn flush(&mut self) -> io::Result<()> {
        if !self.buffer.is_empty() {
            let bytes = Bytes::from(std::mem::replace(
                &mut self.buffer,
                Vec::with_capacity(self.chunk_bytes),
            ));
            super::producer::report_queue(&self.tx, bytes.len(), self.chunk_bytes);
            self.tx
                .blocking_send(Ok(OutputChunk {
                    bytes,
                    end: false,
                    terminal: false,
                    unit_end: false,
                    accepted: None,
                    delivered: None,
                    admission: None,
                }))
                .map_err(|_| disconnected())?;
        }
        Ok(())
    }
}
