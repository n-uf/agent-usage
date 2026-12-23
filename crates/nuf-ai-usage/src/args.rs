//! The command line. Every value that reaches a file or a program is checked here, and an error
//! names the option and never repeats the value.

use std::path::{Path, PathBuf};
use std::time::Duration;

pub const USAGE: &str = "\
usage: nuf-ai-usage version [--json]
       nuf-ai-usage discover --json [--home DIR]
       nuf-ai-usage read --json [--cached-only | --wait] [options]

read reports the usage limits of the products found on this machine.
  --cached-only        only what is in the readings already there (the default)
  --wait               ask a source whose reading is older than --max-age, in the foreground
  --vendor NAME        only this vendor (anthropic, openai, google)
  --product NAME       only this product (claude, codex, antigravity)
  --config-dir DIR     only this Claude Code folder
  --max-age SECONDS    how old a reading may be to count as fresh (300)
  --timeout SECONDS    the time for everything --wait does (30)
  --owner-root DIR     where this caller keeps its readings (a private temporary folder)
  --peer-root DIR      another program's readings to look at; may be repeated (none)
  --home DIR           the home folder to look in (this user's own, whatever $HOME says)
  --claude PATH        the claude to ask (looked for in the usual places)
  --agy PATH           the agy to ask (looked for in the usual places)

It reads no credential, never signs in and leaves no process behind.
";

/// What to do.
#[derive(Debug, PartialEq)]
pub enum Command {
    Help,
    Version { json: bool },
    Discover { home: Option<PathBuf> },
    Read(Box<Read>),
}

/// `read`'s options.
#[derive(Clone, Debug, PartialEq)]
pub struct Read {
    pub wait: bool,
    pub vendor: Option<String>,
    pub product: Option<String>,
    pub config_dir: Option<PathBuf>,
    pub max_age: u64,
    pub timeout: Duration,
    pub owner_root: Option<PathBuf>,
    pub peer_roots: Vec<PathBuf>,
    pub home: Option<PathBuf>,
    pub claude: Option<PathBuf>,
    pub agy: Option<PathBuf>,
}

/// Splits `--name value` and `--name=value`; `flags` take no value.
struct Options {
    given: Vec<(String, Option<String>)>,
}

impl Options {
    fn read(args: &[String], flags: &[&str], valued: &[&str]) -> Result<Options, String> {
        let mut given: Vec<(String, Option<String>)> = Vec::new();
        let mut rest = args.iter();
        while let Some(arg) = rest.next() {
            let (name, inline) = match arg.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (arg.as_str(), None),
            };
            let value = if let (true, None) = (flags.contains(&name), &inline) {
                None
            } else if valued.contains(&name) {
                let value = inline.or_else(|| rest.next().cloned());
                Some(value.ok_or_else(|| format!("{name} needs a value"))?)
            } else if name.starts_with("--") && (flags.contains(&name) || known(name)) {
                return Err(format!("{name} cannot be used like that here"));
            } else {
                return Err("an argument that is not an option of this command".to_string());
            };
            if name != "--peer-root" && given.iter().any(|(n, _)| n == name) {
                return Err(format!("{name} is given twice"));
            }
            given.push((name.to_string(), value));
        }
        Ok(Options { given })
    }

    fn has(&self, name: &str) -> bool {
        self.given.iter().any(|(n, _)| n == name)
    }

    fn all(&self, name: &str) -> impl Iterator<Item = &str> {
        let name = name.to_string();
        self.given
            .iter()
            .filter(move |(n, _)| *n == name)
            .filter_map(|(_, v)| v.as_deref())
    }

    fn one(&self, name: &str) -> Option<&str> {
        self.all(name).next()
    }

    /// An absolute path.
    fn path(&self, name: &str) -> Result<Option<PathBuf>, String> {
        self.one(name).map(|v| absolute(name, v)).transpose()
    }

    /// Whole seconds, at most `max`.
    fn seconds(&self, name: &str, default: u64, max: u64) -> Result<u64, String> {
        let Some(v) = self.one(name) else {
            return Ok(default);
        };
        v.parse()
            .ok()
            .filter(|n| *n <= max)
            .ok_or_else(|| format!("{name} is a whole number of seconds up to {max}"))
    }

    fn name(&self, name: &str) -> Result<Option<String>, String> {
        match self.one(name) {
            None => Ok(None),
            Some(v) if agent_usage_model::v2::seat::is_slug(v) => Ok(Some(v.to_string())),
            Some(_) => Err(format!("{name} is a lower-case name")),
        }
    }
}

