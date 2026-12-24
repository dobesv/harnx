//! Windows counterpart of Linux's parent-death signal.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
};
use windows::Win32::System::Threading::WaitForSingleObject;

/// A job object that kills its processes when its only handle closes. Windows
/// closes a process's handles however it ends, so a child in this job can't
/// outlive the process that holds it.
///
/// Only direct children join the job. What they spawn breaks away, as it does
/// from Linux's parent-death signal, and is theirs to clean up.
pub(super) struct KillOnCloseJob(Option<OwnedHandle>);

impl KillOnCloseJob {
    /// Without a job, children still run but may outlive this process.
    pub(super) fn new() -> Self {
        Self(
            create()
                .inspect_err(|error| {
                    log::warn!(
                        "child processes may outlive harnx: cannot create a job object: {error}"
                    );
                })
                .ok(),
        )
    }

    /// Tie the lifetime of the process behind `process` to this job. The
    /// caller's child keeps the handle open for the call; `None` means the
    /// child has already been reaped.
    ///
    /// The child is already running when it joins, so a harnx that dies
    /// between its start and this call leaves it behind. Creating the child
    /// suspended would close that gap, but then something has to resume it:
    /// Tokio's `Child` doesn't expose the main thread to resume, and a resume
    /// that fails leaves a child that never runs, which is worse than one
    /// that is occasionally left running.
    // qual:allow(unsafe) reason: "Win32 job assignment and a zero-timeout poll; both borrow handles that stay open for the call"
    pub(super) fn adopt(&self, process: Option<RawHandle>) {
        let (Some(job), Some(process)) = (&self.0, process) else {
            return;
        };
        let process = HANDLE(process);
        // SAFETY: both handles stay open for the call.
        let assigned = unsafe { AssignProcessToJobObject(HANDLE(job.as_raw_handle()), process) };
        if let Err(error) = assigned {
            // A process that has already exited can't join a job.
            // SAFETY: the process handle is open, and a zero timeout only polls it.
            if unsafe { WaitForSingleObject(process, 0) } != WAIT_OBJECT_0 {
                log::warn!("child process may outlive harnx: cannot add it to a job: {error}");
            }
        }
    }
}

// qual:allow(unsafe) reason: "Win32 job creation; the new handle moves into OwnedHandle once and the limits struct outlives the call"
fn create() -> io::Result<OwnedHandle> {
    // No security attributes, so children can't inherit the handle. An
    // inherited copy would keep the job open after this process exits.
    // SAFETY: both arguments are optional; the returned handle is owned here.
    let job = unsafe {
        let job = CreateJobObjectW(None, PCWSTR::null()).map_err(io::Error::other)?;
        OwnedHandle::from_raw_handle(job.0)
    };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
    // SAFETY: the pointer and size describe `limits`, which outlives the call.
    unsafe {
        SetInformationJobObject(
            HANDLE(job.as_raw_handle()),
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        )
    }
    .map_err(io::Error::other)?;
    Ok(job)
}
