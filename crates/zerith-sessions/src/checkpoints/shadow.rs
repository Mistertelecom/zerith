//! Whole-workspace snapshots for rewind, kept in a private "shadow" git
//! repository, so what a shell command changed (`rm`, `sed -i`, `mv`,
//! `git checkout`, a build) is undone too.
//!
//! The user's own `.git` and index are never touched: every git call sets
//! `GIT_DIR`, `GIT_WORK_TREE` and `GIT_INDEX_FILE` itself. The repository is
//! `<data root>/checkpoints/.shadow/<hash of the workspace>/`; its `index`
//! persists, so git's stat cache keeps later snapshots fast. A turn's
//! snapshot goes to `<turn dir>/shadow.tree`; a refusal or failure to
//! `<turn dir>/shadow.failed` (the reason, in pt-BR).
//!
//! Ignored files (`.gitignore`, the global excludes and [`EXCLUDE`]) are not
//! in the snapshot: a restore neither brings them back nor deletes them.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

const TREE: &str = "shadow.tree";
const FAILED: &str = "shadow.failed";
/// Budget of one snapshot; past it the command runs without one.
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(20);
const RESTORE_TIMEOUT: Duration = Duration::from_secs(120);
/// After a timeout, snapshots of that workspace stay off this long: a killed
/// `git add` never saves its index, so every later turn would pay the whole
/// budget again.
const SLOW_PAUSE: Duration = Duration::from_secs(24 * 60 * 60);
/// Heavy folders nobody wants snapshotted; `.gitignore` files apply on top.
const EXCLUDE: &str = "node_modules/\ntarget/\n.venv/\nvenv/\n__pycache__/\n.gradle/\ndist/\n";
/// The same folders by name, for the walk that looks for heavy files.
const EXCLUDE_DIRS: [&str; 8] = [
    "node_modules",
    "target",
    ".venv",
    "venv",
    "__pycache__",
    ".gradle",
    "dist",
    ".git",
];
/// A file this big is a backup, a dump or a cache blob, not code to undo.
const LARGE_FILE: u64 = 16 * 1024 * 1024;
/// How long the walk for heavy files may take before the snapshot.
const WALK_BUDGET: Duration = Duration::from_secs(4);
/// A background first copy whose `index.lock` is older than this died.
const BASELINE_STALE: Duration = Duration::from_secs(30 * 60);

/// How long [`compact`] keeps what no turn points at: the state a restore
/// replaced, and what another process is writing right now.
const KEEP_LOOSE: &str = "30.days.ago";
/// The same for a repository whose first copy never finished: it has no
/// snapshot, so nothing in it can be restored.
const KEEP_UNFINISHED: &str = "1.day.ago";
const COMPACT_EVERY: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const COMPACT_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Stamp of the last compaction, inside the repository.
const COMPACTED: &str = "compacted";

/// Per-workspace lock so concurrent turns in different workspaces never wait
/// for each other's shadow git snapshot or restore.
fn workspace_lock(work: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let abs = std::path::absolute(work).unwrap_or_else(|_| work.to_path_buf());
    let key = plain(std::fs::canonicalize(&abs).unwrap_or(abs));
    let map = LOCKS.get_or_init(Default::default);
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(guard.entry(key).or_default())
}

/// What `shadow.tree` holds.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Snap {
    tree: String,
    pub workspace: PathBuf,
}

/// What restoring a snapshot changes (or would change).
pub(super) struct Outcome {
    /// `(absolute path, existed in the snapshot)`: `false` = it gets deleted.
    pub changes: Vec<(String, bool)>,
    /// After an applied restore: how to get the replaced state back.
    pub undo: Option<String>,
}

/// The turn's snapshot: `None` when the turn mutated nothing,
/// `Some(Err(reason))` when it was refused or failed.
pub(super) fn load(turn_dir: &Path) -> Option<Result<Snap, String>> {
    if let Ok(why) = std::fs::read_to_string(turn_dir.join(FAILED)) {
        return Some(Err(why));
    }
    let text = std::fs::read_to_string(turn_dir.join(TREE)).ok()?;
    Some(serde_json::from_str(&text).map_err(|e| format!("{TREE} inválido: {e}")))
}

