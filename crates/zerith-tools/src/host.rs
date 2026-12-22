//! What tools need beyond their arguments: the session they run for, files the
//! session has read, a queue of things the UI should hear about, background
//! jobs, and the one service only the runtime can provide (spawning subagents).
//!
//! One [`Host`] lives in each [`crate::Registry`] and reaches every call as
//! `Exec::host`. The tools crate cannot depend on the runtime, so the runtime
//! binds a [`Services`] implementation per turn (`Host::bind`). An unbound host
//! answers "indisponível neste contexto" and keeps read-before-edit off (a bare
//! `tools call` has no session to track).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

use serde_json::Value;
use zerith_providers::Cancel;

use crate::{Result, ToolError};

/// One `agent` tool call, parsed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentRequest {
    pub description: String,
    pub prompt: String,
    /// `.zerith/agents/<name>.md` or a built-in (`explore`, `general`, `plan`).
    pub agent: Option<String>,
    pub model: Option<String>,
    /// Reasoning effort for this child only; beats the definition's `effort`.
    pub effort: Option<String>,
    pub background: bool,
    /// Optional workspace isolation mode (`"worktree"`).
    pub isolation: Option<String>,
    /// Skills the caller wants preloaded into the child's context, by name.
    /// They join the definition's pinned skills (same prompt budget).
    pub skills: Vec<String>,
}

/// A change observed while a file tool held its path lock.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct AgentFileChange {
    pub path: String,
    pub kind: &'static str,
    pub diff: Option<String>,
}

const FILE_PREVIEW_BYTES: u64 = 64 * 1024;

#[derive(PartialEq)]
enum FileVersion {
    Missing,
    Text(String),
    Opaque,
}

impl FileVersion {
    fn read(path: &Path) -> Self {
        use std::io::Read;
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::Missing,
            Err(_) => return Self::Opaque,
        };
        let mut bytes = Vec::new();
        if file
            .take(FILE_PREVIEW_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() as u64 > FILE_PREVIEW_BYTES
            || bytes.contains(&0)
        {
            return Self::Opaque;
        }
        String::from_utf8(bytes).map_or(Self::Opaque, Self::Text)
    }

    fn text(&self) -> Option<&str> {
        match self {
            Self::Missing => Some(""),
            Self::Text(text) => Some(text),
            Self::Opaque => None,
        }
    }
}

