//! Keeps the terminal's `zerith` in step with the app.
//!
//! The installer updates the desktop app and ships the matching CLI in
//! `bundled-tools`, but the `zerith` the person types in a terminal lives
//! wherever they put it (`~\bin`, a PATH folder) and stayed on an old
//! release. On start, a `zerith(.exe)` found on PATH that reports an older
//! version is replaced by the bundled one, after a backup beside it.
//!
//! Only an existing copy in a folder the user can write is touched; nothing
//! is created and PATH is never edited. A system folder, a copy that is not
//! Zerith, or a newer one (a dev build) is left alone.

use std::path::{Path, PathBuf};

/// `"Zerith 0.4.28 — ..."` -> `(0, 4, 28)`.
fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let rest = text.trim().strip_prefix("Zerith ")?;
    let ver = rest.split_whitespace().next()?;
    let mut it = ver.split('.').map(|p| p.parse::<u32>().ok());
    Some((it.next()??, it.next()??, it.next()??))
}

fn version_of(exe: &Path) -> Option<(u32, u32, u32)> {
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("version");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().ok()?;
    parse_version(&String::from_utf8_lossy(&out.stdout))
}

/// Every `zerith(.exe)` on PATH, plus `~/bin` and `~/.local/bin`: Git
/// Bash and most shell profiles add those at login, so the app (started
/// from the Start menu) does not see them on its own PATH. First match per
/// folder, each folder once.
fn on_path() -> Vec<PathBuf> {
    let file = if cfg!(windows) {
        "zerith.exe"
    } else {
        "zerith"
    };
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    let profile_bins = home
        .iter()
        .flat_map(|h| [h.join("bin"), h.join(".local").join("bin")]);
    let mut seen = Vec::new();
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .chain(profile_bins)
        .map(|d| d.join(file))
        .filter(|p| p.is_file())
        .filter(|p| {
            let key = p.canonicalize().unwrap_or_else(|_| p.clone());
            let fresh = !seen.contains(&key);
            seen.push(key);
            fresh
        })
        .collect()
}

/// A folder Windows or the system package manager owns: never written here.
fn system_folder(p: &Path) -> bool {
    let s = p.to_string_lossy().to_ascii_lowercase().replace('\\', "/");
    // Windows: anything under the Windows or Program Files folders.
    // Unix: the system bin folders by prefix (a user's `~/bin` is fine).
    s.contains("/windows/")
        || s.contains("/program files")
        || ["/usr/", "/bin/", "/sbin/", "/opt/homebrew/"]
            .iter()
            .any(|m| s.starts_with(m))
}

/// What one start did, for the boot log.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Updated(PathBuf, (u32, u32, u32)),
    UpToDate,
    NothingToDo,
}

/// Replaces each older `zerith` on PATH with `bundled` (version `want`).
pub fn sync_from(bundled: &Path, want: (u32, u32, u32), targets: &[PathBuf]) -> Vec<Outcome> {
    let mut out = Vec::new();
    for t in targets {
        if same_file(t, bundled) || system_folder(t) {
            continue;
        }
        let Some(have) = version_of(t) else {
            continue; // not Zerith, or not runnable: leave it
        };
        if have >= want {
            out.push(Outcome::UpToDate);
            continue;
        }
        let backup = t.with_extension(format!("exe.bak-{}.{}.{}", have.0, have.1, have.2));
        let tmp = t.with_extension("exe.new");
        let ok = std::fs::copy(t, &backup).is_ok()
            && std::fs::copy(bundled, &tmp).is_ok()
            && std::fs::rename(&tmp, t).is_ok();
        if ok {
            out.push(Outcome::Updated(t.clone(), have));
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
    if out.is_empty() {
        out.push(Outcome::NothingToDo);
    }
    out
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// On app start: the bundled CLI against every `zerith` on PATH. Runs on
/// its own thread; a failure only means the terminal keeps its copy.
pub fn spawn() {
    let _ = std::thread::Builder::new()
        .name("cli-sync".into())
        .spawn(|| {
            let Some(dir) = zerith_core::Paths::resolve().bundled_tools() else {
                return;
            };
            let bundled = dir.join(if cfg!(windows) {
                "zerith.exe"
            } else {
                "zerith"
            });
            if !bundled.is_file() {
                return;
            }
            let Some(want) = parse_version(&format!("Zerith {}", env!("CARGO_PKG_VERSION"))) else {
                return;
            };
            for o in sync_from(&bundled, want, &on_path()) {
                if let Outcome::Updated(p, (a, b, c)) = o {
                    eprintln!(
                        "zerith-desktop: terminal atualizado: {} ({a}.{b}.{c} -> {})",
                        p.display(),
                        env!("CARGO_PKG_VERSION")
                    );
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_parse_and_order() {
        assert_eq!(
            parse_version("Zerith 0.4.28 — Native AI Agent Harness"),
            Some((0, 4, 28))
        );
        assert_eq!(parse_version("Zerith 0.4.9"), Some((0, 4, 9)));
        assert!(parse_version("Zerith 0.4.20 —").unwrap() < (0, 4, 28));
        assert!((0, 4, 9) < (0, 4, 10));
        assert_eq!(parse_version("ssh 9.0"), None);
        assert_eq!(parse_version(""), None);
    }

    #[test]
    fn a_system_folder_is_never_written() {
        assert!(system_folder(Path::new(r"C:\Windows\System32\zerith.exe")));
        assert!(system_folder(Path::new(
            r"C:\Program Files\Zerith\zerith.exe"
        )));
        assert!(system_folder(Path::new("/usr/local/bin/zerith")));
        assert!(!system_folder(Path::new(r"C:\Users\Joao\bin\zerith.exe")));
    }

    /// A file that does not run as Zerith is left alone, and nothing is
    /// created when PATH has no zerith.
    #[test]
    fn only_an_existing_older_zerith_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let bundled = dir.path().join("bundled.exe");
        std::fs::write(&bundled, b"new").unwrap();
        let other = dir.path().join("zerith.exe");
        std::fs::write(&other, b"not an executable").unwrap();
        let got = sync_from(&bundled, (0, 4, 28), std::slice::from_ref(&other));
        assert_eq!(got, vec![Outcome::NothingToDo]);
        assert_eq!(std::fs::read(&other).unwrap(), b"not an executable");
        assert_eq!(
            sync_from(&bundled, (0, 4, 28), &[]),
            vec![Outcome::NothingToDo]
        );
    }
}