/// Snapshots `work` and records the outcome in `turn_dir`. Never fails: the
/// caller's command runs either way.
pub(super) fn snapshot(data_root: &Path, work: &Path, turn_dir: &Path) {
    let snap = match refused(work, data_root) {
        Some(why) => Err(why),
        None => take(data_root, work),
    };
    let written = snap.and_then(|s| {
        let text = serde_json::to_string(&s).map_err(|e| e.to_string())?;
        std::fs::write(turn_dir.join(TREE), text).map_err(|e| e.to_string())
    });
    if let Err(why) = written {
        let _ = std::fs::write(turn_dir.join(FAILED), why);
    }
}

/// Puts the workspace back to `snap` (`apply`), or only lists what that
/// would change.
pub(super) fn restore(data_root: &Path, snap: &Snap, apply: bool) -> Result<Outcome, String> {
    let lock = workspace_lock(&snap.workspace);
    let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut repo = open(data_root, &snap.workspace, RESTORE_TIMEOUT)?;
    // A scratch copy of the index: same stat cache, the persistent one stays.
    let scratch = repo
        .git_dir
        .join(format!("index.rewind.{}", std::process::id()));
    let _ = std::fs::copy(&repo.index, &scratch);
    repo.index = scratch;
    let out = repo.restore(&snap.tree, apply);
    let _ = std::fs::remove_file(&repo.index);
    out
}

/// Drops from every shadow repository what no turn can restore any more and
/// packs the rest, at most once a week each and at low priority.
///
/// No lock: git lets snapshots run meanwhile, and an object written (or
/// written again) by one is too new to be dropped.
pub(super) fn compact(data_root: &Path) {
    let root = data_root.join("checkpoints");
    let Ok(repos) = std::fs::read_dir(root.join(".shadow")) else {
        return;
    };
    // `None`: a folder could not be read, so nobody knows what is in use.
    let Some(live) = live_trees(&root) else {
        return;
    };
    for repo in repos.flatten() {
        let git_dir = plain(repo.path());
        let stamp = git_dir.join(COMPACTED);
        let recent = std::fs::metadata(&stamp)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().unwrap_or_default() < COMPACT_EVERY);
        if recent || !git_dir.join("HEAD").is_file() {
            continue;
        }
        let repo = Repo {
            index: git_dir.join("index"),
            // The workspace may be gone, and nothing here reads it.
            work: git_dir.clone(),
            git_dir,
            timeout: COMPACT_TIMEOUT,
            deadline: Instant::now() + COMPACT_TIMEOUT,
            exclude_base: String::new(),
        };
        // A first copy still running has no index yet: leave it alone.
        if repo.baseline_running().is_some() {
            continue;
        }
        match repo.compact(&live) {
            Ok(()) => drop(std::fs::write(&stamp, "")),
            Err(e) => eprintln!("zerith: compactação dos snapshots: {e}"),
        }
    }
}

/// The trees the kept turns point at.
fn live_trees(checkpoints: &Path) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for session in std::fs::read_dir(checkpoints).ok()? {
        let session = session.ok()?;
        if session.file_name() == ".shadow" || !session.file_type().ok()?.is_dir() {
            continue;
        }
        for turn in std::fs::read_dir(session.path()).ok()? {
            let file = turn.ok()?.path().join(TREE);
            match std::fs::read_to_string(&file) {
                Ok(t) => {
                    // One that does not parse cannot be restored either.
                    if let Ok(snap) = serde_json::from_str::<Snap>(&t) {
                        out.push(snap.tree);
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) => {}
                Err(_) => return None,
            }
        }
    }
    out.sort();
    out.dedup();
    Some(out)
}

/// Why `work` must not be snapshotted, if it must not.
fn refused(work: &Path, data_root: &Path) -> Option<String> {
    let abs = std::path::absolute(work).ok()?;
    if abs.parent().is_none() {
        return Some("o workspace é a raiz de um drive; snapshot desligado".into());
    }
    let real = std::fs::canonicalize(&abs).ok()?;
    let same = |p: &Path| std::fs::canonicalize(p).is_ok_and(|p| p == real);
    if ["USERPROFILE", "HOME"]
        .iter()
        .filter_map(std::env::var_os)
        .any(|h| same(Path::new(&h)))
    {
        return Some("o workspace é a pasta pessoal do usuário; snapshot desligado".into());
    }
    // Restoring it would roll back the live database.
    same(data_root).then(|| "o workspace é a pasta de dados do Zerith; snapshot desligado".into())
}

