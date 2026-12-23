//! The few process calls std does not have: starting a child the way cl_kit's `Run/Group.swift`
//! does, signals to its process group, a non-reaping wait, and no SIGPIPE on a pipe. One of the
//! three modules with `unsafe` (`lock` and `paths` are the others).

#![allow(unsafe_code)]

use std::collections::BTreeMap;
#[cfg(target_os = "macos")]
use std::ffi::CString;
use std::io;
#[cfg(target_os = "macos")]
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::{FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::ExitStatus;
use std::time::{Duration, Instant};

/// A child that was started: its pid (also its process group's id) and its two pipe ends.
pub struct Spawned {
    pub pid: u32,
    /// Written to the child's standard input.
    pub stdin: OwnedFd,
    /// Read from the child's standard output.
    pub stdout: OwnedFd,
}

#[cfg(target_os = "macos")]
fn cstring(s: &[u8]) -> io::Result<CString> {
    CString::new(s).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in an argument"))
}

#[cfg(target_os = "macos")]
fn check(rc: libc::c_int) -> io::Result<()> {
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(rc))
    }
}

/// A pipe whose two ends are close-on-exec and numbered 3 or higher (so they can never be
/// mistaken for standard input, output or error, even in a host that closed those).
///
/// Where the platform has `pipe2` (Linux, the BSDs) the close-on-exec flag is set by the call
/// itself. macOS has none, so there the pipe is made first and each end is then copied with
/// `F_DUPFD_CLOEXEC`: for the few microseconds between the two calls the original ends are
/// inheritable by a child that another thread of the host starts at that very moment (the
/// child this module starts is not affected: its spawn closes every descriptor it was not
/// given). The window is the platform's; it is not worth a lock, as the host's own spawns
/// would not take it.
fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as libc::c_int; 2];
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))]
    {
        // SAFETY: `fds` has room for the two descriptors `pipe2` writes.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    )))]
    {
        // SAFETY: `fds` has room for the two descriptors `pipe` writes.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    // SAFETY: both are open descriptors that nothing else owns yet.
    let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    let high = |fd: OwnedFd| -> io::Result<OwnedFd> {
        use std::os::unix::io::AsRawFd;
        // SAFETY: a plain fcntl on an open descriptor; the copy is close-on-exec and >= 3.
        let n = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `n` is a new descriptor that only we own.
        Ok(unsafe { OwnedFd::from_raw_fd(n) })
    };
    Ok((high(r)?, high(w)?))
}

/// Starts `program` (an absolute path) with `args` after its own name, exactly `env` as its
/// environment, `cwd` as its working folder, a pipe on its standard input and output, standard
/// error to `/dev/null`, as the leader of a new process group.
///
/// On macOS this is `posix_spawn` with `POSIX_SPAWN_CLOEXEC_DEFAULT | SETSIGDEF | SETSIGMASK |
/// SETPGROUP`, as cl_kit's `Run/Group.swift` starts its children: **every descriptor of the host
/// is closed in the child** (a host holding a socket, a lock or a pipe never leaks it into
/// `claude`), every signal is back to its default (so SIGTERM ends the child even when the host
/// ignores it) and the signal mask is empty. Elsewhere the standard library starts it, with
/// the same pipes and group, but without the descriptor and signal reset.
pub fn spawn(
    program: &Path,
    args: &[&str],
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> io::Result<Spawned> {
    let (in_r, in_w) = pipe()?;
    let (out_r, out_w) = pipe()?;
    let pid = start(program, args, env, cwd, &in_r, &out_w)?;
    groups::add(pid);
    drop(in_r);
    drop(out_w);
    Ok(Spawned {
        pid,
        stdin: in_w,
        stdout: out_r,
    })
}

#[cfg(target_os = "macos")]
fn start(
    program: &Path,
    args: &[&str],
    env: &BTreeMap<String, String>,
    cwd: &Path,
    stdin: &OwnedFd,
    stdout: &OwnedFd,
) -> io::Result<u32> {
    use std::os::unix::io::AsRawFd;
    use std::ptr;
    let path = cstring(program.as_os_str().as_bytes())?;
    let cwd = cstring(cwd.as_os_str().as_bytes())?;
    let null = cstring(b"/dev/null")?;
    let mut argv_owned = vec![path.clone()];
    for a in args {
        argv_owned.push(cstring(a.as_bytes())?);
    }
    let mut envp_owned = Vec::new();
    for (k, v) in env {
        envp_owned.push(cstring(format!("{k}={v}").as_bytes())?);
    }
    let mut argv: Vec<*mut libc::c_char> =
        argv_owned.iter().map(|c| c.as_ptr() as *mut _).collect();
    argv.push(ptr::null_mut());
    let mut envp: Vec<*mut libc::c_char> =
        envp_owned.iter().map(|c| c.as_ptr() as *mut _).collect();
    envp.push(ptr::null_mut());

    // SAFETY: the attribute and the file-action list are initialised before use and destroyed
    // on every path; the C strings and the pointer arrays outlive the `posix_spawn` call; the
    // descriptors are open ones of ours.
    unsafe {
        let mut attr: libc::posix_spawnattr_t = ptr::null_mut();
        check(libc::posix_spawnattr_init(&mut attr))?;
        let mut actions: libc::posix_spawn_file_actions_t = ptr::null_mut();
        if let Err(e) = check(libc::posix_spawn_file_actions_init(&mut actions)) {
            libc::posix_spawnattr_destroy(&mut attr);
            return Err(e);
        }
        let result = (|| {
            let mut all: libc::sigset_t = std::mem::zeroed();
            libc::sigfillset(&mut all);
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            check(libc::posix_spawnattr_setsigdefault(&mut attr, &all))?;
            check(libc::posix_spawnattr_setsigmask(&mut attr, &none))?;
            check(libc::posix_spawnattr_setpgroup(&mut attr, 0))?;
            let flags = libc::POSIX_SPAWN_CLOEXEC_DEFAULT
                | libc::POSIX_SPAWN_SETSIGDEF
                | libc::POSIX_SPAWN_SETSIGMASK
                | libc::POSIX_SPAWN_SETPGROUP;
            check(libc::posix_spawnattr_setflags(
                &mut attr,
                flags as libc::c_short,
            ))?;
            check(libc::posix_spawn_file_actions_adddup2(
                &mut actions,
                stdin.as_raw_fd(),
                0,
            ))?;
            check(libc::posix_spawn_file_actions_adddup2(
                &mut actions,
                stdout.as_raw_fd(),
                1,
            ))?;
            check(libc::posix_spawn_file_actions_addopen(
                &mut actions,
                2,
                null.as_ptr(),
                libc::O_WRONLY,
                0,
            ))?;
            check(libc::posix_spawn_file_actions_addchdir_np(
                &mut actions,
                cwd.as_ptr(),
            ))?;
            let mut pid: libc::pid_t = 0;
            check(libc::posix_spawn(
                &mut pid,
                path.as_ptr(),
                &actions,
                &attr,
                argv.as_ptr(),
                envp.as_ptr(),
            ))?;
            Ok(pid as u32)
        })();
        libc::posix_spawn_file_actions_destroy(&mut actions);
        libc::posix_spawnattr_destroy(&mut attr);
        result
    }
}

#[cfg(not(target_os = "macos"))]
fn start(
    program: &Path,
    args: &[&str],
    env: &BTreeMap<String, String>,
    cwd: &Path,
    stdin: &OwnedFd,
    stdout: &OwnedFd,
) -> io::Result<u32> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let child = Command::new(program)
        .args(args)
        .env_clear()
        .envs(env)
        .current_dir(cwd)
        .stdin(Stdio::from(stdin.try_clone()?))
        .stdout(Stdio::from(stdout.try_clone()?))
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    // the pid is ours to wait for (`reap`); dropping the handle neither waits nor kills
    Ok(child.id())
}

/// Where the leader of a started child stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leader {
    /// Still running.
    Running,
    /// Ended, and not yet reaped by [`reap`]: its pid is still ours.
    Ended,
    /// Not ours any more (someone else reaped it, or reaping is automatic in this host): its
    /// pid may belong to a stranger now, so **nothing is ever signalled** to it or its group.
    Gone,
}

