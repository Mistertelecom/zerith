//! What the composer needs beyond the turn itself: the files `@` can mention,
//! the images the transcript shows, and the two housekeeping commands that act
//! on a conversation (`/compact` and `/rewind`).
//!
//! Both walk the workspace or the store on a blocking worker. None of it
//! decides policy: compaction and checkpoints live in the core crates.

use std::path::{Path, PathBuf};

use serde::Serialize;
use tauri::State;

use crate::state::AppState;
use crate::wire;

type Cmd<T> = Result<T, String>;

/// Files offered by the `@` popup. Bounded so a huge checkout cannot stall the
/// popup; the model only needs the ones near the top anyway.
const FILE_CAP: usize = 5_000;
const MAX_DEPTH: usize = 8;
const SKIP: [&str; 4] = ["target", "node_modules", "dist", "build"];

fn walk(root: &Path, cap: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            // Dot dirs and the app's own data folders (_wv WebView profile,
            // _data store) are noise, not something to mention.
            if name.starts_with('.') || name.starts_with('_') {
                continue;
            }
            let Ok(kind) = e.file_type() else { continue };
            let path = e.path();
            if kind.is_dir() {
                if depth < MAX_DEPTH && !SKIP.contains(&name.as_str()) {
                    stack.push((path, depth + 1));
                }
            } else if kind.is_file() {
                if let Ok(rel) = path.strip_prefix(root) {
                    out.push(rel.to_string_lossy().replace('\\', "/"));
                    if out.len() >= cap {
                        out.sort();
                        return out;
                    }
                }
            }
        }
    }
    out.sort();
    out
}

/// Files of `root` (the open conversation's folder), else of the folder a new
/// conversation would get. When `query` is provided, ranks matches using
/// Helix-style fuzzy search (`nucleo-matcher`).
#[tauri::command]
pub async fn workspace_files(
    state: State<'_, AppState>,
    root: Option<String>,
    query: Option<String>,
) -> Cmd<Vec<String>> {
    let db = state.db();
    let root = match root {
        Some(r) if !r.trim().is_empty() => PathBuf::from(r),
        _ => crate::turn::last_workspace(&db),
    };
    tauri::async_runtime::spawn_blocking(move || {
        let files = walk(&root, FILE_CAP);
        if let Some(q) = query.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            zerith_core::fuzzy::fuzzy_rank_paths(q, &files, 100)
        } else {
            files
        }
    })
    .await
    .map_err(|e| e.to_string())
}

/// Largest image the transcript will inline. The model names the path, so the
/// command must not turn into a way to pull arbitrary files into the window:
/// only image extensions, only regular files, only this big.
const IMAGE_CAP: u64 = 20 * 1024 * 1024;
// ponytail: videos travel as a data URL like images; past this cap the chat
// offers the system player. Asset protocol if bigger videos must play inline.
const VIDEO_CAP: u64 = 60 * 1024 * 1024;

fn image_mime(path: &Path) -> Option<&'static str> {
    Some(
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "webp" => "image/webp",
            "bmp" => "image/bmp",
            "avif" => "image/avif",
            "mp4" | "m4v" => "video/mp4",
            "webm" => "video/webm",
            "mov" => "video/quicktime",
            _ => return None,
        },
    )
}

/// Checks file magic bytes match a real raster image or video container.
fn matches_media_magic(mime: &str, bytes: &[u8]) -> bool {
    match mime {
        "image/png" => bytes.starts_with(&[0x89, b'P', b'N', b'G']),
        "image/jpeg" => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        "image/bmp" => bytes.starts_with(b"BM"),
        "image/avif" => bytes.len() >= 12 && &bytes[4..8] == b"ftyp",
        "video/mp4" | "video/quicktime" => bytes.len() >= 8 && &bytes[4..8] == b"ftyp",
        "video/webm" => bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]),
        _ => false,
    }
}

