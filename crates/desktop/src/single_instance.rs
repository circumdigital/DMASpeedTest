use std::{ffi::OsString, io, mem, os::windows::ffi::OsStringExt, path::PathBuf, ptr};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, FILETIME, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        Threading::{
            CreateMutexW, GetCurrentProcess, GetCurrentProcessId, GetProcessTimes, OpenProcess,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
            QueryFullProcessImageNameW, ReleaseMutex, TerminateProcess, WaitForSingleObject,
        },
    },
    UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW},
};

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

struct StartupLock(Handle);

impl Drop for StartupLock {
    fn drop(&mut self) {
        unsafe { ReleaseMutex(self.0.0) };
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

fn created_at(process: HANDLE) -> io::Result<u64> {
    let mut created: FILETIME = unsafe { mem::zeroed() };
    let mut exited = created;
    let mut kernel = created;
    let mut user = created;
    if unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

pub fn replace_previous() -> io::Result<bool> {
    let name = wide(r"Local\DmaSpeedTest.Startup");
    let mutex = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
    if mutex.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mutex = Handle(mutex);
    match unsafe { WaitForSingleObject(mutex.0, 30_000) } {
        WAIT_OBJECT_0 | WAIT_ABANDONED => {}
        WAIT_TIMEOUT => {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Another instance is still starting",
            ));
        }
        _ => return Err(io::Error::last_os_error()),
    }
    let _lock = StartupLock(mutex);
    let executable = std::env::current_exe()?;
    let filename = executable
        .file_name()
        .ok_or_else(|| io::Error::other("Missing executable name"))?;
    let current_id = unsafe { GetCurrentProcessId() };
    let current_created = created_at(unsafe { GetCurrentProcess() })?;
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let snapshot = Handle(snapshot);
    let mut entry: PROCESSENTRY32W = unsafe { mem::zeroed() };
    entry.dwSize = mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut found = unsafe { Process32FirstW(snapshot.0, &mut entry) };
    let mut previous = Vec::new();
    while found != 0 {
        let length = entry
            .szExeFile
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(entry.szExeFile.len());
        let process_name = OsString::from_wide(&entry.szExeFile[..length]);
        if entry.th32ProcessID != current_id && process_name.eq_ignore_ascii_case(filename) {
            let process = unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
                    0,
                    entry.th32ProcessID,
                )
            };
            if process.is_null() {
                let error = io::Error::last_os_error();
                // A process may exit between enumeration and OpenProcess.
                if error.raw_os_error() != Some(ERROR_INVALID_PARAMETER as i32) {
                    return Err(error);
                }
            } else {
                let process = Handle(process);
                let mut path = vec![0u16; 32768];
                let mut length = path.len() as u32;
                if unsafe {
                    QueryFullProcessImageNameW(process.0, 0, path.as_mut_ptr(), &mut length)
                } == 0
                {
                    return Err(io::Error::last_os_error());
                }
                let path = PathBuf::from(OsString::from_wide(&path[..length as usize]));
                if path
                    .as_os_str()
                    .eq_ignore_ascii_case(executable.as_os_str())
                {
                    let created = created_at(process.0)?;
                    if (created, entry.th32ProcessID) > (current_created, current_id) {
                        return Ok(false);
                    }
                    previous.push(process);
                }
            }
        }
        found = unsafe { Process32NextW(snapshot.0, &mut entry) };
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
        return Err(error);
    }
    for process in previous {
        if unsafe { WaitForSingleObject(process.0, 0) } == WAIT_OBJECT_0 {
            continue;
        }
        if unsafe { TerminateProcess(process.0, 0) } == 0 {
            let error = io::Error::last_os_error();
            if unsafe { WaitForSingleObject(process.0, 0) } != WAIT_OBJECT_0 {
                return Err(error);
            }
        }
        match unsafe { WaitForSingleObject(process.0, 10_000) } {
            WAIT_OBJECT_0 => {}
            WAIT_TIMEOUT => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "The previous instance did not exit",
                ));
            }
            _ => return Err(io::Error::last_os_error()),
        }
    }
    Ok(true)
}

pub fn show_error(error: &io::Error) {
    let title = wide("DMA Speed Test");
    let message = wide(&format!("Unable to close the previous instance: {error}"));
    unsafe {
        MessageBoxW(
            ptr::null_mut(),
            message.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        )
    };
}
