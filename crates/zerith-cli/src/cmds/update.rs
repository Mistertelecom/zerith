//! `zerith update [--check]`: brings this Zerith to the latest release, as
//! `claude update` does.
//!
//! - Installed by the Windows installer (`%LOCALAPPDATA%\Zerith\bundled-tools\
//!   zerith.exe`, beside `zerith-desktop.exe`): runs the signed installer, the
//!   same the window's update button runs, which replaces the app and this
//!   CLI together.
//! - Installed from a portable archive (zip or tar.gz): downloads the archive
//!   for this platform and swaps the executable in place, and the skills and
//!   plugins folders beside it, which the next start seeds from.
//!
//! Either way the download comes from the release GitHub names as the latest,
//! never from a URL given here, and is checked against its `.sha256` and its
//! Ed25519 `.sig` before anything is replaced ([`zerith_update`]).

use std::path::{Path, PathBuf};

use zerith_core::Paths;

/// How this executable was installed.
#[derive(Debug, PartialEq)]
enum Install {
    /// By the Windows installer, inside the desktop app's folder.
    Desktop,
    /// From a portable archive, anywhere.
    Portable,
}

pub fn update_cmd(paths: &Paths, args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let check_only = args.iter().any(|a| a == "--check");
    let exe = std::env::current_exe()?;
    remove_leftover(&exe);
    let current = zerith_core::VERSION;
    println!("Zerith {current}: procurando atualizações…");
    let latest = zerith_update::fetch_latest()?;
    let Some(version) = latest.info.latest.clone().filter(|_| latest.newer) else {
        if latest.info.latest.is_some() {
            println!("Você já está na versão mais recente ({current}).");
        } else {
            println!("{}", latest.info.message);
        }
        return Ok(());
    };
    println!("Nova versão disponível: {version}.");
    let notes: Vec<&str> = latest
        .info
        .notes
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .take(12)
        .collect();
    if !notes.is_empty() {
        println!("\n{}\n", notes.join("\n"));
    }
    if check_only {
        println!("Para instalar: zerith update");
        return Ok(());
    }
    let pubkey = zerith_update::embedded_pubkey()?;
    let root = paths.root();
    match install_kind(&exe) {
        Install::Desktop => {
            let url = latest
                .installer_url
                .ok_or("a versão mais recente não traz o instalador do Windows")?;
            println!("Baixando e conferindo o instalador (SHA-256 e assinatura)…");
            let installer = zerith_update::download_verified(
                root,
                &url,
                &version,
                &pubkey,
                zerith_update::loopback(),
            )?;
            zerith_update::launch_installer(&installer, false)?;
            println!(
                "Instalador da versão {version} iniciado: ele fecha o Zerith que estiver aberto, troca os arquivos do app e deste CLI e termina sozinho."
            );
        }
        Install::Portable => {
            let (os, arch) = zerith_update::PLATFORM;
            let url = latest.archive_url.ok_or_else(|| {
                format!("a versão {version} não traz o pacote do CLI para {os}-{arch}")
            })?;
            println!("Baixando e conferindo o pacote {os}-{arch} (SHA-256 e assinatura)…");
            let archive = zerith_update::download_verified(
                root,
                &url,
                &version,
                &pubkey,
                zerith_update::loopback(),
            )?;
            let unpacked = root
                .join("updates")
                .join(format!("extract-{}", std::process::id()));
            let new_bin = extract_binary(&archive, &unpacked)?;
            replace_exe(&exe, &new_bin)?;
            // The skills and plugins of the new version: the next start seeds
            // them into the data folder (refreshing the official plugins).
            if let (Some(pkg), Some(exe_dir)) = (new_bin.parent(), exe.parent()) {
                for folder in BUNDLES {
                    if let Err(e) = replace_bundle(exe_dir, pkg, folder) {
                        eprintln!("aviso: o executável foi atualizado, mas {folder} não: {e}");
                    }
                }
            }
            let _ = std::fs::remove_dir_all(&unpacked);
            let _ = std::fs::remove_file(&archive);
            println!("Zerith atualizado de {current} para {version}.");
        }
    }
    Ok(())
}

/// The desktop installer puts this CLI in `<app>\bundled-tools\zerith.exe`,
/// beside `zerith-desktop.exe`: there the installer is what updates it.
fn install_kind(exe: &Path) -> Install {
    let dir = exe.parent();
    let in_tools = dir
        .and_then(Path::file_name)
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("bundled-tools"));
    let beside_app = dir
        .and_then(Path::parent)
        .is_some_and(|app| app.join("zerith-desktop.exe").is_file());
    if cfg!(windows) && in_tools && beside_app {
        Install::Desktop
    } else {
        Install::Portable
    }
}

