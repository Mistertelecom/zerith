//! A subagent's own copy of the conversation folder: the files as they are
//! now, committed or not, with or without git. What it changes is brought
//! back when it ends, and what two of them changed on the same lines is
//! reported instead of overwritten.
//!
//! In a git repository the copy is a worktree, so git works inside it; the
//! files the person has not committed yet are laid over it (a worktree alone
//! starts from the last commit, and the child would work on old code).
//! Dependency folders (`node_modules`, `.venv`) are links to the originals,
//! and so is a top folder with thousands of files (a toolchain beside the
//! code): copying them would take longer than the task.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex};
use std::time::Duration;

use zerith_sessions::checkpoints::Checkpoint;

/// Past these the child runs in the shared folder, as without isolation.
const MAX_FILES: usize = 20_000;
const MAX_BYTES: u64 = 600 * 1024 * 1024;
/// A dump or a release binary: not copied, and not looked at afterwards.
const LARGE_FILE: u64 = 16 * 1024 * 1024;
const LIST_BUDGET: Duration = Duration::from_secs(45);
/// A top folder with more files than this is linked, not copied.
const HEAVY: usize = 3000;
const WORKERS: usize = 6;
const LINKED: [&str; 3] = ["node_modules", ".venv", "venv"];

/// One child's work comes back at a time.
static MERGING: Mutex<()> = Mutex::new(());

/// A file and what the child left in it; `None`: deleted.
type Change = (String, Option<Vec<u8>>);

struct Was {
    hash: u64,
    /// Where its bytes are in the pack.
    at: u64,
    len: u64,
}

pub(crate) struct Isolated {
    /// The person's folder, or the top of its repository.
    root: PathBuf,
    dir: PathBuf,
    /// The conversation folder inside `root`.
    sub: PathBuf,
    git: bool,
    /// Every file as the child found it, for the three-way merge.
    was: HashMap<String, Was>,
    pack: PathBuf,
    links: Vec<PathBuf>,
    /// Top folders that are the originals, by name.
    shared: Vec<String>,
    active: bool,
}

