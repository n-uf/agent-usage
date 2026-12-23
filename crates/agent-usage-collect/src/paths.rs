//! Where things are for the person this process runs as, asked of the system and never of the
//! environment: a worker started with a throwaway `$HOME` or `$TMPDIR` must find the same
//! folders and, above all, the same locks as an app of the same person. One of the three modules
//! with `unsafe`.

#![allow(unsafe_code)]

use crate::process::effective_uid;
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

/// Everything this library keeps under the system's temporary folder.
const TEMP_NAME: &str = "n-uf-au/v2";

fn refused(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, why.to_string())
}

/// The home folder in the user database for the effective user, whatever `$HOME` says.
pub fn real_home_dir() -> io::Result<PathBuf> {
    let mut buf = vec![0 as libc::c_char; 4096];
    loop {
        // SAFETY: `passwd` is plain data that the call fills in.
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: every pointer is valid for the call, and `buf`, which the entry's strings
        // point into, outlives their use below.
        let rc = unsafe {
            libc::getpwuid_r(
                effective_uid(),
                &mut entry,
                buf.as_mut_ptr(),
                buf.len(),
                &mut found,
            )
        };
        if rc == libc::ERANGE && buf.len() < 1 << 20 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        if found.is_null() || entry.pw_dir.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no entry in the user database",
            ));
        }
        // SAFETY: a NUL-terminated string inside `buf`.
        let dir = unsafe { std::ffi::CStr::from_ptr(entry.pw_dir) };
        let dir = PathBuf::from(std::ffi::OsString::from_vec(dir.to_bytes().to_vec()));
        return if dir.is_absolute() {
            Ok(dir)
        } else {
            Err(io::Error::new(io::ErrorKind::NotFound, "no home folder"))
        };
    }
}

/// `link/` is looked at through the link; `link` is the link. Also the one spelling of a path
/// that several processes hash.
pub(crate) fn without_slash(path: &Path) -> PathBuf {
    path.components().collect()
}

/// The user's own temporary folder on macOS, from `confstr`, never `$TMPDIR`. It is always there,
/// whether or not the caller may `make` anything.
#[cfg(target_vendor = "apple")]
fn user_temp_base(_make: bool) -> io::Result<PathBuf> {
    let mut buf = vec![0u8; 1024];
    // SAFETY: the call writes at most `buf.len()` bytes, its NUL included.
    let n = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    if n < 2 || n > buf.len() {
        return Err(io::Error::last_os_error());
    }
    buf.truncate(n - 1);
    let base = PathBuf::from(std::ffi::OsString::from_vec(buf));
    own_folder(&base)?;
    Ok(base)
}

/// `$XDG_RUNTIME_DIR` when it is what the specification says (the user's own, `0700`), else a
/// protected folder of the user's in `/tmp`, made when absent if the caller may `make` it.
#[cfg(not(target_vendor = "apple"))]
fn user_temp_base(make: bool) -> io::Result<PathBuf> {
    let given = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    if let Some(dir) = given.and_then(|d| private_runtime_dir(&d)) {
        return Ok(dir);
    }
    let dir = PathBuf::from(format!("/tmp/n-uf-au-{}", effective_uid()));
    if make {
        make_private(&dir)?;
    } else {
        own_folder(&dir)?;
    }
    Ok(dir)
}

/// `given` without a slash at its end, when it is a plain folder of this user's, `0700`. (With
/// the slash a link would be looked at through.)
#[cfg(any(test, not(target_vendor = "apple")))]
fn private_runtime_dir(given: &Path) -> Option<PathBuf> {
    let dir = without_slash(given);
    let private = fs::symlink_metadata(&dir)
        .is_ok_and(|m| m.is_dir() && m.uid() == effective_uid() && m.mode() & 0o777 == 0o700);
    (dir.is_absolute() && private).then_some(dir)
}

