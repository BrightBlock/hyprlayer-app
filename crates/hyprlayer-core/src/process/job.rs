use std::io;

use tokio::process::Child;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
    JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, QueryInformationJobObject,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

pub fn resume_process(pid: u32) -> io::Result<()> {
    // SAFETY: the snapshot handle is closed below; `entry` is sized as the API requires.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
    let mut resumed = false;
    // SAFETY: `snapshot` is live and `entry` outlives each call.
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: a null handle is checked; a thread handle is closed once.
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if !thread.is_null() {
                // WHY: 0 is a thread that already ran, such as one security software injected, not the held one.
                resumed |= !matches!(unsafe { ResumeThread(thread) }, 0 | u32::MAX);
                unsafe { CloseHandle(thread) };
            }
        }
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    if resumed {
        Ok(())
    } else {
        Err(io::Error::other("no suspended thread to resume"))
    }
}

pub struct JobObject(HANDLE);

unsafe impl Send for JobObject {}
unsafe impl Sync for JobObject {}

impl JobObject {
    pub fn kill_on_close() -> io::Result<Self> {
        Self::with_limits(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)
    }

    // WHY: breakaway stays off, since Git's `sh` takes everything it starts out of a job that permits it.
    pub fn without_limits() -> io::Result<Self> {
        Self::with_limits(0)
    }

    /// For a terminal: a process started with `CREATE_BREAKAWAY_FROM_JOB` is meant to outlive it.
    pub fn kill_on_close_allowing_breakaway() -> io::Result<Self> {
        Self::with_limits(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK)
    }

    // WHY: a finished run's leftovers (a git daemon) outlive its job's handle, as on Unix.
    pub fn keep_on_close(&self) {
        if let Err(e) = self.set_limits(0) {
            tracing::warn!("a finished run's processes end with its job: {e}");
        }
    }

    fn with_limits(flags: u32) -> io::Result<Self> {
        // SAFETY: Null parameters create an unnamed job; Drop owns the handle.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = Self(handle);
        job.set_limits(flags)?;
        Ok(job)
    }

    fn set_limits(&self, flags: u32) -> io::Result<()> {
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = flags;
        // SAFETY: `info` matches the requested class and outlives the call.
        let ok = unsafe {
            SetInformationJobObject(
                self.0,
                JobObjectExtendedLimitInformation,
                std::ptr::addr_of!(info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn adopt(&self, child: &Child) -> io::Result<()> {
        let handle = child
            .raw_handle()
            .ok_or_else(|| io::Error::other("child already reaped"))?;
        self.adopt_raw(handle as HANDLE)
    }

    /// The caller keeps `process` open for the duration of the call.
    pub(crate) fn adopt_raw(&self, process: HANDLE) -> io::Result<()> {
        // SAFETY: the caller guarantees `process` is a live process handle.
        let ok = unsafe { AssignProcessToJobObject(self.0, process) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn terminate(&self) {
        // SAFETY: we own this job handle.
        unsafe { TerminateJobObject(self.0, 1) };
    }

    /// True once every process in the job has exited, and with it closed its handles.
    pub fn is_empty(&self) -> bool {
        self.active_processes() == Some(0)
    }

    pub fn active_processes(&self) -> Option<u32> {
        let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `info` matches the requested class and outlives the call.
        let ok = unsafe {
            QueryInformationJobObject(
                self.0,
                JobObjectBasicAccountingInformation,
                std::ptr::addr_of_mut!(info).cast(),
                std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(info.ActiveProcesses)
    }

    pub fn members(&self) -> Vec<(u32, String)> {
        #[repr(C)]
        struct PidList {
            assigned: u32,
            listed: u32,
            pids: [usize; 256],
        }
        let mut list: PidList = unsafe { std::mem::zeroed() };
        // SAFETY: `PidList` has JOBOBJECT_BASIC_PROCESS_ID_LIST's layout with a longer array, sized below.
        let ok = unsafe {
            QueryInformationJobObject(
                self.0,
                JobObjectBasicProcessIdList,
                std::ptr::addr_of_mut!(list).cast(),
                std::mem::size_of::<PidList>() as u32,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Vec::new();
        }
        let pids = &list.pids[..(list.listed as usize).min(list.pids.len())];
        let names = image_names();
        pids.iter()
            .map(|&pid| pid as u32)
            .map(|pid| (pid, names.get(&pid).cloned().unwrap_or_default()))
            .collect()
    }
}

fn image_names() -> std::collections::HashMap<u32, String> {
    // SAFETY: the snapshot handle is closed below; `entry` is sized as the API requires.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Default::default();
    }
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut names = std::collections::HashMap::new();
    // SAFETY: `snapshot` is live and `entry` outlives each call.
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    while more {
        let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
        names.insert(
            entry.th32ProcessID,
            String::from_utf16_lossy(&entry.szExeFile[..len]),
        );
        more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    names
}

impl Drop for JobObject {
    fn drop(&mut self) {
        // SAFETY: we own this handle and only close it once.
        unsafe { CloseHandle(self.0) };
    }
}
