// SPDX-License-Identifier: MIT OR Apache-2.0

use std::{
    any::Any,
    io,
    os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle},
};

use process_wrap::tokio::{ChildWrapper, JobObjectChild};
use windows::Win32::{
    Foundation::{ERROR_INVALID_PARAMETER, ERROR_MORE_DATA, HANDLE, WAIT_OBJECT_0},
    System::{
        JobObjects::{
            IsProcessInJob, JobObjectBasicProcessIdList, QueryInformationJobObject,
            JOBOBJECT_BASIC_PROCESS_ID_LIST,
        },
        Threading::{
            OpenProcess, WaitForSingleObject, INFINITE, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE,
        },
    },
};

/// Retain process handles before termination: job accounting alone isn't a wait on
/// each helper's process object. In particular, the leader may already be reaped.
// qual:allow(coupling, deh) reason: "process-wrap exposes the job HANDLE only on concrete JobObjectChild, not ChildWrapper"
// qual:allow(unsafe) reason: "the Win32 membership query borrows owned handles and a writable BOOL"
fn members(child: &dyn ChildWrapper) -> io::Result<Vec<OwnedHandle>> {
    let child = (child as &dyn Any)
        .downcast_ref::<JobObjectChild>()
        .ok_or_else(|| io::Error::other("Git child has no JobObject"))?;
    let job = HANDLE(child.job_handle().as_handle().as_raw_handle());
    let mut members = Vec::new();
    for pid in process_ids(job)? {
        let process = match open_process(pid) {
            Ok(Some(process)) => process,
            Ok(None) => continue,
            // A recycled PID can now name a protected process. Recheck membership
            // before reporting access failures, without ignoring a live job member.
            Err(error) => {
                if process_ids(job)?.contains(&pid) {
                    return Err(error);
                }
                continue;
            }
        };
        let mut in_job = windows::core::BOOL::default();
        // SAFETY: both handles remain owned here; in_job is writable for this call.
        unsafe { IsProcessInJob(HANDLE(process.as_raw_handle()), Some(job), &mut in_job) }
            .map_err(io::Error::other)?;
        // A PID can be recycled between enumeration and OpenProcess. Never wait on
        // an unrelated process, even when it happens to have the same PID.
        if in_job.as_bool() {
            members.push(process);
        }
    }
    Ok(members)
}

// qual:allow(unsafe) reason: "QueryInformationJobObject fills aligned storage; only a successful query permits reading its initialized header and IDs"
fn process_ids(job: HANDLE) -> io::Result<Vec<u32>> {
    // usize storage supplies the alignment of ProcessIdList, including on 32-bit Windows.
    let mut storage = vec![
        0usize;
        std::mem::size_of::<JOBOBJECT_BASIC_PROCESS_ID_LIST>()
            / std::mem::size_of::<usize>()
    ];
    loop {
        let bytes =
            u32::try_from(std::mem::size_of_val(storage.as_slice())).map_err(io::Error::other)?;
        // SAFETY: storage is aligned and at least as large as the fixed header.
        let result = unsafe {
            QueryInformationJobObject(
                Some(job),
                JobObjectBasicProcessIdList,
                storage.as_mut_ptr().cast(),
                bytes,
                None,
            )
        };
        match result {
            Ok(()) => {
                // SAFETY: a successful query initialized the header and the returned IDs.
                let list = unsafe { &*storage.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
                let count = list.NumberOfProcessIdsInList as usize;
                let offset = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList);
                let ids = &storage[offset / std::mem::size_of::<usize>()..][..count];
                return ids
                    .iter()
                    .map(|&pid| u32::try_from(pid).map_err(io::Error::other))
                    .collect();
            }
            Err(error) if error.code() == ERROR_MORE_DATA.to_hresult() => {
                // Job membership can grow while queried. No fixed process-count cap.
                storage.resize(
                    storage
                        .len()
                        .checked_mul(2)
                        .ok_or_else(|| io::Error::other("JobObject process list is too large"))?,
                    0,
                );
            }
            Err(error) => return Err(io::Error::other(error)),
        }
    }
}