/// The changed lines, without certain secrets (vault values, keys). A file
/// that merely has a password field still shows its diff.
pub(crate) fn file_diff(before: &str, after: &str) -> Option<String> {
    let old: Vec<_> = before.lines().collect();
    let new: Vec<_> = after.lines().collect();
    let start = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let end = old[start..]
        .iter()
        .rev()
        .zip(new[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let old = &old[start..old.len() - end];
    let new = &new[start..new.len() - end];
    if old.is_empty() && new.is_empty() {
        return None;
    }
    let mut diff = format!(
        "@@ -{},{} +{},{} @@\n",
        start + usize::from(!old.is_empty()),
        old.len(),
        start + usize::from(!new.is_empty()),
        new.len()
    );
    for (sign, lines) in [('-', old), ('+', new)] {
        for line in lines.iter().take(40) {
            diff.push(sign);
            diff.extend(line.chars().take(220));
            if line.chars().count() > 220 {
                diff.push('…');
            }
            diff.push('\n');
        }
        if lines.len() > 40 {
            diff.push_str("…\n");
        }
    }
    Some(zerith_security::redact_exact(&diff))
}

type FileChangeHook = Arc<dyn Fn(AgentFileChange) + Send + Sync>;

pub(crate) struct FileEdit {
    hook: FileChangeHook,
    path: PathBuf,
    before: FileVersion,
}

impl FileEdit {
    /// Called only after the tool successfully changes the file.
    pub(crate) fn finish(self) {
        let after = FileVersion::read(&self.path);
        if self.before == after && after != FileVersion::Opaque {
            return;
        }
        let kind = match (&self.before, &after) {
            (FileVersion::Missing, _) => "created",
            (_, FileVersion::Missing) => "deleted",
            _ => "modified",
        };
        (self.hook)(AgentFileChange {
            path: self.path.display().to_string(),
            kind,
            diff: self
                .before
                .text()
                .zip(after.text())
                .and_then(|(a, b)| file_diff(a, b)),
        });
    }
}

/// A skill body, ready for the model.
#[derive(Debug, Clone, PartialEq)]
pub struct SkillLoad {
    pub body: String,
    /// `allowed-tools` from the frontmatter, `None` when it declares none.
    pub allowed_tools: Option<Vec<String>>,
}

/// Something a tool wants the host application to show. The turn loop turns
/// these into `RunEvent`s after each tool group.
#[derive(Debug, Clone, PartialEq)]
pub enum HostEvent {
    Subagent {
        id: String,
        name: String,
        /// `running`, `done`, `failed` or `cancelled`.
        state: String,
        summary: String,
        /// The model the child runs on (empty when it could not be known).
        model: String,
    },
    SubagentChange {
        id: String,
        change: AgentFileChange,
    },
    /// The session's task list changed; the loop reloads and publishes it.
    Tasks,
    /// Incremental stdout/stderr or terminal output while a tool runs.
    ToolProgress {
        tool: String,
        chunk: String,
    },
}

pub type LiveHook = Arc<dyn Fn(HostEvent) + Send + Sync>;

#[derive(Default)]
struct SinkInner {
    queue: Mutex<Vec<HostEvent>>,
    live: Mutex<Option<LiveHook>>,
}

/// A cheap handle to the event queue, usable from worker threads.
#[derive(Clone, Default)]
pub struct EventSink(Arc<SinkInner>);

impl EventSink {
    pub fn set_live(&self, cb: Option<LiveHook>) {
        if let Ok(mut g) = self.0.live.lock() {
            *g = cb;
        }
    }

    pub fn push(&self, e: HostEvent) {
        // While a tool runs, its progress and its subagents' progress go out
        // at once: the loop is blocked in the call and would only drain the
        // queue when it returns, which is exactly what looks frozen.
        if matches!(
            &e,
            HostEvent::ToolProgress { .. }
                | HostEvent::Subagent { .. }
                | HostEvent::SubagentChange { .. }
        ) {
            // Clone outside any queue lock so callbacks never run with locks held.
            let cb = self.0.live.lock().ok().and_then(|g| g.clone());
            if let Some(cb) = cb {
                cb(e);
                return;
            }
        }
        if let Ok(mut q) = self.0.queue.lock() {
            q.push(e);
        }
    }

    pub(crate) fn take(&self) -> Vec<HostEvent> {
        self.0
            .queue
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default()
    }
}

/// What the runtime provides to the tools of one session.
pub trait Services: Send + Sync {
    /// Runs a subagent of `session` to completion and returns its final text;
    /// with `req.background` it returns an id at once and `agent_result`
    /// fetches the outcome later. `deadline` is the tool call's own budget.
    fn agent(
        &self,
        session: &str,
        req: AgentRequest,
        cancel: &Cancel,
        deadline: Instant,
        sink: EventSink,
    ) -> std::result::Result<String, String>;

    /// The final text of a background subagent, waiting for it until
    /// `deadline` or `cancel`; still running then: its state.
    fn agent_result(
        &self,
        session: &str,
        id: &str,
        cancel: &Cancel,
        deadline: Instant,
    ) -> std::result::Result<String, String>;

    /// `agent_list`, `agent_send` or `agent_stop` on the subagents `session`
    /// has running; returns the text the model reads. `cancel` and `deadline`
    /// bound the short wait `list` does for a background child to finish.
    fn agent_control(
        &self,
        _session: &str,
        _op: &str,
        _args: &Value,
        _cancel: &Cancel,
        _deadline: Instant,
    ) -> std::result::Result<String, String> {
        Err("subagentes indisponíveis neste contexto".into())
    }

    /// `investigate`: tests hypotheses in parallel, read-only, and returns the
    /// case board of `session`.
    fn investigate(
        &self,
        _session: &str,
        _args: &Value,
        _cancel: &Cancel,
        _deadline: Instant,
        _sink: EventSink,
    ) -> std::result::Result<String, String> {
        Err("investigação indisponível neste contexto".into())
    }

    /// `task_create`, `task_update` or `task_list` on the session's checklist;
    /// returns the text the model reads.
    fn tasks(&self, session: &str, op: &str, args: &Value) -> std::result::Result<String, String>;

    /// The body of an enabled skill.
    fn skill(&self, name: &str) -> std::result::Result<SkillLoad, String>;

    /// The skills library of this turn (plugin folders included), for
    /// `skill_search`. `None`: no library.
    fn skills_root(&self) -> Option<zerith_skills::Library> {
        None
    }

    /// Searches or reads past session messages. The args are the tool's:
    /// `query`, `session_id`, `around_message_id`, `limit`, `window`.
    fn session_search(&self, _args: &Value) -> std::result::Result<String, String> {
        Err("busca em sessões indisponível neste contexto".into())
    }

    /// Optional fast-apply merge fallback when `edit_file` fails exact and
    /// whitespace matching. Returns `Ok(Some(merged_text))` when applied or
    /// `Ok(None)` when disabled/declined.
    fn apply_edit_fallback(
        &self,
        _path: &Path,
        _file_text: &str,
        _old_string: &str,
        _new_string: &str,
        _cancel: &Cancel,
    ) -> std::result::Result<Option<String>, String> {
        Ok(None)
    }
}

struct Bound {
    session: String,
    services: Arc<dyn Services>,
    /// A child's host: the turn loop must not rebind it to the parent's.
    locked: bool,
}

const MAX_HASH_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReadStamp {
    mtime: SystemTime,
    hash: Option<u64>,
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn read_stamp(path: &Path) -> Option<ReadStamp> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta.modified().ok()?;
    let hash = (meta.len() <= MAX_HASH_BYTES)
        .then(|| std::fs::read(path).ok().map(|b| fnv1a64(&b)))
        .flatten();
    Some(ReadStamp { mtime, hash })
}

fn refreshed_if_unchanged(path: &Path, seen: ReadStamp) -> Option<ReadStamp> {
    seen.hash?;
    let cur = read_stamp(path)?;
    (cur.hash == seen.hash).then_some(cur)
}

type Reads = HashMap<PathBuf, ReadStamp>;

/// Files each session has read, by session id. Process-wide on purpose: a
/// host that builds a fresh `Registry` per turn must not make the model re-read
/// every file it already knows.
static READS: Mutex<Option<HashMap<String, Reads>>> = Mutex::new(None);

/// Files each session has read **in full** (every line), with the stamp seen.
/// A whole-file overwrite needs this, not a one-page read.
type FullReads = HashMap<PathBuf, ReadStamp>;
static FULL_READS: Mutex<Option<HashMap<String, FullReads>>> = Mutex::new(None);

/// Files `session` has read or written (canonical paths): what a parent
/// already knows when it delegates.
pub fn session_reads(session: &str) -> Vec<PathBuf> {
    READS
        .lock()
        .ok()
        .and_then(|g| {
            g.as_ref()
                .and_then(|m| m.get(session))
                .map(|r| r.keys().cloned().collect())
        })
        .unwrap_or_default()
}

/// Records `paths`, as they are on disk now, as read in full by `session`:
/// a child handed a file's whole text by its parent may edit it without
/// reading it again.
pub fn seed_reads(session: &str, paths: &[PathBuf]) {
    for p in paths {
        let Some(stamp) = read_stamp(p) else {
            continue;
        };
        let key = Host::key(p);
        for table in [&READS, &FULL_READS] {
            if let Ok(mut g) = table.lock() {
                g.get_or_insert_with(HashMap::new)
                    .entry(session.to_string())
                    .or_default()
                    .insert(key.clone(), stamp);
            }
        }
    }
}

/// Files being edited right now (see [`Host::lock_path`]).
static EDITING: Mutex<Option<std::collections::HashSet<PathBuf>>> = Mutex::new(None);
static EDIT_FREED: std::sync::Condvar = std::sync::Condvar::new();

/// Failed edit matches per session and file: after the third, the model is
/// told to stop varying the same `old_string` and re-read the file instead of
/// burning turns on near misses (Hermes does the same per path).
static EDIT_FAILS: Mutex<Option<HashMap<String, HashMap<PathBuf, u32>>>> = Mutex::new(None);

/// The `new_string`s each session wrote, per file (hashes, newest 64). A miss
/// whose `new_string` is one of them is the same edit sent twice; a text that
/// merely also appears elsewhere in the file is not.
static APPLIED: Mutex<Option<HashMap<String, AppliedByFile>>> = Mutex::new(None);

/// One session's written `new_string` hashes, per file.
type AppliedByFile = HashMap<PathBuf, Vec<u64>>;

fn edit_text_hash(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.replace("\r\n", "\n").trim().hash(&mut h);
    h.finish()
}

/// Releases a file held by [`Host::lock_path`] when the edit ends.
pub struct PathGuard(PathBuf);

impl Drop for PathGuard {
    fn drop(&mut self) {
        let mut held = EDITING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = held.as_mut() {
            h.remove(&self.0);
        }
        EDIT_FREED.notify_all();
    }
}

/// The folder a snapshot taken before `cmd` must cover. The workspace, as a
/// rule; but a chat opened without a project has the home folder as its
/// workspace, where no snapshot is taken, and its commands work elsewhere
/// (`cd "/d/PROJETOS TESTE/APP/apps/desktop" && sed -i ...`). Then the
/// project the command runs in: the nearest folder with `.git`, or the
/// second level under the drive or the home folder (`D:\PROJETOS TESTE\APP`).
/// Without it a redesign done with `sed`/`cat >>` could not be undone whole.
pub(crate) fn snapshot_root(cmd: &str, dir: &Path, workspace: &Path) -> PathBuf {
    let here = leading_cd(cmd)
        .filter(|p| p.is_absolute() && p.is_dir())
        .unwrap_or_else(|| dir.to_path_buf());
    if !is_broad(workspace) && here.starts_with(workspace) {
        return workspace.to_path_buf();
    }
    if let Some(git) = here.ancestors().find(|a| a.join(".git").exists()) {
        if !is_broad(git) {
            return git.to_path_buf();
        }
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .filter(|h| here.starts_with(h));
    let base = home.unwrap_or_else(|| here.ancestors().last().unwrap_or(&here).to_path_buf());
    match here.strip_prefix(&base) {
        Ok(rest) if rest.components().count() > 2 => {
            base.join(rest.components().take(2).collect::<PathBuf>())
        }
        _ => here,
    }
}

/// A folder no snapshot covers: a drive root or the home folder.
fn is_broad(p: &Path) -> bool {
    if p.parent().is_none() {
        return true;
    }
    ["USERPROFILE", "HOME"]
        .iter()
        .filter_map(std::env::var_os)
        .any(|h| Path::new(&h) == p)
}

/// The folder of a leading `cd X &&` (or `;`), with Git Bash `/d/x` paths
/// read as `D:\x` on Windows.
fn leading_cd(cmd: &str) -> Option<PathBuf> {
    let rest = cmd.trim_start().strip_prefix("cd ")?.trim_start();
    let rest = rest.strip_prefix("/d ").unwrap_or(rest).trim_start();
    let target = if let Some(q) = rest.strip_prefix('"') {
        q.split('"').next()?
    } else if let Some(q) = rest.strip_prefix('\'') {
        q.split('\'').next()?
    } else {
        rest.split(|c: char| c.is_whitespace() || c == '&' || c == ';')
            .next()?
    };
    if target.is_empty() {
        return None;
    }
    let b = target.as_bytes();
    if cfg!(windows)
        && b.len() >= 2
        && b[0] == b'/'
        && b[1].is_ascii_alphabetic()
        && b.get(2).is_none_or(|c| *c == b'/')
    {
        let drive = (b[1] as char).to_ascii_uppercase();
        let tail = target[2..].trim_start_matches('/').replace('/', "\\");
        return Some(PathBuf::from(format!("{drive}:\\{tail}")));
    }
    Some(PathBuf::from(target))
}

/// Runs before a tool mutates a file; an `Err` cancels the edit.
type WriteHook = Arc<dyn Fn(&Path) -> std::result::Result<(), String> + Send + Sync>;
/// Runs with the workspace before a shell command that may mutate it.
type ShellHook = Arc<dyn Fn(&Path) + Send + Sync>;

#[derive(Default)]
pub struct Host {
    /// Called with a path just before a tool mutates it (checkpoints).
    before_write: Mutex<Option<WriteHook>>,
    /// Called before a shell command that is not read-only (checkpoints).
    before_shell: Mutex<Option<ShellHook>>,
    file_change: Mutex<Option<FileChangeHook>>,
    bound: Mutex<Option<Bound>>,
    events: EventSink,
    skills: Mutex<HashMap<String, Option<Vec<String>>>>,
    /// Vault values a tool typed somewhere (browser `fill_secret`): scrubbed
    /// from every later output of this host, so a page that echoes the
    /// password back never hands it to the model.
    secrets: Mutex<Vec<String>>,
    jobs: crate::jobs::Jobs,
}

impl Host {
    pub fn on_file_change(&self, hook: impl Fn(AgentFileChange) + Send + Sync + 'static) {
        if let Ok(mut slot) = self.file_change.lock() {
            *slot = Some(Arc::new(hook));
        }
    }

    pub(crate) fn track_file_edit(&self, path: &Path) -> Option<FileEdit> {
        let hook = self.file_change.lock().ok()?.clone()?;
        Some(FileEdit {
            hook,
            path: path.to_path_buf(),
            before: FileVersion::read(path),
        })
    }

    /// Ties the host to a session. Read-before-edit is enforced from here on.
    /// A no-op on a host bound with [`Host::bind_locked`].
    pub fn bind(&self, session: &str, services: Arc<dyn Services>) {
        self.set(session, services, false);
    }

    /// Like [`Host::bind`], and later `bind` calls are ignored. For a child
    /// whose registry the turn loop would otherwise rebind to the parent.
    pub fn bind_locked(&self, session: &str, services: Arc<dyn Services>) {
        self.set(session, services, true);
    }

    fn set(&self, session: &str, services: Arc<dyn Services>, locked: bool) {
        if let Ok(mut b) = self.bound.lock() {
            if b.as_ref().is_some_and(|b| b.locked) {
                return;
            }
            *b = Some(Bound {
                session: session.to_string(),
                services,
                locked,
            });
        }
    }

    pub fn session(&self) -> Option<String> {
        self.bound.lock().ok()?.as_ref().map(|b| b.session.clone())
    }

    /// The bound session and its services, or "indisponível" when unbound.
    pub(crate) fn bound(&self) -> Result<(String, Arc<dyn Services>)> {
        self.bound
            .lock()
            .ok()
            .and_then(|b| b.as_ref().map(|b| (b.session.clone(), b.services.clone())))
            .ok_or_else(|| ToolError::Failed("indisponível neste contexto".into()))
    }

    pub fn sink(&self) -> EventSink {
        self.events.clone()
    }

    /// Events queued since the last call. Workers push, the loop drains.
    pub fn take_events(&self) -> Vec<HostEvent> {
        self.events.take()
    }

    pub fn session_search(&self, args: &Value) -> Result<String> {
        let (_, svc) = self.bound()?;
        svc.session_search(args).map_err(ToolError::Failed)
    }

    pub(crate) fn apply_edit_fallback(
        &self,
        path: &Path,
        file_text: &str,
        old_string: &str,
        new_string: &str,
        cancel: &Cancel,
    ) -> std::result::Result<Option<String>, String> {
        let Ok((_, svc)) = self.bound() else {
            return Ok(None);
        };
        svc.apply_edit_fallback(path, file_text, old_string, new_string, cancel)
    }

    /// Records that the model loaded a skill, with the `allowed-tools` it
    /// declares (`None`: none declared).
    pub fn note_skill(&self, name: &str, allowed: Option<Vec<String>>) {
        if let Ok(mut s) = self.skills.lock() {
            s.insert(name.to_string(), allowed);
        }
    }

    /// The `allowed-tools` of a skill the model loaded in this host's life.
    /// `None` when it was not loaded or declares none. Advisory: a guard can
    /// narrow the tool set with it.
    pub fn skill_allowed_tools(&self, name: &str) -> Option<Vec<String>> {
        self.skills.lock().ok()?.get(name)?.clone()
    }

    /// Remembers a vault value this host used, to scrub it from outputs.
    pub fn note_secret(&self, value: &str) {
        if value.chars().count() < 4 {
            return;
        }
        if let Ok(mut s) = self.secrets.lock() {
            if !s.iter().any(|v| v == value) {
                s.push(value.to_string());
            }
        }
    }

    /// `text` with every vault value this host used replaced.
    pub fn scrub_secrets(&self, text: &str) -> String {
        let Ok(s) = self.secrets.lock() else {
            return text.to_string();
        };
        s.iter()
            .fold(text.to_string(), |t, v| t.replace(v.as_str(), "[redacted]"))
    }

    pub(crate) fn jobs(&self) -> &crate::jobs::Jobs {
        &self.jobs
    }

    /// New output of this host's `monitor` jobs, one notice per monitor, and
    /// their final notices. The turn loop calls it at each step boundary.
    pub fn monitor_notices(&self) -> Vec<String> {
        self.jobs.session_notices(self.session().as_deref())
    }

    /// Stops this host's monitors without a final notice (the turn was
    /// stopped by the person).
    pub fn stop_monitors(&self) {
        self.jobs.stop_monitors();
    }

    /// Whether a `monitor` job has something new right now (no side effect).
    pub fn monitors_have_news(&self) -> bool {
        self.jobs.monitors_have_news()
    }

    /// Whether a `monitor` job of this host still has something to report.
    pub fn monitors_pending(&self) -> bool {
        self.jobs.monitors_pending()
    }

    // --- read-before-edit -------------------------------------------------

    fn key(path: &Path) -> PathBuf {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    }

    fn with_reads<R>(&self, f: impl FnOnce(&mut Reads) -> R) -> Option<R> {
        let sid = self.session()?;
        let mut g = READS.lock().ok()?;
        Some(f(g
            .get_or_insert_with(HashMap::new)
            .entry(sid)
            .or_default()))
    }

    /// The session has seen `path` as it is on disk now (a read or its own
    /// write). No-op on an unbound host.
    pub fn note_read(&self, path: &Path) {
        let Some(stamp) = read_stamp(path) else {
            return;
        };
        let key = Self::key(path);
        self.with_reads(|r| r.insert(key, stamp));
    }

    /// Records a read that covered the whole file, for whole-file overwrites.
    pub fn note_full_read(&self, path: &Path) {
        let Some(sid) = self.session() else {
            return;
        };
        let Some(stamp) = read_stamp(path) else {
            return;
        };
        let key = Self::key(path);
        if let Ok(mut g) = FULL_READS.lock() {
            g.get_or_insert_with(HashMap::new)
                .entry(sid)
                .or_default()
                .insert(key, stamp);
        }
    }

    /// Err when `path` exists and this session never read it in full, or it
    /// changed since that read. `force: true` in `write_file` bypasses this.
    pub fn check_full_read(&self, path: &Path) -> Result<()> {
        let Some(sid) = self.session() else {
            return Ok(());
        };
        let Ok(mtime) = std::fs::metadata(path).and_then(|m| m.modified()) else {
            // Missing file: creating it is always allowed.
            return Ok(());
        };
        let key = Self::key(path);
        let seen = FULL_READS.lock().ok().and_then(|g| {
            g.as_ref()
                .and_then(|m| m.get(&sid))
                .and_then(|r| r.get(&key).copied())
        });
        match seen {
            Some(seen) if seen.mtime == mtime => Ok(()),
            Some(seen) => {
                if let Some(cur) = refreshed_if_unchanged(path, seen) {
                    if let Ok(mut g) = FULL_READS.lock() {
                        g.get_or_insert_with(HashMap::new)
                            .entry(sid)
                            .or_default()
                            .insert(key.clone(), cur);
                    }
                    self.with_reads(|r| r.insert(key, cur));
                    return Ok(());
                }
                Err(ToolError::Failed(format!(
                    "{} mudou depois da leitura completa; releia o arquivo inteiro com read_file antes de sobrescrevê-lo",
                    path.display()
                )))
            }
            None => Err(ToolError::Failed(format!(
                "para sobrescrever {} inteiro, leia o arquivo inteiro com read_file (sem offset/limit) antes; para mudanças pontuais use edit_file/multi_edit/apply_patch. Se já leu tudo e quer sobrescrever assim mesmo, envie force=true",
                path.display()
            ))),
        }
    }

    /// Returns workspace-relative display names (up to 8) of files already read
    /// in this session whose content changed on disk. Refreshes `mtime` when
    /// content hash matches (e.g. a formatter or editor touched the file
    /// without altering bytes).
    pub fn stale_read_paths(&self, workspace: &Path) -> Vec<String> {
        let Some(entries) =
            self.with_reads(|r| r.iter().map(|(p, s)| (p.clone(), *s)).collect::<Vec<_>>())
        else {
            return Vec::new();
        };
        let ws = Self::key(workspace);
        let mut stale = Vec::new();
        for (path, seen) in entries {
            let Ok(mtime) = std::fs::metadata(&path).and_then(|m| m.modified()) else {
                continue;
            };
            if mtime == seen.mtime {
                continue;
            }
            if let Some(cur) = refreshed_if_unchanged(&path, seen) {
                self.with_reads(|r| r.insert(path, cur));
                continue;
            }
            let shown = path
                .strip_prefix(&ws)
                .or_else(|_| path.strip_prefix(workspace))
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| path.display().to_string());
            stale.push(shown);
            if stale.len() >= 8 {
                break;
            }
        }
        stale
    }

    /// Files this session has read or written (canonical paths; empty on an
    /// unbound host). Seeds the `repo_map` ranking.
    pub fn seen_paths(&self) -> Vec<PathBuf> {
        self.with_reads(|r| r.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Counts one failed match for `path` and returns the running total for
    /// this session. Unbound hosts always answer 1.
    pub fn note_edit_failure(&self, path: &Path) -> u32 {
        let Some(sid) = self.session() else {
            return 1;
        };
        let key = Self::key(path);
        let Ok(mut g) = EDIT_FAILS.lock() else {
            return 1;
        };
        let map = g
            .get_or_insert_with(HashMap::new)
            .entry(sid)
            .or_default()
            .entry(key)
            .or_insert(0);
        *map = map.saturating_add(1);
        *map
    }

    /// A successful edit clears the miss counter for that file.
    pub fn clear_edit_failures(&self, path: &Path) {
        let Some(sid) = self.session() else {
            return;
        };
        let key = Self::key(path);
        if let Ok(mut g) = EDIT_FAILS.lock() {
            if let Some(map) = g.as_mut().and_then(|m| m.get_mut(&sid)) {
                map.remove(&key);
            }
        }
    }

    /// Records that this session wrote `new` into `path`.
    pub fn note_applied(&self, path: &Path, new: &str) {
        let Some(sid) = self.session() else {
            return;
        };
        let key = Self::key(path);
        if let Ok(mut g) = APPLIED.lock() {
            let seen = g
                .get_or_insert_with(HashMap::new)
                .entry(sid)
                .or_default()
                .entry(key)
                .or_default();
            seen.push(edit_text_hash(new));
            if seen.len() > 64 {
                seen.remove(0);
            }
        }
    }

    /// Whether this session already wrote `new` into `path`.
    pub fn applied_before(&self, path: &Path, new: &str) -> bool {
        let Some(sid) = self.session() else {
            return false;
        };
        let key = Self::key(path);
        let h = edit_text_hash(new);
        APPLIED.lock().ok().is_some_and(|g| {
            g.as_ref()
                .and_then(|m| m.get(&sid))
                .and_then(|m| m.get(&key))
                .is_some_and(|v| v.contains(&h))
        })
    }

    /// Registers the hook run before `write_file` / `edit_file` mutate a
    /// file. An `Err` aborts the edit and is shown to the model.
    pub fn on_before_write(
        &self,
        f: impl Fn(&Path) -> std::result::Result<(), String> + Send + Sync + 'static,
    ) {
        *self.before_write.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(f));
    }

    /// Runs the registered pre-write hook, if any.
    pub fn before_write(&self, path: &Path) -> Result<()> {
        let hook = self
            .before_write
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match hook {
            Some(f) => f(path).map_err(|e| {
                ToolError::Failed(format!("checkpoint falhou, edição cancelada: {e}"))
            }),
            None => Ok(()),
        }
    }

    /// Registers the hook run before a shell command that is not read-only
    /// (foreground or background), with the folder it runs in. It cannot
    /// cancel the command.
    pub fn on_before_shell(&self, f: impl Fn(&Path) + Send + Sync + 'static) {
        *self.before_shell.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(f));
    }

    /// Runs the registered pre-shell hook unless `cmd` is read-only.
    pub fn before_shell(&self, cmd: &str, workspace: &Path) {
        self.before_shell_in(cmd, workspace, workspace);
    }

    /// [`Self::before_shell`] for a command that runs in `dir`: the snapshot
    /// covers [`snapshot_root`], the project the command really changes.
    pub fn before_shell_in(&self, cmd: &str, dir: &Path, workspace: &Path) {
        let hook = self
            .before_shell
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(f) = hook {
            if !zerith_core::shellparse::all_read_only(cmd) {
                f(&snapshot_root(cmd, dir, workspace));
            }
        }
    }

    /// Runs the registered workspace snapshot hook unconditionally (for `apply_patch`
    /// and arbitrary mutators that may delete, move, or create multiple files).
    pub fn snapshot_workspace(&self, workspace: &Path) {
        let hook = self
            .before_shell
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(f) = hook {
            f(workspace);
        }
    }

    /// Holds `path` for one edit, from the read-before-write check to the
    /// write. Parallel `agent` calls share the workspace: two children editing
    /// the same file inside that window both passed the mtime check and one
    /// change was lost. The guard serializes edits of one file, so the second
    /// sees the first's write and is told to read again.
    pub fn lock_path(path: &Path) -> PathGuard {
        let key = Self::key(path);
        let mut held = EDITING.lock().unwrap_or_else(|e| e.into_inner());
        while held.get_or_insert_with(Default::default).contains(&key) {
            held = EDIT_FREED.wait(held).unwrap_or_else(|e| e.into_inner());
        }
        held.get_or_insert_with(Default::default)
            .insert(key.clone());
        PathGuard(key)
    }

    /// Err (pt-BR, for the model) when `path` exists, this session never read
    /// it, or its content changed since. New files and unbound hosts pass.
    pub fn check_editable(&self, path: &Path) -> Result<()> {
        if self.session().is_none() {
            return Ok(());
        }
        let Ok(mtime) = std::fs::metadata(path).and_then(|m| m.modified()) else {
            return Ok(());
        };
        let key = Self::key(path);
        match self.with_reads(|r| r.get(&key).copied()).flatten() {
            None => Err(ToolError::Failed(format!(
                "leia {} com read_file antes de alterá-lo: editar sem ver o conteúdo atual é arriscado",
                path.display()
            ))),
            Some(seen) if seen.mtime == mtime => Ok(()),
            Some(seen) => {
                if let Some(cur) = refreshed_if_unchanged(path, seen) {
                    self.with_reads(|r| r.insert(key, cur));
                    return Ok(());
                }
                Err(ToolError::Failed(format!(
                    "{} mudou depois da última leitura (por outro comando, formatter, subagente ou edição anterior); chame read_file de novo antes de alterá-lo (para várias edições no mesmo arquivo, agrupe em multi_edit)",
                    path.display()
                )))
            }
        }
    }
}

#[cfg(test)]
mod read_stamp_tests {
    use super::*;
    use std::time::{Duration, Instant};

    struct NoServices;

    impl Services for NoServices {
        fn agent(
            &self,
            _: &str,
            _: AgentRequest,
            _: &Cancel,
            _: Instant,
            _: EventSink,
        ) -> std::result::Result<String, String> {
            Err("no agent".into())
        }
        fn agent_result(
            &self,
            _: &str,
            _: &str,
            _: &Cancel,
            _: Instant,
        ) -> std::result::Result<String, String> {
            Err("no agent".into())
        }
        fn tasks(
            &self,
            _: &str,
            _: &str,
            _: &serde_json::Value,
        ) -> std::result::Result<String, String> {
            Err("no tasks".into())
        }
        fn skill(&self, _: &str) -> std::result::Result<SkillLoad, String> {
            Err("no skills".into())
        }
    }

    #[test]
    fn touched_mtime_with_same_bytes_stays_editable_and_real_change_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("WhatsAppPanel.tsx");
        std::fs::write(&file, "export const x = 1;\n").unwrap();

        let host = Host::default();
        let sid = format!("read-stamp-test-{}", std::process::id());
        host.bind(&sid, Arc::new(NoServices));
        host.note_read(&file);
        host.note_full_read(&file);

        // Bump mtime without altering file bytes (e.g. editor/watcher touch).
        let bumped = SystemTime::now() + Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(bumped)
            .unwrap();

        assert!(host.stale_read_paths(dir.path()).is_empty());
        assert!(host.check_editable(&file).is_ok());
        assert!(host.check_full_read(&file).is_ok());

        // Real content change must be detected, reported as stale, and blocked.
        std::fs::write(&file, "export const x = 2;\n").unwrap();
        let later = bumped + Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(later)
            .unwrap();

        let stale = host.stale_read_paths(dir.path());
        assert_eq!(stale, vec!["WhatsAppPanel.tsx"]);
        let err = host.check_editable(&file).unwrap_err().to_string();
        assert!(
            err.contains("mudou depois da última leitura") && err.contains("multi_edit"),
            "{err}"
        );
        assert!(host.check_full_read(&file).is_err());
    }
}