/// `path` is a plain folder (not a link) of this user's that nobody else can write to.
pub(crate) fn own_folder(path: &Path) -> io::Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() {
        return Err(refused("a link or not a folder"));
    }
    if meta.uid() != effective_uid() {
        return Err(refused("the folder belongs to another user"));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(refused("the folder can be written to by others"));
    }
    Ok(meta)
}

/// Makes `path` (its parent must be there) owner-only, or checks and tightens the one there.
pub(crate) fn make_private(path: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = own_folder(path)?;
    if meta.mode() & 0o777 != 0o700 {
        fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    }
    Ok(())
}

/// Makes each folder of `below` under `base` owner-only; `base` itself must be there.
pub(crate) fn make_private_below(base: &Path, below: &str) -> io::Result<PathBuf> {
    let mut path = base.to_path_buf();
    for part in below.split('/') {
        path.push(part);
        make_private(&path)?;
    }
    Ok(path)
}

/// `below` under `base` when each folder on the way is there and this user's own. Makes nothing.
fn existing_below(base: &Path, below: &str) -> Option<PathBuf> {
    let mut path = base.to_path_buf();
    for part in below.split('/') {
        path.push(part);
        own_folder(&path).ok()?;
    }
    Some(path)
}

/// The folder of the refresh locks, made when absent: the same for every process of this user,
/// app or command, whatever their environment. The locks in it hold no data, and the system
/// empties the folder in its own time.
pub fn user_temp_lock_root() -> io::Result<PathBuf> {
    make_private_below(&user_temp_base(true)?, &format!("{TEMP_NAME}/locks"))
}

/// The exchange root of a program that has no folder of its own to keep readings in (the
/// command): temporary, private to the user, made when absent.
pub fn standalone_exchange_root() -> io::Result<PathBuf> {
    make_private_below(&user_temp_base(true)?, &standalone())
}

/// [`standalone_exchange_root`] for a caller that only reads: `None` when it is not there (or not
/// safe to use), and nothing is made.
pub fn existing_standalone_exchange_root() -> Option<PathBuf> {
    existing_below(&user_temp_base(false).ok()?, &standalone())
}

fn standalone() -> String {
    format!("{TEMP_NAME}/cli")
}

/// The exchange root an app publishes: its own folder in the user's application data
/// (`~/Library/Application Support/<folder>` on macOS, `~/.local/share/<folder>` elsewhere).
/// `folder` is a single name the caller chose. Nothing is looked up or made.
pub fn application_exchange_root(home: &Path, folder: &str) -> Option<PathBuf> {
    let single = !folder.is_empty() && !folder.starts_with('.') && !folder.contains(['/', '\0']);
    let data = if cfg!(target_vendor = "apple") {
        "Library/Application Support"
    } else {
        ".local/share"
    };
    (single && home.is_absolute()).then(|| home.join(data).join(folder))
}