// qual:allow(unsafe) reason: "OpenProcess needs no borrowed pointers; its successful HANDLE is transferred exactly once into OwnedHandle"
pub(super) fn open_process(pid: u32) -> io::Result<Option<OwnedHandle>> {
    // SAFETY: requests only query/synchronization access to this PID; no pointers.
    match unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        )
    } {
        // SAFETY: OpenProcess returned a new owned handle, closed by OwnedHandle.
        Ok(handle) => Ok(Some(unsafe { OwnedHandle::from_raw_handle(handle.0) })),
        // The process exited between listing it and opening its handle.
        Err(error) if error.code() == ERROR_INVALID_PARAMETER.to_hresult() => Ok(None),
        Err(error) => Err(io::Error::other(error)),
    }
}

fn wait(snapshots: [io::Result<Vec<OwnedHandle>>; 2]) -> tokio::task::JoinHandle<io::Result<()>> {
    tokio::task::spawn_blocking(move || {
        let mut result = Ok(());
        for snapshot in snapshots {
            let members = match snapshot {
                Ok(members) => members,
                Err(error) => {
                    result = Err(error);
                    continue;
                }
            };
            for process in members {
                // SAFETY: process owns a synchronization-capable handle for the whole wait.
                if unsafe { WaitForSingleObject(HANDLE(process.as_raw_handle()), INFINITE) }
                    != WAIT_OBJECT_0
                {
                    result = Err(io::Error::last_os_error());
                }
            }
        }
        result
    })
}

pub(in crate::git) struct Wrapped {
    child: Box<dyn ChildWrapper>,
    shutdown: Option<tokio::task::JoinHandle<io::Result<()>>>,
    reaped: bool,
}

impl From<Box<dyn ChildWrapper>> for Wrapped {
    fn from(child: Box<dyn ChildWrapper>) -> Self {
        Self {
            child,
            shutdown: None,
            reaped: false,
        }
    }
}

impl std::ops::Deref for Wrapped {
    type Target = dyn ChildWrapper;
    fn deref(&self) -> &Self::Target {
        self.child.as_ref()
    }
}

impl std::ops::DerefMut for Wrapped {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.child.as_mut()
    }
}

impl Wrapped {
    pub(super) async fn stop(&mut self) -> io::Result<()> {
        if self.reaped {
            return Ok(());
        }
        if self.shutdown.is_none() {
            let before = members(self.child.as_ref());
            self.child.start_kill()?;
            // Catch members admitted during the first snapshot. The wrapper's
            // whole-job wait below also covers concurrent job membership changes.
            let after = members(self.child.as_ref());
            // Retain this join handle in Running, not in the wait future: a command
            // deadline can cancel wait halfway through shutdown, then call stop.
            self.shutdown = Some(wait([before, after]));
        }
        let child_result = self.child.wait().await;
        let members_result = finish(&mut self.shutdown).await;
        self.reaped = child_result.is_ok() && members_result.is_ok();
        child_result?;
        members_result
    }
}

async fn finish(shutdown: &mut Option<tokio::task::JoinHandle<io::Result<()>>>) -> io::Result<()> {
    std::future::poll_fn(|cx| {
        use std::{future::Future, pin::Pin, task::Poll};
        let pending = shutdown.as_mut().expect("shutdown started before waiting");
        match Pin::new(pending).poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(result) => {
                // A completed JoinHandle must never be polled again, including
                // when execute retries stop after an I/O or join error.
                *shutdown = None;
                Poll::Ready(result.map_err(io::Error::other).and_then(|result| result))
            }
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn failed_shutdown_does_not_leave_a_consumed_join_handle() {
        let mut shutdown = Some(tokio::spawn(async { Err(io::Error::other("wait failed")) }));
        assert_eq!(
            finish(&mut shutdown).await.unwrap_err().to_string(),
            "wait failed"
        );
        assert!(shutdown.is_none());
    }

    #[tokio::test]
    async fn cancelled_shutdown_retains_its_waiter() {
        use std::{future::Future, task::Poll};
        let (send, receive) = tokio::sync::oneshot::channel();
        let mut shutdown = Some(tokio::spawn(async move {
            receive.await.map_err(io::Error::other)
        }));
        {
            let mut pending = Box::pin(finish(&mut shutdown));
            std::future::poll_fn(|cx| {
                assert!(pending.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
        }
        assert!(shutdown.is_some());
        send.send(()).unwrap();
        finish(&mut shutdown).await.unwrap();
        assert!(shutdown.is_none());
    }
}