/// Where the leader `pid` stands: a `waitid` with `WNOWAIT`, which leaves an ended child to
/// be reaped by [`reap`], so its pid stays ours and a signal to its group can never reach a
/// stranger.
pub fn leader(pid: u32) -> Leader {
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
            return if found == pid as libc::pid_t {
                Leader::Ended
            } else {
                Leader::Running
            };
        }
        if io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return Leader::Gone; // ECHILD: not ours to wait for any more
        }
    }
}

/// Waits up to `within` for the leader to stop running (ended or gone).
pub fn wait_ended(pid: u32, within: Duration) -> Leader {
    let until = Instant::now() + within;
    loop {
        let state = leader(pid);
        if state != Leader::Running || Instant::now() >= until {
            return state;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Reaps the leader (a second at most, when it is still running or stuck in the kernel).
/// `None`: it was gone, or did not end in time (the pid is then left alone).
pub fn reap(pid: u32) -> Option<ExitStatus> {
    groups::remove(pid); // first: once it is reaped the pid may be a stranger's
    let until = Instant::now() + Duration::from_secs(1);
    loop {
        let mut status: libc::c_int = 0;
        // SAFETY: a plain `waitpid` on our own child, with a valid out pointer.
        let rc = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, libc::WNOHANG) };
        if rc == pid as libc::pid_t {
            return Some(ExitStatus::from_raw(status));
        }
        if rc < 0 && io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            return None; // ECHILD
        }
        if Instant::now() >= until {
            // stuck in the kernel: reaped later, off this thread
            std::thread::spawn(move || {
                let mut status: libc::c_int = 0;
                // SAFETY: as above, blocking.
                unsafe {
                    libc::waitpid(pid as libc::pid_t, &mut status, 0);
                }
            });
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Sends `signal` to the whole process group led by `pid` (the child was started as its own
/// group's leader), never to anything else: a pid of 1 or less is refused, and so is a leader
/// that is [`Leader::Gone`] (its pid may be a stranger's now). Returns whether it was sent.
pub fn signal_group(pid: u32, signal: i32) -> bool {
    if pid <= 1 || leader(pid) == Leader::Gone {
        return false;
    }
    // SAFETY: a plain syscall; a group id that no longer exists is ESRCH, ignored.
    unsafe {
        libc::kill(-(pid as libc::pid_t), signal);
    }
    true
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

/// The process groups this process started and has not reaped yet, so that a program told to
/// stop can take them with it. They lead groups of their own, so a Ctrl-C in a terminal does not
/// reach them.
pub mod groups {
    use std::sync::atomic::{AtomicI32, Ordering};

    /// More children than this at once are not tracked (the callers run a handful).
    const SLOTS: usize = 64;
    #[allow(clippy::declare_interior_mutable_const)]
    const NONE: AtomicI32 = AtomicI32::new(0);
    static ACTIVE: [AtomicI32; SLOTS] = [NONE; SLOTS];
    static STOPPED_BY: AtomicI32 = AtomicI32::new(0);

    pub(super) fn add(pid: u32) {
        let pid = pid as i32;
        for slot in &ACTIVE {
            if slot
                .compare_exchange(0, pid, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                break;
            }
        }
        // told to stop between the spawn and now: the handler did not see this one
        if STOPPED_BY.load(Ordering::SeqCst) != 0 {
            // SAFETY: a plain syscall on the group of a child that is not reaped yet.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }

    pub(super) fn remove(pid: u32) {
        for slot in &ACTIVE {
            let _ = slot.compare_exchange(pid as i32, 0, Ordering::SeqCst, Ordering::SeqCst);
        }
    }

    /// The signal this process was told to stop by, if it was.
    pub fn stopped_by() -> Option<i32> {
        Some(STOPPED_BY.load(Ordering::SeqCst)).filter(|s| *s != 0)
    }

    /// Runs on whatever thread the signal lands on: only atomics, `kill` and `_exit`, which are
    /// all async-signal-safe.
    extern "C" fn on_signal(signal: libc::c_int) {
        let again = STOPPED_BY.swap(signal, Ordering::SeqCst) != 0;
        for slot in &ACTIVE {
            let pid = slot.load(Ordering::SeqCst);
            if pid > 1 {
                // SAFETY: the group of a child of ours that is not reaped yet.
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                }
            }
        }
        if again {
            // SAFETY: ends the process at once, running nothing of it.
            unsafe { libc::_exit(128 + signal) }
        }
    }

    /// For a command-line program only, never for a library in someone's app: SIGINT, SIGTERM
    /// and SIGHUP kill the running children's groups and are noted ([`stopped_by`]), so that the
    /// run in progress ends, cleans up and lets the program exit. A second one exits at once.
    pub fn stop_with_signals() {
        let handler = on_signal as extern "C" fn(libc::c_int);
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: the action is plain data filled in before use, and the handler keeps to
            // async-signal-safe calls.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = handler as libc::sighandler_t;
                libc::sigemptyset(&mut action.sa_mask);
                libc::sigaction(signal, &action, std::ptr::null_mut());
            }
        }
    }
}

/// The effective user id of this process (a folder shared through the cache must be ours).
pub fn effective_uid() -> u32 {
    // SAFETY: `geteuid` has no failure mode and touches no memory.
    unsafe { libc::geteuid() }
}
