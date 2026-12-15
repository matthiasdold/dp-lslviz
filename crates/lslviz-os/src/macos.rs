//! macOS: functions from libSystem (linked into every macOS program),
//! declared by hand following the SDK headers named below.

use std::ffi::c_void;
use std::io;

/// `struct timeval` (sys/_types/_timeval.h): `time_t` seconds, then
/// `suseconds_t` (32 bit) microseconds, padded to 16 bytes like in C.
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct TimeVal {
    sec: i64,
    usec: i32,
}

impl TimeVal {
    fn seconds(self) -> f64 {
        self.sec as f64 + f64::from(self.usec) * 1e-6
    }
}

/// `struct rusage` (sys/resource.h): two `timeval`s, then 14 `long`s we
/// don't read. 144 bytes, as in C.
#[repr(C)]
#[derive(Default)]
struct RUsage {
    user: TimeVal,
    system: TimeVal,
    rest: [i64; 14],
}

/// `struct proc_taskinfo` (sys/proc_info.h), 96 bytes. Its CPU times are in
/// Mach ticks (not ns on Apple silicon), so CPU time comes from `getrusage`.
#[repr(C)]
#[derive(Default)]
struct ProcTaskInfo {
    virtual_size: u64,
    resident_size: u64,
    total_user: u64,
    total_system: u64,
    threads_user: u64,
    threads_system: u64,
    policy: i32,
    faults: i32,
    pageins: i32,
    cow_faults: i32,
    messages_sent: i32,
    messages_received: i32,
    syscalls_mach: i32,
    syscalls_unix: i32,
    csw: i32,
    threadnum: i32,
    numrunning: i32,
    priority: i32,
}

unsafe extern "C" {
    // sys/resource.h
    fn getrusage(who: i32, usage: *mut RUsage) -> i32;
    // unistd.h: no arguments, can't fail.
    safe fn getpid() -> i32;
    // libproc.h: returns the number of bytes written, or ≤ 0 on failure.
    fn proc_pidinfo(pid: i32, flavor: i32, arg: u64, buffer: *mut c_void, size: i32) -> i32;
    // pthread/qos.h: returns 0 or an error number. Only plain numbers in,
    // so safe to call.
    safe fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
}

const RUSAGE_SELF: i32 = 0;
const PROC_PIDTASKINFO: i32 = 4;
/// `QOS_CLASS_UTILITY`: work the user doesn't wait on directly; below the
/// default class, above "background" (which also throttles I/O).
const QOS_CLASS_UTILITY: u32 = 0x11;

pub fn process_cpu_seconds() -> Option<f64> {
    let mut usage = RUsage::default();
    // SAFETY: the signature matches sys/resource.h; `usage` is a live,
    // writable `#[repr(C)]` copy of `struct rusage` of the full C size.
    let rc = unsafe { getrusage(RUSAGE_SELF, &mut usage) };
    (rc == 0).then(|| usage.user.seconds() + usage.system.seconds())
}

pub fn resident_bytes() -> Option<u64> {
    let mut info = ProcTaskInfo::default();
    let size = std::mem::size_of::<ProcTaskInfo>() as i32;
    // SAFETY: the signature matches libproc.h; `info` is a live, writable
    // `#[repr(C)]` copy of `struct proc_taskinfo`, and `size` is its exact
    // size, so the kernel writes at most that many bytes.
    let written = unsafe {
        proc_pidinfo(
            getpid(),
            PROC_PIDTASKINFO,
            0,
            std::ptr::from_mut(&mut info).cast::<c_void>(),
            size,
        )
    };
    (written == size).then_some(info.resident_size)
}

pub fn lower_current_thread_priority() -> io::Result<()> {
    match pthread_set_qos_class_self_np(QOS_CLASS_UTILITY, 0) {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structs_have_the_c_sizes() {
        assert_eq!(std::mem::size_of::<RUsage>(), 144);
        assert_eq!(std::mem::size_of::<ProcTaskInfo>(), 96);
    }
}