fn take(data_root: &Path, work: &Path) -> Result<Snap, String> {
    let lock = workspace_lock(work);
    let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
    let repo = open(data_root, work, SNAPSHOT_TIMEOUT)?;
    let slow = repo.git_dir.join("too-slow");
    let recent = std::fs::metadata(&slow)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t.elapsed().unwrap_or_default() < SLOW_PAUSE);
    if recent {
        return Err(format!(
            "o snapshot deste workspace passou de {} s; desligado por 24 h (apague {} para tentar antes)",
            SNAPSHOT_TIMEOUT.as_secs(),
            slow.display()
        ));
    }
    if let Some(why) = repo.baseline_running() {
        return Err(why);
    }
    // Backups, dumps and browser caches stay out (a 1 GB run folder made
    // every snapshot of one project time out).
    let heavy = heavy_paths(&repo.work, Instant::now() + WALK_BUDGET);
    repo.write_exclude(&heavy)?;
    let tree = repo.add_all().and_then(|()| repo.git(&["write-tree"]));
    match tree {
        Ok(t) => Ok(Snap {
            tree: t.trim().to_string(),
            workspace: repo.work,
        }),
        Err(e) if e.starts_with("tempo esgotado") => {
            // The first copy of a big workspace hashes every file once; the
            // ones after it only look at what changed (git's stat cache). It
            // used to be killed at the deadline and snapshots went off for a
            // day: now it finishes in the background, once.
            let started = repo.git_dir.join("baseline");
            if !started.exists() {
                let _ = std::fs::write(&started, "");
                repo.spawn_detached(&["add", "-A", "--ignore-errors"])?;
                return Err(
                    "a primeira cópia deste workspace (grande) segue em segundo plano; o desfazer do que o shell mudar volta quando ela terminar"
                        .into(),
                );
            }
            let _ = std::fs::write(&slow, &e);
            Err(e)
        }
        Err(e) => Err(e),
    }
}

/// Paths under `work`, relative and with `/`, that the snapshot leaves out
/// like `.gitignore` entries (a restore neither brings them back nor deletes
/// them): files over [`LARGE_FILE`], and browser profiles (a folder holding
/// `Local State`, what a headless browser leaves behind). Skips the folders
/// [`EXCLUDE`] already leaves out; stops at `deadline` with what it found.
fn heavy_paths(work: &Path, deadline: Instant) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![work.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if Instant::now() >= deadline {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let rel = |p: &Path| {
            p.strip_prefix(work)
                .ok()
                .map(|r| r.to_string_lossy().replace('\\', "/"))
        };
        if dir != work && dir.join("Local State").is_file() {
            if let Some(r) = rel(&dir) {
                out.push(format!("{r}/"));
            }
            continue;
        }
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            let p = e.path();
            if ft.is_dir() {
                let name = e.file_name();
                if !EXCLUDE_DIRS.iter().any(|x| name == *x) {
                    stack.push(p);
                }
            } else if ft.is_file() && e.metadata().is_ok_and(|m| m.len() > LARGE_FILE) {
                if let Some(r) = rel(&p) {
                    out.push(r);
                }
            }
        }
    }
    out.sort();
    out
}

/// `path` as an anchored, literal `.gitignore` line.
fn ignore_line(path: &str) -> String {
    let mut s = String::from("/");
    for c in path.chars() {
        if matches!(c, '*' | '?' | '[' | '\\' | '!' | '#') {
            s.push('\\');
        }
        s.push(c);
    }
    // Trailing spaces are dropped by git unless escaped.
    let body = s.trim_end_matches(' ').len();
    let spaces = s.len() - body;
    s.truncate(body);
    s.push_str(&"\\ ".repeat(spaces));
    s
}

/// FNV-1a: a stable folder name per workspace without another crate.
fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100_0000_01b3)
    })
}

/// `\\?\C:\x` as `C:\x`: git does not understand verbatim paths.
fn plain(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => p,
    }
}

