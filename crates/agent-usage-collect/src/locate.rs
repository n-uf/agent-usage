//! Where `claude` may be: the places cl_audit looks at without running anything.
//!
//! Port of the file-only half of `ClaudeLocator` (cl_audit Sources/ClaudeLocator.swift):
//! 26.11.1's places in 26.11.1's order, then Volta, then nvm's node versions newest first.
//! **Not ported**, because they run programs or read other apps' folders: the login shell's
//! `command -v claude`, `npm config get prefix`, and the Claude app's own copy under
//! Application Support. A host that wants those keeps cl_audit's `ClaudeLocator` and passes the
//! path it found; this module is only for a host that has no locator of its own.
//! The collector never guesses a `claude` on its own: [`crate::cli::AskConfig`] takes the
//! path from the host.

use std::path::{Path, PathBuf};

/// 26.11.1's places in 26.11.1's order: Homebrew, /usr/local, `~/.local/bin` (the native
/// installer), `~/.claude/local`, `~/.npm-global`, `~/.bun`.
pub fn real_candidates(home: &Path) -> Vec<PathBuf> {
    vec![
        PathBuf::from("/opt/homebrew/bin/claude"),
        PathBuf::from("/usr/local/bin/claude"),
        home.join(".local/bin/claude"),
        home.join(".claude/local/claude"),
        home.join(".npm-global/bin/claude"),
        home.join(".bun/bin/claude"),
    ]
}

/// Volta, then nvm's node versions, newest first.
pub fn more_candidates(home: &Path) -> Vec<PathBuf> {
    let mut out = vec![home.join(".volta/bin/claude")];
    out.extend(
        nvm_node_bins(home)
            .into_iter()
            .map(|bin| bin.join("claude")),
    );
    out
}

/// `~/.nvm/versions/node/<version>/bin`, newest version first.
pub fn nvm_node_bins(home: &Path) -> Vec<PathBuf> {
    let root = home.join(".nvm/versions/node");
    let mut names: Vec<String> = std::fs::read_dir(&root)
        .map(|d| {
            d.filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    names.sort_by(|a, b| {
        if newer(a, b) {
            std::cmp::Ordering::Less
        } else if newer(b, a) {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    });
    names
        .into_iter()
        .map(|n| root.join(n).join("bin"))
        .collect()
}

/// "v22.1.0" is newer than "v9.11.2": by number, not by letters.
pub fn newer(a: &str, b: &str) -> bool {
    let (x, y) = (numbers(a), numbers(b));
    for i in 0..x.len().max(y.len()) {
        let p = x.get(i).copied().unwrap_or(0);
        let q = y.get(i).copied().unwrap_or(0);
        if p != q {
            return p > q;
        }
    }
    a > b
}

fn numbers(s: &str) -> Vec<u64> {
    s.split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .filter_map(|p| p.parse().ok())
        .collect()
}

/// A path that is an absolute, existing, executable file.
pub fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.is_absolute()
        && std::fs::metadata(path)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
}

/// The first `claude` of the file-only places that is there and executable.
pub fn find(home: &Path) -> Option<PathBuf> {
    real_candidates(home)
        .into_iter()
        .chain(more_candidates(home))
        .find(|p| is_executable(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_keep_cl_audits_order() {
        let c = real_candidates(Path::new("/Users/ann"));
        assert_eq!(c[0], Path::new("/opt/homebrew/bin/claude"));
        assert_eq!(c[2], Path::new("/Users/ann/.local/bin/claude"));
        assert_eq!(c[5], Path::new("/Users/ann/.bun/bin/claude"));
    }

    #[test]
    fn node_versions_sort_by_number() {
        assert!(newer("v22.1.0", "v9.11.2"));
        assert!(!newer("v9.11.2", "v22.1.0"));
        assert!(newer("v20.10.0", "v20.9.0"));
    }
}
