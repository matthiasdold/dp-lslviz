//! Linux: CPU time and memory from `/proc` (plain file reads, no `unsafe`),
//! priority through glibc's `setpriority`.

use std::io;

/// Nice value for background threads: 0 is normal, 19 the lowest. Each step
/// is about 1.25× less CPU share under contention, so +10 is about 1/9 of a
/// normal thread's share. Unprivileged processes may always raise their own
/// nice value (lower their priority), never lower it again.
const BACKGROUND_NICE: i32 = 10;

pub fn process_cpu_seconds() -> Option<f64> {
    // /proc/self/stat: fields 14 and 15 are utime and stime in clock ticks.
    // The process name (field 2) may contain spaces, so split after its ')'.
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let rest = stat.get(stat.rfind(')')? + 2..)?;
    let mut fields = rest.split_whitespace().skip(11); // field 3 is the first here
    let utime: f64 = fields.next()?.parse().ok()?;
    let stime: f64 = fields.next()?.parse().ok()?;
    // Ticks are 1/100 s ("USER_HZ") on every Linux platform we target.
    Some((utime + stime) / 100.0)
}

pub fn resident_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib * 1024)
}

// Declarations matching glibc's <unistd.h> and <sys/resource.h>. Neither
// function takes a pointer, so both are `safe fn`: calling them can't break
// memory safety, they just return a number.
unsafe extern "C" {
    /// The calling thread's id (glibc ≥ 2.30; Ubuntu 22.04 has 2.35).
    safe fn gettid() -> i32;
    /// `setpriority(which, who, prio)`; returns 0, or -1 and sets `errno`.
    safe fn setpriority(which: i32, who: u32, prio: i32) -> i32;
}

/// `which` value: `who` is a process id, which Linux also accepts for a
/// thread id, and then changes only that thread.
const PRIO_PROCESS: i32 = 0;

pub fn lower_current_thread_priority() -> io::Result<()> {
    let tid = gettid();
    let tid = u32::try_from(tid).map_err(|_| io::Error::other("negative thread id"))?;
    if setpriority(PRIO_PROCESS, tid, BACKGROUND_NICE) == 0 {
        Ok(())
    } else {
        // `last_os_error` reads `errno`, which glibc keeps per thread.
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This thread's nice value, from /proc (field 19 of its stat line).
    fn own_nice() -> i32 {
        let stat = std::fs::read_to_string("/proc/thread-self/stat").expect("stat");
        let rest = &stat[stat.rfind(')').expect("')'") + 2..];
        rest.split_whitespace()
            .nth(16) // field 3 is the first here
            .expect("nice field")
            .parse()
            .expect("number")
    }

    #[test]
    fn lowering_sets_nice_of_this_thread_only() {
        let outer = own_nice();
        let inner = std::thread::spawn(|| {
            lower_current_thread_priority().expect("setpriority");
            own_nice()
        })
        .join()
        .expect("thread");
        assert_eq!(inner, outer.max(BACKGROUND_NICE));
        assert_eq!(own_nice(), outer, "other threads keep their priority");
    }
}