fn open(data_root: &Path, work: &Path, timeout: Duration) -> Result<Repo, String> {
    let work = plain(std::path::absolute(work).map_err(|e| format!("workspace: {e}"))?);
    if !work.is_dir() {
        return Err(format!("workspace não existe: {}", work.display()));
    }
    let key = std::fs::canonicalize(&work).unwrap_or_else(|_| work.clone());
    // Absolute: git runs inside the workspace, where a relative one breaks.
    let root = plain(std::path::absolute(data_root).map_err(|e| e.to_string())?);
    let git_dir = root
        .join("checkpoints")
        .join(".shadow")
        .join(format!("{:016x}", fnv(&key.to_string_lossy())));
    let mut exclude_base = EXCLUDE.to_string();
    // A data root inside the workspace (the database!) is never restored.
    if let Ok(rel) = root.strip_prefix(&work) {
        exclude_base.push_str(&format!("/{}/\n", rel.to_string_lossy().replace('\\', "/")));
    }
    let repo = Repo {
        index: git_dir.join("index"),
        git_dir,
        work,
        timeout,
        deadline: Instant::now() + timeout,
        exclude_base,
    };
    if !repo.git_dir.join("HEAD").exists() {
        std::fs::create_dir_all(&repo.git_dir).map_err(|e| e.to_string())?;
        repo.git(&["init", "-q", "--template="])?;
        let info = repo.git_dir.join("info");
        std::fs::create_dir_all(&info).map_err(|e| e.to_string())?;
        repo.write_exclude(&[])?;
        // Bytes as they are on disk: no eol conversion, no LFS or other filter.
        std::fs::write(
            info.join("attributes"),
            "* -text -filter -ident -working-tree-encoding\n",
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(repo)
}

struct Repo {
    git_dir: PathBuf,
    work: PathBuf,
    index: PathBuf,
    timeout: Duration,
    deadline: Instant,
    /// [`EXCLUDE`] plus the data root when it sits inside the workspace.
    exclude_base: String,
}

impl Repo {
    /// `info/exclude`: the fixed rules and this snapshot's heavy paths.
    fn write_exclude(&self, heavy: &[String]) -> Result<(), String> {
        let mut text = self.exclude_base.clone();
        for p in heavy {
            text.push_str(&ignore_line(p));
            text.push('\n');
        }
        std::fs::write(self.git_dir.join("info").join("exclude"), text).map_err(|e| e.to_string())
    }

    /// Why no snapshot can run now: a background first copy still holds the
    /// index. A lock older than [`BASELINE_STALE`] is from one that died.
    fn baseline_running(&self) -> Option<String> {
        let mut lock = self.index.clone().into_os_string();
        lock.push(".lock");
        let age = std::fs::metadata(&lock)
            .and_then(|m| m.modified())
            .ok()?
            .elapsed()
            .unwrap_or_default();
        if age > BASELINE_STALE {
            let _ = std::fs::remove_file(&lock);
            return None;
        }
        Some(
            "a primeira cópia deste workspace ainda segue em segundo plano; o desfazer do que o shell mudar volta quando ela terminar"
                .into(),
        )
    }

    /// Starts git with no deadline and does not wait for it.
    fn spawn_detached(&self, args: &[&str]) -> Result<(), String> {
        let mut c = self.command(args);
        c.stdout(Stdio::null()).stderr(Stdio::null());
        let mut child = c.spawn().map_err(|e| format!("git: {e}"))?;
        // Reaped by a thread, so no zombie while the app lives; the process
        // keeps running if the app exits first.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    /// git on the shadow repository, with its own index, work tree and
    /// settings, and nothing of the user's git environment or hooks.
    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new("git");
        for (k, _) in std::env::vars_os() {
            if k.to_string_lossy().starts_with("GIT_") {
                c.env_remove(k);
            }
        }
        c.env("GIT_DIR", &self.git_dir)
            .env("GIT_WORK_TREE", &self.work)
            .env("GIT_INDEX_FILE", &self.index)
            .env("LC_ALL", "C")
            .env("LANGUAGE", "C")
            .args(["-c", "core.autocrlf=false", "-c", "core.safecrlf=false"])
            .args(["-c", "core.longpaths=true", "-c", "core.fsmonitor=false"])
            .args(["-c", "core.quotepath=false", "-c", "gc.auto=0"])
            .args([
                "-c",
                "maintenance.auto=false",
                "-c",
                "safe.directory=*",
                "-c",
            ])
            // The user's global hooksPath must not run here.
            .arg(format!(
                "core.hooksPath={}",
                self.git_dir.join("hooks").display()
            ))
            .args(args)
            .current_dir(&self.work)
            .stdin(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        c
    }

    /// Runs git on the shadow repository: `(exit code, stdout, stderr)`.
    /// Killed at the deadline.
    fn run(&self, args: &[&str]) -> Result<(i32, String, String), String> {
        self.run_cmd(self.command(args), args)
    }

    fn run_cmd(&self, mut c: Command, args: &[&str]) -> Result<(i32, String, String), String> {
        c.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = c.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "git não encontrado no PATH".to_string(),
            _ => format!("git: {e}"),
        })?;
        let drain = |r: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut v = Vec::new();
                if let Some(mut r) = r {
                    let _ = r.read_to_end(&mut v);
                }
                String::from_utf8_lossy(&v).into_owned()
            })
        };
        let out = drain(child.stdout.take().map(|s| Box::new(s) as _));
        let err = drain(child.stderr.take().map(|s| Box::new(s) as _));
        let status = loop {
            if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
                break s;
            }
            if Instant::now() >= self.deadline {
                let _ = child.kill();
                let _ = child.wait();
                // A killed `git add` leaves its lock behind, and every later
                // snapshot would fail on it.
                let mut lock = self.index.clone().into_os_string();
                lock.push(".lock");
                let _ = std::fs::remove_file(lock);
                return Err(format!(
                    "tempo esgotado ({} s) em git {}",
                    self.timeout.as_secs(),
                    args[0]
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let (out, err) = (
            out.join().unwrap_or_default(),
            err.join().unwrap_or_default(),
        );
        Ok((status.code().unwrap_or(-1), out, err))
    }

    /// [`Repo::run`] at low priority with `input` on stdin, an error unless
    /// git exits 0.
    fn git_low(&self, args: &[&str], input: &str) -> Result<String, String> {
        let mut c = self.command(args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_4000); // CREATE_NO_WINDOW | BELOW_NORMAL
        }
        // A file, not a pipe: git answers while it reads, and a pipe filled
        // on both sides would stop the two of them.
        let file = self.git_dir.join(format!("stdin.{}", std::process::id()));
        std::fs::write(&file, input).map_err(|e| e.to_string())?;
        let out = std::fs::File::open(&file)
            .map_err(|e| e.to_string())
            .and_then(|f| {
                c.stdin(f);
                self.run_cmd(c, args)
            });
        let _ = std::fs::remove_file(&file);
        match out? {
            (0, out, _) => Ok(out),
            (_, _, err) => Err(format!("git {}: {}", args[0], err.trim())),
        }
    }

    /// Keeps `live` (the trees this repository has) and the index, drops the
    /// rest once it is old, and packs what stays.
    fn compact(&self, live: &[String]) -> Result<(), String> {
        let asked = live.join("\n") + "\n";
        let found = self.git_low(&["cat-file", "--batch-check"], &asked)?;
        let here: Vec<&str> = found
            .lines()
            .filter_map(|l| l.split_once(' '))
            .filter(|(_, rest)| rest.starts_with("tree "))
            .map(|(id, _)| id)
            .collect();
        // git keeps what a ref points at: one per tree, and none left over
        // from a turn that is gone.
        let refs = self.git(&["for-each-ref", "--format=%(objectname)", "refs/keep/"])?;
        let had: Vec<&str> = refs.lines().collect();
        let mut plan = String::new();
        for t in here.iter().filter(|t| !had.contains(t)) {
            plan.push_str(&format!("create refs/keep/{t} {t}\n"));
        }
        for t in had.iter().filter(|t| !here.contains(t)) {
            plan.push_str(&format!("delete refs/keep/{t}\n"));
        }
        self.git_low(&["update-ref", "--stdin"], &plan)?;

        let unfinished = here.is_empty() && !self.index.exists();
        let keep = if unfinished {
            KEEP_UNFINISHED
        } else {
            KEEP_LOOSE
        };
        self.git_low(&["prune", &format!("--expire={keep}")], "")?;
        self.git_low(
            &[
                "-c",
                "pack.threads=2",
                "-c",
                "pack.windowMemory=128m",
                "repack",
                "-A",
                "-d",
                "-q",
                &format!("--unpack-unreachable={keep}"),
            ],
            "",
        )?;
        Ok(())
    }

    /// [`Repo::run`], an error unless git exits 0.
    fn git(&self, args: &[&str]) -> Result<String, String> {
        match self.run(args)? {
            (0, out, _) => Ok(out),
            (_, _, err) => Err(format!("git {}: {}", args[0], err.trim())),
        }
    }

    /// The index becomes the workspace as it is now. Files git cannot read
    /// (locked, a nested repository without a commit) are left out instead
    /// of failing the snapshot.
    fn add_all(&self) -> Result<(), String> {
        match self.run(&["add", "-A", "--ignore-errors"])? {
            (0 | 1, _, _) => Ok(()),
            (_, _, err) => Err(format!("git add: {}", err.trim())),
        }
    }

    /// What differs between the workspace and `tree`; with `apply`, puts the
    /// workspace back (git rewrites changed and deleted files, removes the
    /// new ones and the folders they leave empty).
    fn restore(&self, tree: &str, apply: bool) -> Result<Outcome, String> {
        if apply {
            // The old ignore rules first: with a deleted `.gitignore`, every
            // file it ignored (`.env`, a build) would look new and be removed.
            let _ = self.run(&["checkout", tree, "--", ":(glob)**/.gitignore"]);
        }
        self.add_all()?;
        let diff = self.git(&[
            "diff-index",
            "--cached",
            "--no-renames",
            "--name-status",
            "-z",
            tree,
        ])?;
        let mut parts = diff.split('\0').filter(|s| !s.is_empty());
        let mut changes = Vec::new();
        while let (Some(status), Some(rel)) = (parts.next(), parts.next()) {
            let abs = rel.split('/').fold(self.work.clone(), |p, c| p.join(c));
            changes.push((abs.to_string_lossy().into_owned(), !status.starts_with('A')));
        }
        if !apply || changes.is_empty() {
            return Ok(Outcome {
                changes,
                undo: None,
            });
        }
        // Later work the restore overwrites stays there: [`compact`] keeps
        // what no turn points at for [`KEEP_LOOSE`].
        let now = self.git(&["write-tree"])?;
        self.git(&["read-tree", "--reset", "-u", tree])?;
        Ok(Outcome {
            changes,
            undo: Some(format!(
                "o estado substituído ficou guardado; para recuperá-lo: git --git-dir=\"{}\" --work-tree=\"{}\" checkout {} -- .",
                self.git_dir.display(),
                self.work.display(),
                now.trim()
            )),
        })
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

    /// A 1 GB run folder (a backup, a syslog, a headless browser's profile)
    /// made every snapshot of a project time out: those stay out, code stays.
    #[test]
    fn backups_dumps_and_browser_profiles_stay_out() {
        let t = scratch();
        let w = t.path();
        std::fs::create_dir_all(w.join("src")).unwrap();
        std::fs::write(w.join("src").join("main.go"), b"package main").unwrap();
        let run = w.join(".local-run");
        std::fs::create_dir_all(run.join("profile-edge").join("Default")).unwrap();
        std::fs::write(run.join("profile-edge").join("Local State"), b"{}").unwrap();
        let big = std::fs::File::create(run.join("backup.tgz")).unwrap();
        big.set_len(LARGE_FILE + 1).unwrap();
        std::fs::create_dir_all(w.join("node_modules")).unwrap();
        let nm = std::fs::File::create(w.join("node_modules").join("huge.bin")).unwrap();
        nm.set_len(LARGE_FILE + 1).unwrap();

        let heavy = heavy_paths(w, Instant::now() + WALK_BUDGET);
        assert_eq!(
            heavy,
            vec![".local-run/backup.tgz", ".local-run/profile-edge/"],
            "node_modules is already out by name"
        );
    }

    #[test]
    fn heavy_paths_are_literal_anchored_ignore_lines() {
        assert_eq!(ignore_line("run/a b.tgz"), "/run/a b.tgz");
        assert_eq!(ignore_line("x/[1]*.log"), r"/x/\[1]\*.log");
        assert_eq!(ignore_line("#notes.bin"), r"/\#notes.bin");
        assert_eq!(ignore_line("dump "), r"/dump\ ");
    }

    /// A background first copy that died leaves `index.lock` behind; past
    /// [`BASELINE_STALE`] it no longer blocks snapshots.
    #[test]
    fn only_a_fresh_lock_means_the_first_copy_is_running() {
        let t = scratch();
        let repo = Repo {
            git_dir: t.path().to_path_buf(),
            work: t.path().to_path_buf(),
            index: t.path().join("index"),
            timeout: SNAPSHOT_TIMEOUT,
            deadline: Instant::now(),
            exclude_base: String::new(),
        };
        assert!(repo.baseline_running().is_none());
        let lock = t.path().join("index.lock");
        std::fs::write(&lock, b"").unwrap();
        assert!(repo.baseline_running().is_some());
        let old = std::time::SystemTime::now() - BASELINE_STALE - Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&lock)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(repo.baseline_running().is_none());
        assert!(!lock.exists(), "the dead lock is removed");
    }
}