/// Canonical directories from which the transcript may read/open local media:
/// attachments, generated media, browser screenshots, and session workspaces.
fn allowed_media_roots(root: &Path, db: &Path) -> Vec<PathBuf> {
    let mut raw = vec![
        root.join("attachments"),
        root.join("media"),
        wire::media_dir(root),
        root.join("browser").join("shots"),
        crate::turn::default_workspace(),
    ];
    if let Ok(st) = zerith_sessions::Store::open(db) {
        if let Ok(dirs) = st.workspaces() {
            for ws in dirs.into_values() {
                raw.push(PathBuf::from(ws));
            }
        }
    }
    let mut out = Vec::new();
    for r in raw {
        if let Ok(c) = r.canonicalize() {
            if !out.contains(&c) {
                out.push(c);
            }
        }
    }
    out
}

/// `file:///C:/a.png`, `C:\a.png` or a path relative to the workspace, as the
/// absolute path it names.
fn image_path(raw: &str) -> PathBuf {
    let s = raw.trim();
    let s = match s.strip_prefix("file://") {
        // `file:///C:/x` keeps a slash before the drive on Windows.
        Some(rest) if cfg!(windows) => rest.trim_start_matches('/'),
        Some(rest) => rest,
        None => s,
    };
    let p = PathBuf::from(s);
    if p.is_absolute() {
        p
    } else {
        // ponytail: relative image paths resolve against the newest folder,
        // not the open conversation's; pass the session id if two differ.
        crate::turn::default_workspace().join(p)
    }
}

/// The native folder picker, without a dialog crate: PowerShell's
/// FolderBrowserDialog on an STA thread, no console window. The start folder
/// travels in an env var, never inside the script, so a path cannot inject
/// code. `Ok(None)`: cancelled.
// ponytail: PowerShell start-up costs ~1 s and the dialog is the classic tree;
// use IFileOpenDialog via the `windows` crate if it ever becomes a dependency.
pub fn pick_folder(start: Option<&str>) -> Cmd<Option<String>> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const SCRIPT: &str = "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
Add-Type -AssemblyName System.Windows.Forms; \
$d = New-Object System.Windows.Forms.FolderBrowserDialog; \
$d.Description = 'Pasta da conversa'; $d.ShowNewFolderButton = $true; \
if ($env:ZERITH_PICK_START) { $d.SelectedPath = $env:ZERITH_PICK_START }; \
$f = New-Object System.Windows.Forms.Form -Property @{TopMost = $true}; \
if ($d.ShowDialog($f) -eq 'OK') { $d.SelectedPath }";
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-STA", "-Command", SCRIPT])
            .env("ZERITH_PICK_START", start.unwrap_or(""))
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("Não consegui abrir o seletor de pasta: {e}"))?;
        if !out.status.success() {
            return Err("O seletor de pasta falhou".into());
        }
        let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok((!path.is_empty()).then_some(path))
    }
    #[cfg(not(windows))]
    {
        let _ = start;
        Err("Escolher pasta pelo seletor só existe no Windows por enquanto".into())
    }
}

/// A local image checked against the rules above and confined to `roots`
/// (after canonicalizing symlinks).
fn checked_image_in(raw: &str, roots: &[PathBuf]) -> Cmd<(PathBuf, &'static str)> {
    let trimmed = raw.trim();
    if trimmed.starts_with("\\\\") || trimmed.starts_with("//") || trimmed.starts_with("/\\") {
        return Err("caminhos UNC não são permitidos".into());
    }
    let path = image_path(raw);
    let path_str = path.to_string_lossy();
    if path_str.starts_with("\\\\") || path_str.starts_with("//") {
        return Err("caminhos UNC não são permitidos".into());
    }
    let mime = image_mime(&path)
        .ok_or("só abro imagens (png, jpg, gif, webp, bmp, avif) e vídeos (mp4, webm, mov)")?;
    let canon = path
        .canonicalize()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !roots.iter().any(|r| canon.starts_with(r)) {
        return Err("só abro mídia do workspace, anexos ou pasta de mídia do Zerith".into());
    }
    let meta = std::fs::metadata(&canon).map_err(|e| format!("{}: {e}", canon.display()))?;
    if !meta.is_file() {
        return Err(format!("{} não é um arquivo", path.display()));
    }
    if mime.starts_with("video/") && meta.len() > VIDEO_CAP {
        return Err("vídeo maior que 60 MB: abra no player".into());
    }
    if !mime.starts_with("video/") && meta.len() > IMAGE_CAP {
        return Err("imagem maior que 20 MB".into());
    }
    Ok((canon, mime))
}

