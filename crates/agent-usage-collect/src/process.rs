//! The few process calls std does not have: signals to a process group, a non-reaping wait,
//! and no SIGPIPE on a pipe. One of the two modules with `unsafe`.

#![allow(unsafe_code)]

use std::os::unix::io::RawFd;

/// The leader `pid` has ended (and is not yet reaped by us), or is already gone.
/// A `waitid` with `WNOWAIT`: it leaves the child to be reaped by `Child::wait`, so its pid
/// stays ours and a signal to its group can never reach a stranger.
pub fn leader_ended(pid: u32) -> bool {
    loop {
        // SAFETY: `info` is plain data, filled by the call; `pid` is our own child's.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if rc == 0 {
            #[cfg(target_vendor = "apple")]
            let found = info.si_pid;
            // SAFETY: reading the field `waitid` just wrote.
            #[cfg(not(target_vendor = "apple"))]
            let found = unsafe { info.si_pid() };
            return found == pid as libc::pid_t;
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return true; // ECHILD: not ours to wait for any more
        }
    }
}

/// Sends `signal` to the whole process group led by `pid` (the child was started as its own
/// group's leader), never to anything else: a pid of 1 or less is refused.
pub fn signal_group(pid: u32, signal: i32) {
    if pid > 1 {
        // SAFETY: a plain syscall; a group id that no longer exists is ESRCH, ignored.
        unsafe {
            libc::kill(-(pid as libc::pid_t), signal);
        }
    }
}

/// A write to a pipe whose reader is gone must fail with an error, not kill the host with
/// SIGPIPE. On macOS this is a flag of the descriptor; elsewhere the signal is ignored for
/// the process, as cl_kit's `Runs` does.
pub fn no_sigpipe(fd: RawFd) {
    #[cfg(target_vendor = "apple")]
    {
        // SAFETY: `fd` is an open pipe end of ours.
        unsafe {
            libc::fcntl(fd, libc::F_SETNOSIGPIPE, 1);
        }
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        let _ = fd;
        // SAFETY: setting a disposition to ignore is always sound.
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        }
    }
}
