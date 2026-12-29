//! Descriptor hygiene for child processes.

use std::io;
use std::os::unix::process::CommandExt;
use std::process::Command;

/// Descriptors opened by another thread between the bound scan and the fork are allocated at the lowest free
/// number: they fill holes at or below the scanned maximum, or land just above it once those are full. This
/// headroom covers descriptors opened in that window without looping towards a huge `RLIMIT_NOFILE`.
const RACE_HEADROOM: i32 = 64;

fn highest_open_fd() -> i32 {
    if let Ok(entries) = std::fs::read_dir("/dev/fd") {
        let mut highest = 2;
        for entry in entries.flatten() {
            if let Some(fd) = entry.file_name().to_str().and_then(|name| name.parse::<i32>().ok()) {
                highest = highest.max(fd);
            }
        }
        return highest;
    }
    let mut highest = 2;
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    let cap =
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0 && limit.rlim_cur != libc::RLIM_INFINITY {
            limit.rlim_cur.min(65536) as i32
        } else {
            65536
        };
    for fd in 3..cap {
        if unsafe { libc::fcntl(fd, libc::F_GETFD) } != -1 {
            highest = fd;
        }
    }
    highest
}

fn descriptor_bound() -> u32 {
    (highest_open_fd().saturating_add(RACE_HEADROOM)).max(2) as u32
}

unsafe fn mark_range(from: u32, to: u32) {
    for fd in from..=to {
        // SAFETY: fcntl only changes this process's descriptor flags; a closed descriptor returns EBADF.
        unsafe { libc::fcntl(fd as libc::c_int, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
}

/// Set `FD_CLOEXEC` on every open descriptor above 2. Does not close any descriptor, so std's own exec-error
/// pipe keeps working.
///
/// # Safety
///
/// Only async-signal-safe calls: call between fork and exec.
unsafe fn mark_above_two(bound: u32) -> io::Result<()> {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: close_range only changes descriptor flags in this process; it covers any descriptor opened
        // after `bound` was computed, including the highest possible number.
        if unsafe { libc::close_range(3, u32::MAX, libc::CLOSE_RANGE_CLOEXEC as libc::c_int) } == 0 {
            return Ok(());
        }
    }
    unsafe { mark_range(3, bound) };
    Ok(())
}

/// Register a `pre_exec` step marking every open descriptor above 2 close-on-exec. The bound is computed here,
/// before the fork, so the child only does bounded work.
pub fn close_inherited_descriptors(command: &mut Command) {
    let bound = descriptor_bound();
    // SAFETY: the closure runs between fork and exec and calls only fcntl/close_range.
    unsafe {
        command.pre_exec(move || mark_above_two(bound));
    }
}