fn git() -> std::process::Command {
    #[allow(unused_mut)]
    let mut cmd = std::process::Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

fn git_in(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = git().arg("-C").arg(dir).args(args).output().ok()?;
    out.status.success().then_some(out.stdout)
}

fn hash(bytes: &[u8]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// The project's files, relative with `/`: what git tracks or would, else a
/// walk that respects `.gitignore`; and the folders too heavy to copy.
fn files(root: &Path, git: bool, heavy: usize) -> Result<(Vec<String>, Vec<String>), String> {
    if git {
        let out = git_in(root, &["ls-files", "-co", "--exclude-standard", "-z"])
            .ok_or("git ls-files falhou")?;
        let mut list: Vec<String> = out
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect();
        list.dedup();
        return Ok((list, Vec::new()));
    }
    zerith_tools::project_files(root, heavy, LIST_BUDGET)
}

fn link(at: &Path, to: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // A junction needs no administrator; a symlink does.
        std::process::Command::new("cmd")
            .raw_arg(format!(
                "/d /c mklink /J \"{}\" \"{}\"",
                at.display(),
                to.display()
            ))
            .creation_flags(0x0800_0000)
            .output()
            .is_ok_and(|o| o.status.success())
    }
    #[cfg(not(windows))]
    std::os::unix::fs::symlink(to, at).is_ok()
}

fn unlink(at: &Path) -> bool {
    // Removes the link only: neither call follows it.
    if std::fs::symlink_metadata(at).is_err() {
        return true;
    }
    #[cfg(windows)]
    return std::fs::remove_dir(at).is_ok();
    #[cfg(not(windows))]
    std::fs::remove_file(at).is_ok()
}

impl Isolated {
    pub fn enter(workspace: &Path, id: &str) -> Result<Self, String> {
        let base = std::env::temp_dir().join("zerith-iso");
        std::fs::create_dir_all(&base).map_err(|e| e.to_string())?;
        // git answers with links resolved; both sides have to agree.
        let real = std::fs::canonicalize(workspace).map_err(|e| e.to_string())?;
        // A folder its repository ignores is not in any checkout of it.
        let ignored = git_in(workspace, &["check-ignore", "-q", "."]).is_some();
        let top = git_in(workspace, &["rev-parse", "--show-toplevel"])
            .filter(|_| !ignored)
            .map(|o| PathBuf::from(String::from_utf8_lossy(&o).trim().to_string()))
            .and_then(|t| std::fs::canonicalize(&t).ok().map(|c| (t, c)));
        let dir = base.join(id);
        if dir.exists() {
            return Err(format!("{} já existe", dir.display()));
        }
        let mut made = Self {
            root: workspace.to_path_buf(),
            sub: PathBuf::new(),
            git: false,
            was: HashMap::new(),
            pack: base.join(format!("{id}.base")),
            links: Vec::new(),
            shared: Vec::new(),
            active: true,
            dir,
        };
        if let Some((top, canon)) = top {
            let sub = real.strip_prefix(&canon).unwrap_or(Path::new(""));
            // A repository with no commit yet has nothing to check out.
            let ok = git_in(
                &top,
                &["worktree", "add", "--detach", &made.dir.to_string_lossy()],
            )
            .is_some();
            if ok {
                made.git = true;
                made.sub = sub.to_path_buf();
                // The workspace as the person wrote it, minus the subfolder.
                made.root = match sub.components().count() {
                    0 => workspace.to_path_buf(),
                    _ => top,
                };
            }
        }
        if let Err(e) = made.fill() {
            made.remove();
            return Err(e);
        }
        Ok(made)
    }

    fn fill(&mut self) -> Result<(), String> {
        let (list, heavy) = files(&self.root, self.git, HEAVY)?;
        if list.len() > MAX_FILES {
            return Err(format!("a pasta tem mais de {MAX_FILES} arquivos"));
        }
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let mut parents: HashSet<PathBuf> = HashSet::new();
        for f in &list {
            if let Some(p) = Path::new(f).parent() {
                if parents.insert(p.to_path_buf()) {
                    let _ = std::fs::create_dir_all(self.dir.join(p));
                }
            }
        }
        let (tx, rx) = mpsc::sync_channel::<Result<(String, Vec<u8>), String>>(64);
        let (root, dir) = (self.root.clone(), self.dir.clone());
        let mut pack =
            std::io::BufWriter::new(std::fs::File::create(&self.pack).map_err(|e| e.to_string())?);
        let mut at = 0u64;
        std::thread::scope(|s| {
            for chunk in list.chunks(list.len().div_ceil(WORKERS).max(1)) {
                let (tx, root, dir) = (tx.clone(), &root, &dir);
                s.spawn(move || {
                    for rel in chunk {
                        let (from, to) = (root.join(rel), dir.join(rel));
                        let Ok(meta) = std::fs::symlink_metadata(&from) else {
                            // Tracked, and deleted by the person since.
                            let _ = std::fs::remove_file(&to);
                            continue;
                        };
                        if !meta.is_file() || meta.len() > LARGE_FILE {
                            continue;
                        }
                        let sent = std::fs::read(&from)
                            .and_then(|b| {
                                if std::fs::read(&to).ok().as_ref() != Some(&b) {
                                    std::fs::write(&to, &b)?;
                                }
                                Ok((rel.clone(), b))
                            })
                            .map_err(|e| format!("{rel}: {e}"));
                        if tx.send(sent).is_err() {
                            return;
                        }
                    }
                });
            }
            drop(tx);
            for got in rx {
                let (rel, bytes) = got?;
                let len = bytes.len() as u64;
                if at + len > MAX_BYTES {
                    return Err("a pasta é grande demais para copiar".to_string());
                }
                pack.write_all(&bytes).map_err(|e| e.to_string())?;
                let hash = hash(&bytes);
                self.was.insert(rel, Was { hash, at, len });
                at += len;
            }
            pack.flush().map_err(|e| e.to_string())
        })?;
        for name in heavy {
            let to = self.dir.join(&name);
            if link(&to, &self.root.join(&name)) {
                self.links.push(to);
                self.shared.push(name);
            }
        }
        parents.insert(PathBuf::new());
        for p in parents {
            for name in LINKED {
                let (from, to) = (self.root.join(&p).join(name), self.dir.join(&p).join(name));
                if from.is_dir() && !to.exists() && link(&to, &from) {
                    self.links.push(to);
                }
            }
        }
        Ok(())
    }

    /// The conversation folder inside the copy.
    pub fn workspace(&self) -> PathBuf {
        if self.sub.as_os_str().is_empty() {
            self.dir.clone()
        } else {
            self.dir.join(&self.sub)
        }
    }

    /// `text` with the paths of the person's folder pointing at the copy: the
    /// parent writes them whole in the task.
    pub fn for_copy(&self, text: &str) -> String {
        swap_paths(text, &self.root, &self.dir)
    }

    /// Copy and original, for [`swap_paths`] back.
    pub fn dirs(&self) -> (PathBuf, PathBuf) {
        (self.dir.clone(), self.root.clone())
    }

    pub fn note(&self) -> String {
        let shared = if self.shared.is_empty() {
            String::new()
        } else {
            format!(
                " Estas pastas são as originais, por serem grandes demais: {}; não edite nelas.",
                self.shared.join(", ")
            )
        };
        format!(
            "\n\n[Você trabalha em uma cópia isolada da pasta: `{}`. Edite e teste só dentro dela, com caminhos relativos; o que você mudar volta sozinho para a pasta original quando você terminar.{shared}]",
            self.workspace().display()
        )
    }

    fn before(&self, w: &Was) -> Option<Vec<u8>> {
        let mut f = std::fs::File::open(&self.pack).ok()?;
        f.seek(SeekFrom::Start(w.at)).ok()?;
        let mut b = vec![0; usize::try_from(w.len).ok()?];
        f.read_exact(&mut b).ok()?;
        Some(b)
    }

    /// Files the child wrote (`Some(bytes)`) or deleted (`None`).
    fn changes(&self) -> Result<Vec<Change>, String> {
        // Everything this time: a build may have filled a folder of the copy.
        let (now, _) = files(&self.dir, self.git, usize::MAX)?;
        let mut out = Vec::new();
        for rel in &now {
            let path = self.dir.join(rel);
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue; // deleted: below
            };
            // Left out of the copy, or built by the child.
            if !meta.is_file() || meta.len() > LARGE_FILE {
                continue;
            }
            let bytes = std::fs::read(&path).map_err(|e| format!("{rel}: {e}"))?;
            if self.was.get(rel).is_none_or(|w| w.hash != hash(&bytes)) {
                out.push((rel.clone(), Some(bytes)));
            }
        }
        for rel in self.was.keys() {
            if !self.dir.join(rel).exists() {
                out.push((rel.clone(), None));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }

    /// Brings one file back. `Err`: someone else changed the same thing.
    fn bring(&self, rel: &str, new: Option<&[u8]>, undo: Option<&Checkpoint>) -> Result<(), ()> {
        let target = self.root.join(rel);
        let now = std::fs::read(&target).ok();
        if now.as_deref() == new {
            return Ok(());
        }
        let was = self.was.get(rel);
        let untouched = match (&now, was) {
            (Some(n), Some(w)) => hash(n) == w.hash,
            (None, None) => true,
            _ => false,
        };
        let merged;
        let write = if untouched {
            new
        } else {
            let (Some(n), Some(w), Some(mine)) = (&now, was, new) else {
                return Err(());
            };
            let old = self.before(w).ok_or(())?;
            merged = self.three_way(n, &old, mine).ok_or(())?;
            Some(merged.as_slice())
        };
        if let Some(c) = undo {
            let _ = c.record_file(&target);
        }
        match write {
            Some(b) => {
                if let Some(p) = target.parent() {
                    std::fs::create_dir_all(p).map_err(|_| ())?;
                }
                std::fs::write(&target, b).map_err(|_| ())
            }
            None => std::fs::remove_file(&target).map_err(|_| ()),
        }
    }

    /// Both changes in one text, when they are not on the same lines.
    fn three_way(&self, theirs: &[u8], old: &[u8], mine: &[u8]) -> Option<Vec<u8>> {
        if [theirs, old, mine].iter().any(|b| b.contains(&0)) {
            return None;
        }
        let part = |ext: &str| self.pack.with_extension(ext);
        let (a, o, b) = (part("ours"), part("old"), part("theirs"));
        std::fs::write(&a, theirs).ok()?;
        std::fs::write(&o, old).ok()?;
        std::fs::write(&b, mine).ok()?;
        let out = git()
            .args(["merge-file", "-p", "-q"])
            .args([&a, &o, &b])
            .output();
        for p in [a, o, b] {
            let _ = std::fs::remove_file(p);
        }
        out.ok().filter(|o| o.status.success()).map(|o| o.stdout)
    }

    /// The child ended with work worth having: brings it to the person's
    /// folder and says what came and what did not. `None`: it changed nothing.
    pub fn finish(mut self, undo: Option<&Checkpoint>) -> Option<String> {
        let changes = match self.changes() {
            Ok(c) => c,
            Err(e) => {
                self.active = false;
                return Some(format!(
                    "\n\n[cópia isolada preservada em {}: não deu para comparar os arquivos ({e}); nada foi juntado]",
                    self.dir.display()
                ));
            }
        };
        if changes.is_empty() {
            self.remove();
            return None;
        }
        let _one = MERGING.lock().unwrap_or_else(|e| e.into_inner());
        let (mut came, mut clash) = (Vec::new(), Vec::new());
        for (rel, new) in &changes {
            match self.bring(rel, new.as_deref(), undo) {
                Ok(()) => came.push(rel.as_str()),
                Err(()) => clash.push(rel.as_str()),
            }
        }
        let mut note = String::from("\n\n");
        if !came.is_empty() {
            note.push_str(&format!(
                "[cópia isolada: {} arquivo(s) já juntado(s) à pasta da conversa: {}]",
                came.len(),
                some(&came)
            ));
        }
        if clash.is_empty() {
            self.remove();
        } else {
            self.active = false;
            let _ = std::fs::remove_file(&self.pack);
            note.push_str(&format!(
                "\n[CONFLITO em {}: a pasta da conversa mudou nas mesmas linhas enquanto este subagente trabalhava. Ela ficou como estava; a versão dele está em {}. Junte à mão antes de dar o trabalho como pronto.]",
                some(&clash),
                self.dir.display()
            ));
        }
        Some(note)
    }

    /// The child was stopped or failed: its edits stay in the copy, named.
    fn keep(&mut self) -> Option<String> {
        if !std::mem::take(&mut self.active) {
            return None;
        }
        let changed: Vec<String> = match self.changes() {
            Ok(c) => c.into_iter().map(|(rel, _)| rel).collect(),
            Err(_) => vec!["não deu para listar".into()],
        };
        if changed.is_empty() {
            self.remove();
            return None;
        }
        let _ = std::fs::remove_file(&self.pack);
        let names: Vec<&str> = changed.iter().map(String::as_str).collect();
        Some(format!(
            "\n\n[cópia isolada preservada em {}; nada foi juntado à pasta da conversa. Alterados: {}]",
            self.dir.display(),
            some(&names)
        ))
    }

    pub fn leave(mut self) -> Option<String> {
        self.keep()
    }

    /// Links first, one by one: nothing below may reach the originals.
    fn remove(&mut self) {
        self.active = false;
        let _ = std::fs::remove_file(&self.pack);
        if !self.links.iter().all(|l| unlink(l)) {
            return;
        }
        if self.git {
            let dir = self.dir.to_string_lossy().into_owned();
            let _ = git_in(&self.root, &["worktree", "remove", "--force", &dir]);
        }
        let _ = std::fs::remove_dir_all(&self.dir);
        if self.git {
            let _ = git_in(&self.root, &["worktree", "prune"]);
        }
    }
}

/// Error paths (panic, cancel) drop the guard: edits survive that too.
impl Drop for Isolated {
    fn drop(&mut self) {
        self.keep();
    }
}

fn some(names: &[&str]) -> String {
    let mut out = names
        .iter()
        .take(12)
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > 12 {
        out.push_str(&format!(" e mais {}", names.len() - 12));
    }
    out
}

/// Replaces the folder `from` by `to`, in the three ways it is written on
/// Windows (`D:\x`, `D:/x`, `/d/x`).
pub(crate) fn swap_paths(text: &str, from: &Path, to: &Path) -> String {
    let (from, to) = (from.to_string_lossy(), to.to_string_lossy());
    let slash = |p: &str| p.replace('\\', "/");
    // git writes `D:/x`: the text may still have it the other way.
    let native = |p: &str| match cfg!(windows) {
        true => p.replace('/', "\\"),
        false => p.to_string(),
    };
    let msys = |p: &str| {
        let p = slash(p);
        match p.split_once(":/") {
            Some((d, rest)) if d.len() == 1 => format!("/{}/{rest}", d.to_ascii_lowercase()),
            _ => p,
        }
    };
    let mut out = text.to_string();
    let mut done: Vec<String> = Vec::new();
    for (f, t) in [
        (native(&from), native(&to)),
        (slash(&from), slash(&to)),
        (msys(&from), msys(&to)),
    ] {
        let f = f.trim_end_matches(['/', '\\']).to_string();
        if f.is_empty() || done.contains(&f) {
            continue;
        }
        out = swap(&out, &f, &t);
        done.push(f);
    }
    out
}

fn swap(text: &str, from: &str, to: &str) -> String {
    // Same length byte for byte: only ASCII letters change.
    let fold = |s: &str| {
        if cfg!(windows) {
            s.to_ascii_lowercase()
        } else {
            s.to_string()
        }
    };
    let (hay, needle) = (fold(text), fold(from));
    let (mut out, mut last) = (String::with_capacity(text.len()), 0);
    for (i, _) in hay.match_indices(&needle) {
        let end = i + needle.len();
        // `D:\app` is not the start of `D:\apple`.
        let whole = !hay[end..]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || matches!(c, '-' | '_'));
        if i >= last && whole {
            out.push_str(&text[last..i]);
            out.push_str(to);
            last = end;
        }
    }
    out.push_str(&text[last..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, rel: &str, text: &str) {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn read(dir: &Path, rel: &str) -> String {
        std::fs::read_to_string(dir.join(rel)).unwrap()
    }

    fn id(name: &str) -> String {
        format!("t{}-{name}", std::process::id())
    }

    const TEN: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";

    /// Two children on the same folder, no git: both works come back, and
    /// the file both touched has the two changes.
    #[test]
    fn two_children_in_a_folder_without_git_both_come_back() {
        let ws = tempfile::tempdir().unwrap();
        let w = ws.path();
        write(w, "src/a.go", TEN);
        write(w, "src/gone.go", "x\n");
        write(w, ".gitignore", "cache/\n");
        write(w, "cache/big.bin", "lixo");
        write(w, "node_modules/dep/index.js", "dep");
        let one = Isolated::enter(w, &id("one")).unwrap();
        let two = Isolated::enter(w, &id("two")).unwrap();
        let (c1, c2) = (one.workspace(), two.workspace());
        assert!(!c1.join("cache").exists(), "ignored files stay out");
        assert_eq!(read(&c1, "node_modules/dep/index.js"), "dep");

        write(&c1, "src/a.go", &TEN.replace("2\n", "dois\n"));
        write(&c1, "src/new.go", "novo\n");
        std::fs::remove_file(c1.join("src/gone.go")).unwrap();
        write(&c2, "src/a.go", &TEN.replace("9\n", "nove\n"));
        assert_eq!(read(w, "src/a.go"), TEN, "nothing leaks while they work");

        let n = one.finish(None).unwrap();
        assert!(
            n.contains("3 arquivo(s)") && n.contains("src/new.go"),
            "{n}"
        );
        let n = two.finish(None).unwrap();
        assert!(n.contains("1 arquivo(s)") && !n.contains("CONFLITO"), "{n}");
        assert_eq!(
            read(w, "src/a.go"),
            TEN.replace("2\n", "dois\n").replace("9\n", "nove\n")
        );
        assert!(!w.join("src/gone.go").exists());
        assert!(!c1.exists() && !c2.exists(), "clean copies are removed");
        assert_eq!(
            read(w, "node_modules/dep/index.js"),
            "dep",
            "removing the copy never reaches the linked originals"
        );
    }

    /// A toolchain kept beside the code is linked: usable, never copied, and
    /// still there when the copy goes.
    #[test]
    fn a_heavy_folder_is_linked_and_survives_the_copy() {
        let ws = tempfile::tempdir().unwrap();
        let w = ws.path();
        write(w, "server/main.go", "package main\n");
        std::fs::create_dir_all(w.join("tools/go")).unwrap();
        for n in 0..=HEAVY {
            std::fs::write(w.join(format!("tools/go/{n}")), "").unwrap();
        }
        let one = Isolated::enter(w, &id("heavy")).unwrap();
        let copy = one.workspace();
        assert!(one.note().contains("tools"), "{}", one.note());
        assert!(copy.join("tools/go/1").exists() && copy.join("server/main.go").exists());
        write(&copy, "server/main.go", "package main // novo\n");
        assert!(one.finish(None).unwrap().contains("1 arquivo(s)"));
        assert!(!copy.exists());
        assert_eq!(
            std::fs::read_dir(w.join("tools/go")).unwrap().count(),
            HEAVY + 1
        );
    }

    /// Real folder, read only: `ZERITH_COPY_OF=<pasta> cargo test ... --ignored`.
    #[test]
    #[ignore]
    fn measure_a_real_folder() {
        let from = PathBuf::from(std::env::var("ZERITH_COPY_OF").unwrap());
        let t = std::time::Instant::now();
        let one = Isolated::enter(&from, &id("real")).unwrap();
        println!(
            "MEDIDA copia: {} arquivos em {:.1}s; ligadas: {:?}",
            one.was.len(),
            t.elapsed().as_secs_f32(),
            one.shared
        );
        let (t, copy) = (std::time::Instant::now(), one.workspace());
        assert!(one.finish(None).is_none(), "nothing changed");
        println!("MEDIDA volta: {:.1}s", t.elapsed().as_secs_f32());
        assert!(!copy.exists() && from.exists());
    }

    #[test]
    fn the_same_line_changed_twice_is_a_conflict_and_nothing_is_lost() {
        let ws = tempfile::tempdir().unwrap();
        let w = ws.path();
        write(w, "a.txt", TEN);
        let one = Isolated::enter(w, &id("clash")).unwrap();
        let copy = one.workspace();
        write(&copy, "a.txt", &TEN.replace("5\n", "cinco\n"));
        write(&copy, "b.txt", "ok\n");
        write(w, "a.txt", &TEN.replace("5\n", "five\n"));
        let n = one.finish(None).unwrap();
        assert!(n.contains("CONFLITO em a.txt"), "{n}");
        assert_eq!(read(w, "a.txt"), TEN.replace("5\n", "five\n"));
        assert_eq!(read(w, "b.txt"), "ok\n");
        assert_eq!(read(&copy, "a.txt"), TEN.replace("5\n", "cinco\n"));
        std::fs::remove_dir_all(&copy).unwrap();
    }

    /// In a repository the child starts from what is on disk, not from the
    /// last commit, and has git.
    #[test]
    fn a_repository_copy_has_the_uncommitted_work_and_leaves_no_worktree() {
        let ws = tempfile::tempdir().unwrap();
        let w = ws.path();
        write(w, "app/a.txt", TEN);
        write(w, "app/del.txt", "x");
        for args in [
            &["init", "-q"][..],
            &["config", "user.email", "t@local"],
            &["config", "user.name", "T"],
            &["add", "."],
            &["commit", "-qm", "init"],
        ] {
            git_in(w, args).unwrap();
        }
        write(w, "app/a.txt", &TEN.replace("1\n", "um\n"));
        write(w, "app/new.txt", "sem commit\n");
        std::fs::remove_file(w.join("app/del.txt")).unwrap();
        let one = Isolated::enter(&w.join("app"), &id("repo")).unwrap();
        let copy = one.workspace();
        assert!(copy.ends_with("app"), "{}", copy.display());
        assert!(read(&copy, "a.txt").starts_with("um\n"));
        assert_eq!(read(&copy, "new.txt"), "sem commit\n");
        assert!(!copy.join("del.txt").exists());
        assert!(git_in(&copy, &["status"]).is_some());
        write(&copy, "new.txt", "mudou\n");
        let n = one.finish(None).unwrap();
        assert!(
            n.contains("1 arquivo(s)") && n.contains("app/new.txt"),
            "{n}"
        );
        assert_eq!(read(w, "app/new.txt"), "mudou\n");
        let left = String::from_utf8(git_in(w, &["worktree", "list"]).unwrap()).unwrap();
        assert_eq!(left.lines().count(), 1, "{left}");
    }

    /// A folder its own repository ignores (a scratch project under
    /// `target/`) is copied as a folder, not as a checkout without it.
    #[test]
    fn an_ignored_folder_of_a_repository_is_copied_itself() {
        let ws = tempfile::tempdir().unwrap();
        let w = ws.path();
        write(w, ".gitignore", "rascunho/\n");
        write(w, "rascunho/a.txt", "a\n");
        for args in [
            &["init", "-q"][..],
            &["config", "user.email", "t@local"],
            &["config", "user.name", "T"],
            &["add", "."],
            &["commit", "-qm", "init"],
        ] {
            git_in(w, args).unwrap();
        }
        let sub = w.join("rascunho");
        let one = Isolated::enter(&sub, &id("ignored")).unwrap();
        let copy = one.workspace();
        write(&copy, "a.txt", "b\n");
        assert!(one.finish(None).unwrap().contains("1 arquivo(s)"));
        assert_eq!(read(&sub, "a.txt"), "b\n");
    }

    #[test]
    fn an_interrupted_child_keeps_its_edits_and_a_clean_one_leaves_nothing() {
        let ws = tempfile::tempdir().unwrap();
        let w = ws.path();
        write(w, "a.txt", "a\n");
        let clean = Isolated::enter(w, &id("clean")).unwrap();
        let path = clean.workspace();
        assert!(clean.finish(None).is_none() && !path.exists());

        let one = Isolated::enter(w, &id("drop")).unwrap();
        let copy = one.workspace();
        write(&copy, "a.txt", "editado\n");
        drop(one);
        assert_eq!(read(&copy, "a.txt"), "editado\n");
        assert_eq!(read(w, "a.txt"), "a\n");
        std::fs::remove_dir_all(&copy).unwrap();
    }

    #[test]
    fn paths_of_the_task_point_at_the_copy_and_back() {
        let from = Path::new(if cfg!(windows) {
            "D:/MEU APP"
        } else {
            "/meu app"
        });
        let to = Path::new(if cfg!(windows) { r"C:\t\c1" } else { "/t/c1" });
        let text = if cfg!(windows) {
            r"Em `D:\MEU APP\server`, d:/meu app/x.go e cd '/d/MEU APP'; não D:\MEU APP2"
        } else {
            "Em `/meu app/server`; não /meu app2"
        };
        let got = swap_paths(text, from, to);
        if cfg!(windows) {
            assert_eq!(
                got,
                r"Em `C:\t\c1\server`, C:/t/c1/x.go e cd '/c/t/c1'; não D:\MEU APP2"
            );
        } else {
            assert_eq!(got, "Em `/t/c1/server`; não /meu app2");
        }
    }
}