/// An id of this machine, for keys that must differ between machines. It is only ever hashed
/// ([`agent_usage_model::v2::local_seat_key`]) and is in no file or result.
pub fn machine_id() -> Option<String> {
    #[cfg(target_vendor = "apple")]
    {
        let mut id = [0u8; 16];
        let wait = libc::timespec {
            tv_sec: 2,
            tv_nsec: 0,
        };
        // SAFETY: `id` has the 16 bytes of a uuid_t, and `wait` outlives the call.
        let rc = unsafe { libc::gethostuuid(id.as_mut_ptr(), &wait) };
        (rc == 0 && id != [0u8; 16]).then(|| id.iter().map(|b| format!("{b:02x}")).collect())
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        ["/etc/machine-id", "/var/lib/dbus/machine-id"]
            .iter()
            .filter_map(|p| fs::read_to_string(p).ok())
            .map(|s| s.trim().to_string())
            .find(|s| s.len() >= 16 && s.bytes().all(|c| c.is_ascii_hexdigit()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_does_not_move_them() {
        let (home, locks) = (real_home_dir().unwrap(), user_temp_lock_root().unwrap());
        assert!(home.is_absolute());
        assert!(locks.ends_with("n-uf-au/v2/locks"));
        assert_eq!(own_folder(&locks).unwrap().mode() & 0o777, 0o700);
        assert!(standalone_exchange_root()
            .unwrap()
            .ends_with("n-uf-au/v2/cli"));
        if cfg!(target_vendor = "apple") {
            let base = user_temp_base(true).unwrap();
            assert!(base.starts_with("/var/folders") || base.starts_with("/private/var/folders"));
        }
        // the one that only looks finds the one that was made
        assert_eq!(
            existing_standalone_exchange_root(),
            standalone_exchange_root().ok()
        );
    }

    #[test]
    fn a_caller_that_only_reads_makes_no_folder() {
        let dir = crate::cli::TempDir::make().unwrap();
        assert_eq!(existing_below(&dir.0, &standalone()), None);
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
        // part of the way is there
        fs::create_dir(dir.0.join("n-uf-au")).unwrap();
        assert_eq!(existing_below(&dir.0, &standalone()), None);
        assert_eq!(fs::read_dir(dir.0.join("n-uf-au")).unwrap().count(), 0);
        let made = make_private_below(&dir.0, &standalone()).unwrap();
        assert_eq!(existing_below(&dir.0, &standalone()), Some(made.clone()));
        // and one that others can write to is not used
        fs::set_permissions(&made, std::os::unix::fs::PermissionsExt::from_mode(0o777)).unwrap();
        assert_eq!(existing_below(&dir.0, &standalone()), None);
    }

    #[test]
    fn a_runtime_folder_is_the_folder_itself_with_or_without_a_slash() {
        let dir = crate::cli::TempDir::make().unwrap();
        let real = dir.0.join("run");
        make_private(&real).unwrap();
        let slashed = |p: &Path| PathBuf::from(format!("{}/", p.display()));
        for given in [real.clone(), slashed(&real)] {
            let got = private_runtime_dir(&given).unwrap();
            assert_eq!(got.as_os_str(), real.as_os_str());
        }
        let link = dir.0.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(private_runtime_dir(&link), None);
        assert_eq!(private_runtime_dir(&slashed(&link)), None);
        fs::set_permissions(&real, std::os::unix::fs::PermissionsExt::from_mode(0o750)).unwrap();
        assert_eq!(private_runtime_dir(&real), None);
    }

    #[test]
    fn an_app_names_one_folder_of_its_own() {
        let home = Path::new("/home/ann");
        let root = application_exchange_root(home, "sample").unwrap();
        assert!(root.starts_with(home) && root.ends_with("sample"));
        for bad in ["", "..", ".hidden", "a/b", "a\0b"] {
            assert!(application_exchange_root(home, bad).is_none(), "{bad:?}");
        }
        assert!(application_exchange_root(Path::new("home"), "sample").is_none());
    }

    #[test]
    fn a_folder_that_is_not_ones_own_is_refused() {
        assert!(own_folder(Path::new("/definitely/not/here")).is_err());
        assert!(own_folder(Path::new("/etc/hosts")).is_err());
        let dir = crate::cli::TempDir::make().unwrap();
        let link = dir.0.join("link");
        std::os::unix::fs::symlink(&dir.0, &link).unwrap();
        assert!(own_folder(&dir.0).is_ok());
        assert!(own_folder(&link).is_err());
        assert!(make_private(&link).is_err());
        let open = dir.0.join("open");
        fs::create_dir(&open).unwrap();
        fs::set_permissions(&open, std::os::unix::fs::PermissionsExt::from_mode(0o777)).unwrap();
        assert!(make_private(&open).is_err());
    }

    #[test]
    fn the_machine_says_which_it_is_every_time_the_same() {
        assert_eq!(machine_id(), machine_id());
    }
}