const VALUED: [&str; 10] = [
    "--vendor",
    "--product",
    "--config-dir",
    "--max-age",
    "--timeout",
    "--owner-root",
    "--peer-root",
    "--home",
    "--claude",
    "--agy",
];

fn known(name: &str) -> bool {
    VALUED.contains(&name) || ["--json", "--wait", "--cached-only"].contains(&name)
}

fn absolute(name: &str, value: &str) -> Result<PathBuf, String> {
    let path = Path::new(value);
    if path.is_absolute() && !value.contains('\0') {
        Ok(path.to_path_buf())
    } else {
        Err(format!("{name} is an absolute path"))
    }
}

/// The command in the arguments after the program's name.
pub fn parse(args: &[String]) -> Result<Command, String> {
    let Some((command, rest)) = args.split_first() else {
        return Err("a command is needed".to_string());
    };
    let json_only = |o: &Options| {
        if o.has("--json") {
            Ok(())
        } else {
            Err("--json is needed: there is no other output yet".to_string())
        }
    };
    match command.as_str() {
        "help" | "--help" | "-h" => Ok(Command::Help),
        "version" | "--version" => {
            let o = Options::read(rest, &["--json"], &[])?;
            Ok(Command::Version {
                json: o.has("--json"),
            })
        }
        "discover" => {
            let o = Options::read(rest, &["--json"], &["--home"])?;
            json_only(&o)?;
            Ok(Command::Discover {
                home: o.path("--home")?,
            })
        }
        "read" => {
            let o = Options::read(rest, &["--json", "--wait", "--cached-only"], &VALUED)?;
            json_only(&o)?;
            if o.has("--wait") && o.has("--cached-only") {
                return Err("--wait and --cached-only exclude each other".to_string());
            }
            let peers = o.all("--peer-root").map(|v| absolute("--peer-root", v));
            Ok(Command::Read(Box::new(Read {
                wait: o.has("--wait"),
                vendor: o.name("--vendor")?,
                product: o.name("--product")?,
                config_dir: o.path("--config-dir")?,
                max_age: o.seconds("--max-age", 300, 31_536_000)?,
                timeout: Duration::from_secs(o.seconds("--timeout", 30, 600)?),
                owner_root: o.path("--owner-root")?,
                peer_roots: peers.collect::<Result<_, _>>()?,
                home: o.path("--home")?,
                claude: o.path("--claude")?,
                agy: o.path("--agy")?,
            })))
        }
        _ => Err("there is no such command".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(line: &str) -> Result<Command, String> {
        let args: Vec<String> = line.split(' ').map(str::to_string).collect();
        parse(&args)
    }

    fn read(line: &str) -> Read {
        match parsed(line) {
            Ok(Command::Read(r)) => *r,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_read_is_from_files_unless_told_to_wait() {
        let r = read("read --json");
        assert!(!r.wait && r.peer_roots.is_empty() && r.owner_root.is_none());
        assert_eq!((r.max_age, r.timeout), (300, Duration::from_secs(30)));
        assert!(!read("read --cached-only --json").wait);
        let r = read("read --json --wait --max-age=0 --timeout 5 --peer-root /a --peer-root /b");
        assert!(r.wait);
        assert_eq!((r.max_age, r.timeout), (0, Duration::from_secs(5)));
        assert_eq!(r.peer_roots, [Path::new("/a"), Path::new("/b")]);
    }

    #[test]
    fn what_is_not_a_command_line_is_refused_without_its_words() {
        for line in [
            "",
            "secret",
            "read",
            "read --json secret",
            "read --json --secret",
            "read --json --wait --cached-only",
            "read --json --json",
            "read --json --json=secret",
            "read --json --config-dir",
            "read --json --config-dir secret",
            "read --json --peer-root ~/secret",
            "read --json --max-age secret",
            "read --json --max-age -1",
            "read --json --timeout 601",
            "read --json --product ../secret",
            "read --json --vendor secret@example.com",
            "discover",
            "discover --json --wait",
            "version --home /secret",
        ] {
            let e = parsed(line).expect_err(line);
            assert!(!e.contains("secret"), "{line}: {e}");
        }
    }

    #[test]
    fn the_help_names_every_option() {
        for name in VALUED.iter().chain(&["--json", "--wait", "--cached-only"]) {
            assert!(USAGE.contains(name), "{name}");
        }
    }
}
