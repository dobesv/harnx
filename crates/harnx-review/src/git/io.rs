// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{Output, Running};
use crate::{
    error::{Error, Result},
    policy,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

pub(super) async fn collect(
    child: &mut Running,
    max: usize,
    input: Option<&[u8]>,
) -> Result<Output> {
    let stdout = child.0.stdout().take().ok_or_else(Error::internal)?;
    let stderr = child.0.stderr().take().ok_or_else(Error::internal)?;
    let stdin = child.0.stdin().take();
    // Feed refspecs/transactions while draining both bounded pipes, under the same deadline.
    let (stdout, _, ()) = tokio::try_join!(
        bounded_read(stdout, max),
        bounded_read(stderr, max),
        write_input(stdin, input)
    )?;
    let status = child
        .0
        .inner_mut()
        .wait()
        .await
        .map_err(|_| Error::internal())?;
    Ok(Output {
        success: status.success(),
        stdout,
    })
}

async fn write_input(
    stdin: Option<tokio::process::ChildStdin>,
    input: Option<&[u8]>,
) -> Result<()> {
    if let Some(bytes) = input {
        let mut stdin = stdin.ok_or_else(Error::internal)?;
        stdin
            .write_all(bytes)
            .await
            .map_err(|_| Error::internal())?;
    }
    Ok(())
}

async fn bounded_read(mut reader: impl AsyncRead + Unpin, max: usize) -> Result<Vec<u8>> {
    let mut result = Vec::new();
    let mut buf = [0u8; policy::IO_BUFFER_BYTES];
    loop {
        let n = reader.read(&mut buf).await.map_err(|_| Error::internal())?;
        if n == 0 {
            return Ok(result);
        }
        if result.len() + n > max {
            return Err(Error::limit("Git output limit exceeded"));
        }
        result.extend_from_slice(&buf[..n]);
    }
}