/// The folders a portable archive carries beside the executable, which
/// [`zerith_core::Paths`] reads as the shipped skills and plugins.
const BUNDLES: [&str; 2] = ["bundled-skills", "bundled-plugins"];

/// Unpacks a verified archive into the fresh folder `out` and returns the
/// `zerith` executable inside it. The archive's signature was checked: its
/// contents are the release's own. Windows' `tar` (bsdtar) reads zip too;
/// the one in System32 is used, not a GNU tar that may come first on PATH.
fn extract_binary(archive: &Path, out: &Path) -> Result<PathBuf, String> {
    let _ = std::fs::remove_dir_all(out);
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let tar = if cfg!(windows) {
        std::env::var_os("SystemRoot")
            .map(|r| PathBuf::from(r).join("System32").join("tar.exe"))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| PathBuf::from("tar"))
    } else {
        PathBuf::from("tar")
    };
    let status = std::process::Command::new(&tar)
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(out)
        .status()
        .map_err(|e| format!("não consegui rodar o tar para abrir o pacote: {e}"))?;
    if !status.success() {
        return Err(format!("o tar não conseguiu abrir {}", archive.display()));
    }
    find_binary(out).ok_or_else(|| "o pacote não traz o executável do zerith".to_string())
}

/// The shallowest `zerith` (or `zerith.exe`) at most two folders deep: the
/// package's own, never a file of that name inside its skill folders.
fn find_binary(dir: &Path) -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "zerith.exe"
    } else {
        "zerith"
    };
    let mut queue = std::collections::VecDeque::from([(dir.to_path_buf(), 0)]);
    while let Some((d, depth)) = queue.pop_front() {
        let mut subdirs = Vec::new();
        for e in std::fs::read_dir(&d).ok()?.flatten() {
            let p = e.path();
            if p.is_file() && p.file_name().is_some_and(|n| n == name) {
                return Some(p);
            }
            if p.is_dir() && depth < 2 {
                subdirs.push((p, depth + 1));
            }
        }
        queue.extend(subdirs);
    }
    None
}

/// Puts the package's `folder` in place of the one beside the executable.
/// The old folder steps aside to `<folder>.old` and comes back if the swap
/// fails. A package without the folder (archives up to v0.4.71 carried only
/// the binary) leaves the current one alone.
fn replace_bundle(exe_dir: &Path, pkg: &Path, folder: &str) -> Result<(), String> {
    let src = pkg.join(folder);
    if !src.is_dir() {
        return Ok(());
    }
    let dst = exe_dir.join(folder);
    let staged = exe_dir.join(format!("{folder}.new"));
    let old = exe_dir.join(format!("{folder}.old"));
    let at = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let _ = std::fs::remove_dir_all(&staged);
    let _ = std::fs::remove_dir_all(&old);
    if let Err(e) = copy_dir(&src, &staged) {
        let _ = std::fs::remove_dir_all(&staged);
        return Err(at(&staged, e));
    }
    let had = dst.exists();
    if had {
        if let Err(e) = std::fs::rename(&dst, &old) {
            let _ = std::fs::remove_dir_all(&staged);
            return Err(at(&dst, e));
        }
    }
    if let Err(e) = std::fs::rename(&staged, &dst) {
        if had {
            let _ = std::fs::rename(&old, &dst);
        }
        let _ = std::fs::remove_dir_all(&staged);
        return Err(at(&dst, e));
    }
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let to = dst.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &to)?;
        } else {
            std::fs::copy(e.path(), &to)?;
        }
    }
    Ok(())
}

/// Puts `new` in place of the running `exe`. Unix: a rename over it (the
/// running process keeps the old file). Windows: a running exe can be
/// renamed but not overwritten, so it moves to `<exe>.old` (removed by the
/// next `zerith update`) and the new one takes its name; if that fails the
/// old one comes back.
fn replace_exe(exe: &Path, new: &Path) -> Result<(), String> {
    let dir = exe.parent().ok_or("o executável não está numa pasta")?;
    let name = exe
        .file_name()
        .ok_or("o executável não tem nome")?
        .to_string_lossy()
        .into_owned();
    let staged = dir.join(format!("{name}.new"));
    let denied = |e: std::io::Error| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            format!(
                "sem permissão para trocar {} (rode com sudo ou como administrador)",
                exe.display()
            )
        } else {
            format!("{}: {e}", exe.display())
        }
    };
    std::fs::copy(new, &staged).map_err(denied)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
            .map_err(denied)?;
    }
    if cfg!(windows) {
        let old = dir.join(format!("{name}.old"));
        let _ = std::fs::remove_file(&old);
        std::fs::rename(exe, &old).map_err(denied)?;
        if let Err(e) = std::fs::rename(&staged, exe) {
            let _ = std::fs::rename(&old, exe);
            let _ = std::fs::remove_file(&staged);
            return Err(denied(e));
        }
    } else if let Err(e) = std::fs::rename(&staged, exe) {
        let _ = std::fs::remove_file(&staged);
        return Err(denied(e));
    }
    Ok(())
}

