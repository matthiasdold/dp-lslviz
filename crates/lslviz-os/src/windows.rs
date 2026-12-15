//! Windows: Win32 functions from kernel32.dll, declared by hand (the
//! signatures and structs follow the Windows SDK headers named below).
//! Rust's standard library links kernel32 already.

use std::ffi::c_void;
use std::io;

/// `HANDLE`: an opaque pointer-sized value.
type Handle = *mut c_void;
/// `BOOL`: 0 = failed (details from `GetLastError`), anything else = ok.
type Bool = i32;

/// `FILETIME` (minwinbase.h): a 64-bit count of 100 ns units in two halves.
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct FileTime {
    low: u32,
    high: u32,
}

impl FileTime {
    fn seconds(self) -> f64 {
        ((u64::from(self.high) << 32) | u64::from(self.low)) as f64 * 1e-7
    }
}

/// `PROCESS_MEMORY_COUNTERS` (psapi.h). `SIZE_T` is `usize`.
#[repr(C)]
#[derive(Default)]
struct ProcessMemoryCounters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    // Pseudo-handles meaning "this process" / "this thread": no arguments,
    // never fail and need no closing, so they are safe to call.
    safe fn GetCurrentProcess() -> Handle;
    safe fn GetCurrentThread() -> Handle;
    // processthreadsapi.h
    fn GetProcessTimes(
        process: Handle,
        creation: *mut FileTime,
        exit: *mut FileTime,
        kernel: *mut FileTime,
        user: *mut FileTime,
    ) -> Bool;
    // processthreadsapi.h. Takes a handle, no pointers to memory: the
    // pseudo-handle is always valid, so declared safe.
    safe fn SetThreadPriority(thread: Handle, priority: i32) -> Bool;
    // psapi.h; the `K32` name lives in kernel32 since Windows 7, so no
    // psapi.lib is needed.
    fn K32GetProcessMemoryInfo(
        process: Handle,
        counters: *mut ProcessMemoryCounters,
        cb: u32,
    ) -> Bool;
}

/// `THREAD_PRIORITY_BELOW_NORMAL` (processthreadsapi.h). Deliberately not
/// `THREAD_MODE_BACKGROUND_BEGIN`, which also lowers the thread's memory
/// and I/O priority: our spectra would then page-fault on their history.
const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;

pub fn process_cpu_seconds() -> Option<f64> {
    let mut creation = FileTime::default();
    let mut exit = FileTime::default();
    let mut kernel = FileTime::default();
    let mut user = FileTime::default();
    // SAFETY: the signature matches processthreadsapi.h; the four pointers
    // point to live, writable `FILETIME`s on our stack (layout `#[repr(C)]`,
    // two u32 like the C struct), and Windows writes nothing else.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    (ok != 0).then(|| kernel.seconds() + user.seconds())
}

pub fn resident_bytes() -> Option<u64> {
    let mut counters = ProcessMemoryCounters::default();
    let size = std::mem::size_of::<ProcessMemoryCounters>() as u32;
    counters.cb = size;
    // SAFETY: the signature matches psapi.h; `counters` is a live, writable
    // `#[repr(C)]` copy of `PROCESS_MEMORY_COUNTERS`, and `size` is its exact
    // size, so Windows writes at most that many bytes.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    (ok != 0).then_some(counters.working_set_size as u64)
}

pub fn lower_current_thread_priority() -> io::Result<()> {
    if SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error()) // reads GetLastError
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn structs_have_the_c_sizes() {
        assert_eq!(std::mem::size_of::<FileTime>(), 8);
        assert_eq!(std::mem::size_of::<ProcessMemoryCounters>(), 72);
    }
}