fn image_data_url_in(raw: &str, roots: &[PathBuf]) -> Cmd<String> {
    use base64::Engine;
    let (path, mime) = checked_image_in(raw, roots)?;
    let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !matches_media_magic(mime, &bytes) {
        return Err("o conteúdo do arquivo não corresponde a uma imagem ou vídeo válido".into());
    }
    Ok(format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

/// A local image the assistant wrote as `![](path)`, as a data URL the
/// webview can show without the asset protocol.
#[tauri::command]
pub async fn read_image(state: State<'_, AppState>, path: String) -> Cmd<String> {
    let root = state.root().to_path_buf();
    let db = state.db();
    tauri::async_runtime::spawn_blocking(move || {
        let roots = allowed_media_roots(&root, &db);
        image_data_url_in(&path, &roots)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg_attr(not(windows), allow(dead_code))]
fn strip_verbatim_str(s: &str) -> Option<String> {
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        Some(format!(r"\\{rest}"))
    } else {
        s.strip_prefix(r"\\?\").map(str::to_string)
    }
}

fn reveal_path(canon: &Path) -> PathBuf {
    let native: PathBuf = canon.components().collect();
    #[cfg(windows)]
    if let Some(stripped) = native.to_str().and_then(strip_verbatim_str) {
        return PathBuf::from(stripped);
    }
    native
}

/// Opens a local image in the system's default viewer.
#[tauri::command]
pub async fn open_image(state: State<'_, AppState>, path: String) -> Cmd<()> {
    let root = state.root().to_path_buf();
    let db = state.db();
    tauri::async_runtime::spawn_blocking(move || {
        let roots = allowed_media_roots(&root, &db);
        let (canon, _) = checked_image_in(&path, &roots)?;
        // Native separators without `\\?\` verbatim prefix: `explorer` rejects verbatim paths.
        let native = reveal_path(&canon);
        wire::reveal(&native)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Opens a file from a conversation's folder in VS Code at `line` (`code -g`),
/// or in the system's default program when `code` is not on `PATH`. Only
/// files under a session workspace: a path the model wrote must not open
/// anything else.
#[tauri::command]
pub async fn open_in_editor(
    state: State<'_, AppState>,
    path: String,
    session_id: Option<String>,
    line: Option<u32>,
) -> Cmd<()> {
    let root = state.root().to_path_buf();
    let db = state.db();
    tauri::async_runtime::spawn_blocking(move || {
        let t = path.trim();
        if t.starts_with("\\\\") || t.starts_with("//") {
            return Err("caminhos UNC não são permitidos".into());
        }
        let p = PathBuf::from(t);
        let p = if p.is_absolute() {
            p
        } else {
            match &session_id {
                Some(s) => crate::turn::session_workspace(&db, s).join(p),
                None => crate::turn::last_workspace(&db).join(p),
            }
        };
        let canon = p
            .canonicalize()
            .map_err(|_| format!("arquivo não encontrado: {t}"))?;
        let roots = allowed_media_roots(&root, &db);
        if !canon.is_file() || !roots.iter().any(|r| canon.starts_with(r)) {
            return Err("só abro arquivos das pastas das conversas".into());
        }
        let native = reveal_path(&canon);
        let target = match line {
            Some(n) if n > 0 => format!("{}:{n}", native.display()),
            _ => native.display().to_string(),
        };
        // `code` is a .cmd on Windows: it has to go through cmd. The path is
        // canonical and checked above, and `"` cannot occur in a Windows path.
        let code = if cfg!(windows) {
            let mut c = std::process::Command::new("cmd");
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                c.raw_arg(format!("/C code -g \"{target}\""));
                c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            }
            c.status()
        } else {
            std::process::Command::new("code")
                .args(["-g", &target])
                .status()
        };
        match code {
            Ok(s) if s.success() => Ok(()),
            _ => wire::reveal(&native),
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The checked-out branch of the repository holding `path` (walking up), or
/// a short commit id when detached; `None` outside a repository. Read from
/// `.git/HEAD`, so no `git` process per keystroke.
#[tauri::command]
pub fn git_branch(path: String) -> Option<String> {
    branch_of(Path::new(&path))
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GitFileRow {
    pub path: String,
    pub status: String,
}

#[derive(Serialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GitStatusView {
    pub branch: String,
    pub ahead: i32,
    pub behind: i32,
    pub staged: Vec<GitFileRow>,
    pub unstaged: Vec<GitFileRow>,
    pub untracked: Vec<GitFileRow>,
}

#[derive(Serialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointItem {
    pub turn: i64,
    pub created_at: i64,
    pub files: usize,
    pub messages_after: i64,
    pub code_restored: bool,
    pub preview: String,
}

fn run_git(cwd: &Path, args: &[&str]) -> Cmd<String> {
    let mut cmd = std::process::Command::new("git");
    cmd.args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("falha ao executar git: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        return Err(if msg.is_empty() {
            format!("git saiu com status {}", out.status)
        } else {
            msg
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn git_repo_root(path: &Path) -> Cmd<PathBuf> {
    let out = run_git(path, &["rev-parse", "--show-toplevel"])?;
    let root = PathBuf::from(out.trim());
    root.canonicalize()
        .map_err(|e| format!("repositório inválido: {e}"))
}

fn resolve_repo_file(repo_root: &Path, rel: &str) -> Cmd<PathBuf> {
    let p = Path::new(rel);
    if rel.trim().is_empty()
        || p.is_absolute()
        || p.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::Prefix(_)
            )
        })
    {
        return Err("caminho de arquivo inválido".into());
    }
    Ok(repo_root.join(p))
}

/// Parses `git status --porcelain=v2 --branch` output into structured groups.
pub(crate) fn parse_git_status_porcelain(raw: &str) -> GitStatusView {
    let mut view = GitStatusView::default();
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("# branch.head ") {
            view.branch = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("# branch.ab ") {
            for tok in rest.split_whitespace() {
                if let Some(a) = tok.strip_prefix('+') {
                    view.ahead = a.parse().unwrap_or(0);
                } else if let Some(b) = tok.strip_prefix('-') {
                    view.behind = b.parse().unwrap_or(0);
                }
            }
        } else if let Some(rest) = line.strip_prefix("? ") {
            let p = rest.trim().to_string();
            if !p.is_empty() {
                view.untracked.push(GitFileRow {
                    path: p,
                    status: "?".into(),
                });
            }
        } else if let Some(rest) = line.strip_prefix("1 ") {
            let parts: Vec<&str> = rest.splitn(8, ' ').collect();
            if parts.len() == 8 {
                let xy = parts[0];
                let path = parts[7].to_string();
                let mut chars = xy.chars();
                let x = chars.next().unwrap_or('.');
                let y = chars.next().unwrap_or('.');
                if x != '.' {
                    view.staged.push(GitFileRow {
                        path: path.clone(),
                        status: x.to_string(),
                    });
                }
                if y != '.' {
                    view.unstaged.push(GitFileRow {
                        path,
                        status: y.to_string(),
                    });
                }
            }
        } else if let Some(rest) = line.strip_prefix("2 ") {
            let parts: Vec<&str> = rest.splitn(9, ' ').collect();
            if parts.len() == 9 {
                let xy = parts[0];
                // Rename format: `<new_path>\t<orig_path>`.
                let path = parts[8].split('\t').next().unwrap_or(parts[8]).to_string();
                let mut chars = xy.chars();
                let x = chars.next().unwrap_or('.');
                let y = chars.next().unwrap_or('.');
                if x != '.' {
                    view.staged.push(GitFileRow {
                        path: path.clone(),
                        status: x.to_string(),
                    });
                }
                if y != '.' {
                    view.unstaged.push(GitFileRow {
                        path,
                        status: y.to_string(),
                    });
                }
            }
        } else if let Some(rest) = line.strip_prefix("u ") {
            let parts: Vec<&str> = rest.splitn(10, ' ').collect();
            if parts.len() == 10 {
                view.unstaged.push(GitFileRow {
                    path: parts[9].to_string(),
                    status: "U".into(),
                });
            }
        }
    }
    view
}

#[tauri::command]
pub async fn git_status(path: String) -> Cmd<GitStatusView> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = git_repo_root(Path::new(&path))?;
        let raw = run_git(&root, &["status", "--porcelain=v2", "--branch"])?;
        Ok(parse_git_status_porcelain(&raw))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn git_file_diff(path: String, file: String, staged: bool) -> Cmd<String> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = git_repo_root(Path::new(&path))?;
        let target = resolve_repo_file(&root, &file)?;
        let args: Vec<&str> = if staged {
            vec!["diff", "--cached", "--", &file]
        } else {
            vec!["diff", "--", &file]
        };
        let diff = run_git(&root, &args)?;
        if !diff.trim().is_empty() {
            return Ok(diff);
        }
        // Untracked file: synthesize a unified diff bounded to 256 KiB.
        if !staged && target.is_file() {
            let meta = std::fs::metadata(&target).map_err(|e| e.to_string())?;
            if meta.len() > 256 * 1024 {
                return Ok("@@ -0,0 +1 @@\n+[arquivo grande demais para preview inline]".into());
            }
            let bytes = std::fs::read(&target).map_err(|e| e.to_string())?;
            let text = String::from_utf8_lossy(&bytes);
            let lines: Vec<&str> = text.lines().collect();
            let mut out = format!("@@ -0,0 +1,{} @@\n", lines.len().max(1));
            for l in lines {
                out.push('+');
                out.push_str(l);
                out.push('\n');
            }
            return Ok(out);
        }
        Ok(String::new())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn git_stage(path: String, files: Vec<String>, unstage: bool) -> Cmd<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = git_repo_root(Path::new(&path))?;
        if files.is_empty() {
            return if unstage {
                run_git(&root, &["reset", "HEAD", "--"]).map(|_| ())
            } else {
                run_git(&root, &["add", "-A"]).map(|_| ())
            };
        }
        for f in &files {
            resolve_repo_file(&root, f)?;
        }
        let mut args: Vec<&str> = if unstage {
            vec!["restore", "--staged", "--"]
        } else {
            vec!["add", "--"]
        };
        args.extend(files.iter().map(String::as_str));
        run_git(&root, &args).map(|_| ())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn git_discard(path: String, file: String, untracked: bool) -> Cmd<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = git_repo_root(Path::new(&path))?;
        let target = resolve_repo_file(&root, &file)?;
        if untracked {
            let canon = target
                .canonicalize()
                .map_err(|e| format!("arquivo inválido: {e}"))?;
            if !canon.starts_with(&root) {
                return Err("recusado: arquivo fora do repositório".into());
            }
            if canon.is_dir() {
                std::fs::remove_dir_all(&canon).map_err(|e| e.to_string())?;
            } else if canon.is_file() {
                std::fs::remove_file(&canon).map_err(|e| e.to_string())?;
            }
            return Ok(());
        }
        run_git(&root, &["checkout", "--", &file]).map(|_| ())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn git_commit(path: String, message: String) -> Cmd<String> {
    tauri::async_runtime::spawn_blocking(move || {
        let msg = message.trim();
        if msg.is_empty() {
            return Err("mensagem de commit vazia".into());
        }
        let root = git_repo_root(Path::new(&path))?;
        run_git(&root, &["commit", "-m", msg])
    })
    .await
    .map_err(|e| e.to_string())?
}

fn branch_of(start: &Path) -> Option<String> {
    for dir in start.ancestors() {
        let dot = dir.join(".git");
        let git_dir = if dot.is_dir() {
            dot
        } else if dot.is_file() {
            // Worktree or submodule: `gitdir: <path>`.
            let t = std::fs::read_to_string(&dot).ok()?;
            let g = PathBuf::from(t.trim().strip_prefix("gitdir:")?.trim());
            if g.is_absolute() {
                g
            } else {
                dir.join(g)
            }
        } else {
            continue;
        };
        let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
        let head = head.trim();
        return Some(match head.strip_prefix("ref: refs/heads/") {
            Some(b) => b.to_string(),
            None => head.chars().take(7).collect(),
        });
    }
    None
}

#[cfg(test)]
mod git_branch_tests {
    #[test]
    fn reads_branch_from_head_walking_up() {
        let d = std::env::temp_dir().join(format!("zerith-gb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(".git")).unwrap();
        std::fs::create_dir_all(d.join("src/sub")).unwrap();
        std::fs::write(d.join(".git/HEAD"), "ref: refs/heads/feat/x\n").unwrap();
        assert_eq!(
            super::branch_of(&d.join("src/sub")).as_deref(),
            Some("feat/x")
        );
        std::fs::write(d.join(".git/HEAD"), "0123456789abcdef\n").unwrap();
        assert_eq!(super::branch_of(&d).as_deref(), Some("0123456"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn parses_porcelain_v2_status_output() {
        let sample = "\
# branch.oid abc123\n\
# branch.head main\n\
# branch.ab +2 -1\n\
1 M. N... 100644 100644 100644 a a src/lib.rs\n\
1 .M N... 100644 100644 100644 a a src/app.ts\n\
1 MM N... 100644 100644 100644 a a README.md\n\
2 R. N... 100644 100644 100644 a a R100 new.rs\told.rs\n\
? untracked.txt\n";
        let v = super::parse_git_status_porcelain(sample);
        assert_eq!(v.branch, "main");
        assert_eq!((v.ahead, v.behind), (2, 1));
        assert_eq!(v.staged.len(), 3);
        assert_eq!(v.staged[2].path, "new.rs");
        assert_eq!(v.unstaged.len(), 2);
        assert_eq!(v.untracked.len(), 1);
        assert_eq!(v.untracked[0].path, "untracked.txt");
    }
}

/// Detailed checkpoint list for the visual timeline.
#[tauri::command]
pub async fn checkpoints_detail(
    state: State<'_, AppState>,
    session_id: String,
) -> Cmd<Vec<CheckpointItem>> {
    let db = state.db();
    tauri::async_runtime::spawn_blocking(move || {
        wire::checkpoint_details(&db, &session_id)
            .into_iter()
            .map(|c| CheckpointItem {
                turn: c.turn,
                created_at: c.created_at,
                files: c.files,
                messages_after: c.messages_after,
                code_restored: c.code_restored,
                preview: c.preview,
            })
            .collect()
    })
    .await
    .map_err(|e| e.to_string())
}

/// Rewinds to a chosen checkpoint turn with mode `"code"` or `"both"`.
#[tauri::command]
pub async fn rewind_to(
    state: State<'_, AppState>,
    turns: State<'_, crate::chat::Turns>,
    session_id: String,
    turn: i64,
    mode: String,
) -> Cmd<RewindView> {
    if turns.with(&session_id, |_| ()).is_some() {
        return Err("Aguarde ou pare o turno atual antes de continuar".into());
    }
    turns.cancel_precompact(&session_id);
    let m = match mode.as_str() {
        "code" => zerith_sessions::checkpoints::Mode::Code,
        "conversation" => zerith_sessions::checkpoints::Mode::Conversation,
        _ => zerith_sessions::checkpoints::Mode::Both,
    };
    let db = state.db();
    tauri::async_runtime::spawn_blocking(move || {
        wire::rewind_turn(&db, &session_id, turn, m).map(|(turn, text)| RewindView { turn, text })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Which turns this conversation can be rewound to.
#[tauri::command]
pub async fn checkpoints(state: State<'_, AppState>, session_id: String) -> Cmd<Vec<i64>> {
    let db = state.db();
    tauri::async_runtime::spawn_blocking(move || wire::checkpoint_turns(&db, &session_id))
        .await
        .map_err(|e| e.to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RewindView {
    pub turn: i64,
    pub text: String,
}

/// Restores the newest checkpoint: the files it recorded and the conversation
/// up to then.
#[tauri::command]
pub async fn rewind(
    state: State<'_, AppState>,
    turns: State<'_, crate::chat::Turns>,
    session_id: String,
) -> Cmd<RewindView> {
    if turns.with(&session_id, |_| ()).is_some() {
        return Err("Aguarde ou pare o turno atual antes de continuar".into());
    }
    turns.cancel_precompact(&session_id);
    let db = state.db();
    tauri::async_runtime::spawn_blocking(move || {
        wire::rewind_latest_turn(&db, &session_id).map(|(turn, text)| RewindView { turn, text })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Summarizes older messages so the next turn fits the context window.
#[tauri::command]
pub async fn compact(
    state: State<'_, AppState>,
    turns: State<'_, crate::chat::Turns>,
    session_id: String,
    model: String,
) -> Cmd<usize> {
    if turns.with(&session_id, |_| ()).is_some() {
        return Err("Aguarde ou pare o turno atual antes de continuar".into());
    }
    if model.trim().is_empty() {
        return Err("Escolha um modelo antes de compactar".into());
    }
    turns.cancel_precompact(&session_id);
    let root = state.root().to_path_buf();
    let db = state.db();
    tauri::async_runtime::spawn_blocking(move || {
        // The primary provider is the one the turn would use; it is first in
        // this list by construction.
        let cfg = wire::configured_providers(&root)
            .into_iter()
            .next()
            .ok_or("nenhum provedor configurado")?;
        // `conta:modelo` from the picker goes where a turn would send it.
        let settings =
            zerith_core::Settings::load(&zerith_core::Paths::with_root(&root), None).settings;
        let (gw, _) = zerith_runtime::resolve_gateway(&settings, &model, &cfg);
        let (cfg, model) = match gw.candidates.into_iter().next() {
            Some(c) => (c.config, c.model),
            None => (cfg, model),
        };
        wire::compact_now(&db, cfg, &session_id, &model)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let d = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-scratch")
            .join(tag);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Only real images/videos inside an allowed root are read as data URLs;
    /// files outside the allowed roots, SVGs, or spoofed headers are refused.
    #[test]
    fn read_image_inlines_images_and_refuses_other_files() {
        let d = scratch("read-image");
        let roots = vec![d.canonicalize().unwrap()];
        let png = d.join("a.PNG");
        std::fs::write(&png, [0x89, b'P', b'N', b'G']).unwrap();
        let url = image_data_url_in(&png.to_string_lossy(), &roots).unwrap();
        assert_eq!(url, "data:image/png;base64,iVBORw==");

        let file_url = format!(
            "file:///{}",
            png.to_string_lossy()
                .replace('\\', "/")
                .trim_start_matches('/')
        );
        assert_eq!(
            image_data_url_in(&file_url, &roots).unwrap(),
            url,
            "file:// urls name the same file"
        );

        let mp4 = d.join("v.mp4");
        std::fs::write(&mp4, [0, 0, 0, 0x18, b'f', b't', b'y', b'p']).unwrap();
        assert_eq!(
            image_data_url_in(&mp4.to_string_lossy(), &roots).unwrap(),
            "data:video/mp4;base64,AAAAGGZ0eXA=",
            "a generated video plays in the chat"
        );

        // Spoofed extension (text disguised as .png) must fail magic check.
        let fake_png = d.join("fake.png");
        std::fs::write(&fake_png, b"not a png").unwrap();
        assert!(
            image_data_url_in(&fake_png.to_string_lossy(), &roots).is_err(),
            "spoofed png must be refused"
        );

        // File outside allowed roots must be refused even with valid PNG bytes.
        let outside = scratch("outside-image");
        let out_png = outside.join("secret.png");
        std::fs::write(&out_png, [0x89, b'P', b'N', b'G']).unwrap();
        assert!(
            image_data_url_in(&out_png.to_string_lossy(), &roots).is_err(),
            "outside allowed roots must be refused"
        );

        let secret = d.join("auth.json");
        std::fs::write(&secret, "{}").unwrap();
        assert!(
            image_data_url_in(&secret.to_string_lossy(), &roots).is_err(),
            "not an image"
        );
        assert!(
            image_data_url_in(&d.join("nada.png").to_string_lossy(), &roots).is_err(),
            "missing"
        );
        std::fs::create_dir_all(d.join("pasta.png")).unwrap();
        assert!(
            image_data_url_in(&d.join("pasta.png").to_string_lossy(), &roots).is_err(),
            "a directory"
        );

        for unc in [
            r"\\attacker\share\a.png",
            "//attacker/share/a.png",
            r"/\attacker/share/a.png",
            r"file://\\attacker\share\a.png",
        ] {
            assert!(
                checked_image_in(unc, &roots).is_err(),
                "UNC path `{unc}` must be refused before canonicalize"
            );
        }
    }
}

/// Opens a link in the system browser. The webview drops `target=_blank` and
/// `window.open` (wry reports the request as handled unless a handler exists),
/// so a cited source used to do nothing at all. Only the schemes a person can
/// click are accepted: this command must never be a way to run anything else.
#[tauri::command]
pub fn open_url(url: String) -> Result<(), String> {
    check_url(&url)?;
    zerith_providers::oauth::open_browser(url.trim())
        .map_err(|e| format!("não consegui abrir o link: {e}"))
}

/// The accepted schemes, apart from the spawning so it can be tested.
fn check_url(url: &str) -> Result<(), String> {
    let u = url.trim();
    let lower = u.to_ascii_lowercase();
    let ok = lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("mailto:");
    let has_ctrl = u.chars().any(char::is_control);
    if !ok || has_ctrl || (u.contains(char::is_whitespace) && !lower.starts_with("mailto:")) {
        return Err(format!("link recusado: {u}"));
    }
    Ok(())
}

#[cfg(test)]
mod open_url_tests {
    use super::*;

    /// Only http(s) and mailto reach the browser; a `file:` or `javascript:`
    /// link from a page the model read must not.
    #[test]
    fn only_clickable_schemes_pass() {
        for ok in ["https://a.b/c", "http://a.b", "mailto:x@y.z"] {
            assert!(check_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "file:///C:/Windows/win.ini",
            "javascript:alert(1)",
            "ms-settings:privacy",
            "https://a.b/a b",
            "",
        ] {
            assert!(check_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn strip_verbatim_handles_drive_and_unc_paths() {
        assert_eq!(
            strip_verbatim_str(r"\\?\C:\Users\Joao\img.png").as_deref(),
            Some(r"C:\Users\Joao\img.png")
        );
        assert_eq!(
            strip_verbatim_str(r"\\?\UNC\fileserver\share\img.png").as_deref(),
            Some(r"\\fileserver\share\img.png")
        );
        assert_eq!(strip_verbatim_str(r"C:\Users\Joao\img.png"), None);
    }
}