/// What an earlier update on Windows left: the replaced `<exe>.old`.
fn remove_leftover(exe: &Path) {
    if let (Some(dir), Some(name)) = (exe.parent(), exe.file_name()) {
        let _ = std::fs::remove_file(dir.join(format!("{}.old", name.to_string_lossy())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> tempfile::TempDir {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&base).unwrap();
        tempfile::tempdir_in(base).unwrap()
    }

    #[test]
    fn the_installers_copy_is_updated_by_the_installer() {
        let t = scratch();
        let app = t.path().join("Zerith");
        let tools = app.join("bundled-tools");
        std::fs::create_dir_all(&tools).unwrap();
        std::fs::write(app.join("zerith-desktop.exe"), b"app").unwrap();
        let exe = tools.join("zerith.exe");
        std::fs::write(&exe, b"cli").unwrap();
        let want = if cfg!(windows) {
            Install::Desktop
        } else {
            Install::Portable
        };
        assert_eq!(install_kind(&exe), want);
        // A copy elsewhere, or a bundled-tools without the app, is portable.
        assert_eq!(
            install_kind(&t.path().join("zerith.exe")),
            Install::Portable
        );
        std::fs::remove_file(app.join("zerith-desktop.exe")).unwrap();
        assert_eq!(install_kind(&exe), Install::Portable);
    }

    #[test]
    fn the_new_binary_takes_the_old_ones_place() {
        let t = scratch();
        let name = if cfg!(windows) {
            "zerith.exe"
        } else {
            "zerith"
        };
        let exe = t.path().join(name);
        std::fs::write(&exe, b"old").unwrap();
        let pkg = t
            .path()
            .join("pkg")
            .join("zerith-zerith-v9.9.9-linux-x86_64");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(pkg.join(name), b"new").unwrap();
        std::fs::write(pkg.join("README.md"), b"doc").unwrap();

        let found = find_binary(&t.path().join("pkg")).unwrap();
        replace_exe(&exe, &found).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert!(!t.path().join(format!("{name}.new")).exists());
        if cfg!(windows) {
            assert!(t.path().join(format!("{name}.old")).exists());
            remove_leftover(&exe);
            assert!(!t.path().join(format!("{name}.old")).exists());
        }
        assert!(find_binary(&t.path().join("nada")).is_none());
    }

    #[test]
    fn the_packages_skills_and_plugins_replace_the_old_ones() {
        let t = scratch();
        let (dir, pkg) = (t.path().join("bin"), t.path().join("pkg"));
        std::fs::create_dir_all(dir.join("bundled-plugins").join("zerith-dev")).unwrap();
        std::fs::write(
            dir.join("bundled-plugins").join("zerith-dev").join("v"),
            b"1",
        )
        .unwrap();
        let skill = pkg
            .join("bundled-plugins")
            .join("zerith-dev")
            .join("skills");
        std::fs::create_dir_all(skill.join("chart-design")).unwrap();
        std::fs::write(
            pkg.join("bundled-plugins").join("zerith-dev").join("v"),
            b"2",
        )
        .unwrap();
        std::fs::write(skill.join("chart-design").join("SKILL.md"), b"s").unwrap();

        replace_bundle(&dir, &pkg, "bundled-plugins").unwrap();
        let dev = dir.join("bundled-plugins").join("zerith-dev");
        assert_eq!(std::fs::read(dev.join("v")).unwrap(), b"2");
        assert!(dev.join("skills/chart-design/SKILL.md").is_file());
        assert!(!dir.join("bundled-plugins.old").exists());
        assert!(!dir.join("bundled-plugins.new").exists());

        // A package without the folder leaves the current one alone.
        replace_bundle(&dir, &pkg, "bundled-skills").unwrap();
        assert!(!dir.join("bundled-skills").exists());
        assert!(dev.join("v").is_file());
    }

    #[test]
    fn the_packages_own_binary_wins_over_a_deeper_file() {
        let t = scratch();
        let name = if cfg!(windows) {
            "zerith.exe"
        } else {
            "zerith"
        };
        let pkg = t.path().join("zerith-v9-linux");
        let deep = pkg.join("bundled-skills");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join(name), b"not me").unwrap();
        std::fs::write(pkg.join(name), b"me").unwrap();
        let found = find_binary(t.path()).unwrap();
        assert_eq!(std::fs::read(found).unwrap(), b"me");
    }
}
