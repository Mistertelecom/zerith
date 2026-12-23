//! Install, update, roll back, disable and remove.
//!
//! Every mutation is a directory operation with a recorded previous state, so
//! rollback is a real answer and not a promise. Installing never executes
//! anything: it copies files, scans them, and writes a manifest row.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::scan::{scan, Skill, SkillError};

/// What a managed skill is doing right now. Disabled keeps the files: the
/// user asked it not to run, not to be deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Enabled,
    Disabled,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Enabled => "enabled",
            Status::Disabled => "disabled",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "enabled" => Some(Status::Enabled),
            "disabled" => Some(Status::Disabled),
            _ => None,
        }
    }
}

/// One installed skill, as recorded in the manifest.
fn is_zero(n: &u64) -> bool {
    *n == 0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Installed {
    pub name: String,
    pub description: String,
    pub license: String,
    /// Repository or directory the files came from, so provenance survives
    /// the installation.
    pub source: String,
    pub status: Status,
    /// Directory name inside the skills root.
    pub dir: String,
    pub installed_at: i64,
    /// Set by `update`, so a rollback knows what it is going back to.
    pub previous_dir: Option<String>,
    /// How many times this skill was loaded or auto-preloaded.
    #[serde(default)]
    pub use_count: u64,
    /// Epoch ms when this skill was last loaded or auto-preloaded.
    #[serde(default)]
    pub last_used_at: Option<i64>,
    /// The skills this one was written from (see `merge.rs`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub merged_from: Vec<String>,
    /// Requests it was loaded for that went well, and ones its own
    /// instructions got wrong, as the person's next message showed.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub worked: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub failed: u64,
    /// Why Zerith turned it off by itself; turning it on clears this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired: Option<String>,
    /// The skill that took this one's place; it stays on disk, disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_into: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub skills: Vec<Installed>,
}

#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("{0}")]
    Skill(#[from] SkillError),
    #[error("a skill named {0:?} is already installed")]
    NameConflict(String),
    #[error("no installed skill named {0:?}")]
    Missing(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, InstallError>;

/// Serializes manifest read-modify-write cycles inside this process, so two
/// concurrent installs never drop each other's row.
// ponytail: process-wide only; add a file lock if two processes ever mutate the same library.
static MANIFEST_LOCK: Mutex<()> = Mutex::new(());
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn manifest_lock() -> MutexGuard<'static, ()> {
    MANIFEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

type PathStamp = Option<(u64, Option<SystemTime>)>;
type EnabledEntry = (Vec<PathStamp>, Vec<Installed>);
type EnabledCache = Mutex<HashMap<(PathBuf, Vec<PathBuf>), EnabledEntry>>;

fn enabled_cache() -> &'static EnabledCache {
    static CACHE: OnceLock<EnabledCache> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn stat_stamp(path: &Path) -> PathStamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

fn library_stamp(root: &Path, extra: &[PathBuf]) -> Vec<PathStamp> {
    let mut stamps = Vec::with_capacity(1 + extra.len() * 2);
    stamps.push(stat_stamp(&root.join("manifest.json")));
    for dir in extra {
        stamps.push(stat_stamp(dir));
        stamps.push(stat_stamp(&dir.join("SKILL.md")));
    }
    stamps
}

fn invalidate_enabled_cache(root: &Path) {
    if let Ok(mut cache) = enabled_cache().lock() {
        cache.retain(|(k_root, _), _| k_root != root);
    }
}

/// The skills root, its manifest, and the copies kept for rollback.
#[derive(Clone)]
pub struct Library {
    root: PathBuf,
    extra: Vec<PathBuf>,
}

impl Library {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        std::fs::create_dir_all(&root)?;
        std::fs::create_dir_all(root.join(".backups"))?;
        Ok(Self {
            root,
            extra: Vec::new(),
        })
    }

    /// Adds the skill folders of the plugins enabled in `<plugins>/plugins.json`
    /// (what `zerith-plugins` writes), for a host that does not load the
    /// plugin library itself (plan runner, `zerith skills list`). Skills need
    /// the plugin enabled, not trusted: they run no code.
    // ponytail: reads two fields of plugins.json by hand to avoid a crate
    // cycle (zerith-plugins depends on zerith-skills); keep in sync with it.
    pub fn with_plugins(self, plugins_root: &Path) -> Self {
        let dirs = std::fs::read_to_string(plugins_root.join("plugins.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .map(|v| {
                v["plugins"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|p| p["status"] == "enabled")
                    .flat_map(|p| {
                        let dir = PathBuf::from(p["dir"].as_str().unwrap_or_default());
                        p["manifest"]["skills"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|s| s.as_str())
                            .map(|s| dir.join(s))
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        self.with_extra(dirs)
    }

    pub fn with_extra(mut self, dirs: impl IntoIterator<Item = PathBuf>) -> Self {
        self.extra = dirs.into_iter().collect();
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The plugin skill folders loaded next to the user's library.
    pub fn extra(&self) -> &[PathBuf] {
        &self.extra
    }

    pub fn manifest(&self) -> Result<Manifest> {
        let path = self.root.join("manifest.json");
        match std::fs::read(&path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Manifest::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Temp file + rename: a crash or a concurrent reader never sees half a
    /// manifest.
    pub(crate) fn save(&self, m: &Manifest) -> Result<()> {
        let path = self.root.join("manifest.json");
        let tmp = self.root.join(format!(
            "manifest.json.{}.{}.tmp",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&tmp, serde_json::to_vec_pretty(m)?)?;
        std::fs::rename(&tmp, &path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })?;
        invalidate_enabled_cache(&self.root);
        Ok(())
    }

    /// Copies `from` into the root under `name`, after scanning it. The scan
    /// is what lets the install print findings *before* the files land.
    pub fn install(&self, from: &Path, source: &str) -> Result<Installed> {
        self.install_with_status(from, source, Status::Enabled)
    }

    /// [`Library::install`] with the initial status written in the same save,
    /// so a skill meant to start disabled is never visible as enabled.
    pub fn install_with_status(
        &self,
        from: &Path,
        source: &str,
        status: Status,
    ) -> Result<Installed> {
        let skill = scan(from)?;
        let name = skill.frontmatter.name.clone();
        validate_dir_name(&name)?;
        let _g = manifest_lock();
        let mut m = self.manifest()?;
        if m.skills.iter().any(|s| s.name == name) {
            return Err(InstallError::NameConflict(name));
        }
        let target = self.root.join(&name);
        if target.exists() {
            // A directory without a manifest row is still a name conflict:
            // overwriting it would destroy something nobody recorded.
            return Err(InstallError::NameConflict(name));
        }
        copy_dir(from, &target)?;
        let row = Installed {
            name: name.clone(),
            description: skill.frontmatter.description.clone(),
            license: skill.frontmatter.license.clone().unwrap_or_default(),
            source: source.to_string(),
            status,
            dir: name,
            installed_at: crate::catalog::now_ms(),
            previous_dir: None,
            use_count: 0,
            last_used_at: None,
            worked: 0,
            failed: 0,
            retired: None,
            merged_from: Vec::new(),
            merged_into: None,
        };
        m.skills.push(row.clone());
        self.save(&m)?;
        Ok(row)
    }

    /// Moves the current files aside and copies the new ones in. Returns the
    /// scan of the new version, so the caller can show the diff before the
    /// user accepts it (the copy is what makes that possible).
    pub fn update(&self, name: &str, from: &Path) -> Result<Skill> {
        let _g = manifest_lock();
        let mut m = self.manifest()?;
        let idx = m
            .skills
            .iter()
            .position(|s| s.name == name)
            .ok_or_else(|| InstallError::Missing(name.to_string()))?;
        let fresh = scan(from)?;
        if fresh.frontmatter.name != name {
            return Err(InstallError::NameConflict(format!(
                "{} declares {}",
                name, fresh.frontmatter.name
            )));
        }
        let backup = format!("{name}-{}", crate::catalog::now_ms());
        let backup_dir = self.root.join(".backups").join(&backup);
        let current = self.root.join(&m.skills[idx].dir);
        if current.exists() {
            copy_dir(&current, &backup_dir)?;
        }
        std::fs::remove_dir_all(&current).ok();
        copy_dir(from, &current)?;
        // The index and the Skills screen read the manifest, not the copied
        // file: refreshing the header here is what makes a changed trigger
        // text take effect without remove/reinstall.
        m.skills[idx].description = fresh.frontmatter.description.clone();
        m.skills[idx].license = fresh.frontmatter.license.clone().unwrap_or_default();
        m.skills[idx].previous_dir = Some(backup);
        m.skills[idx].installed_at = crate::catalog::now_ms();
        self.save(&m)?;
        Ok(fresh)
    }

    /// Puts the previous copy back. Without a stored copy the call fails
    /// loudly rather than reporting a rollback that did not happen.
    pub fn rollback(&self, name: &str) -> Result<()> {
        let _g = manifest_lock();
        let mut m = self.manifest()?;
        let idx = m
            .skills
            .iter()
            .position(|s| s.name == name)
            .ok_or_else(|| InstallError::Missing(name.to_string()))?;
        let backup = m.skills[idx]
            .previous_dir
            .clone()
            .ok_or_else(|| InstallError::Missing(format!("{name} has no previous version")))?;
        let backup_dir = self.root.join(".backups").join(&backup);
        if !backup_dir.exists() {
            return Err(InstallError::Missing(format!(
                "the stored copy for {name} is gone"
            )));
        }
        let current = self.root.join(&m.skills[idx].dir);
        std::fs::remove_dir_all(&current).ok();
        copy_dir(&backup_dir, &current)?;
        m.skills[idx].previous_dir = None;
        self.save(&m)?;
        Ok(())
    }

    pub fn record_use(&self, name: &str) -> Result<()> {
        let _g = manifest_lock();
        let mut m = self.manifest()?;
        if let Some(row) = m.skills.iter_mut().find(|s| s.name == name) {
            row.use_count = row.use_count.saturating_add(1);
            row.last_used_at = Some(crate::catalog::now_ms());
            self.save(&m)?;
        }
        Ok(())
    }

    pub fn set_status(&self, name: &str, status: Status) -> Result<()> {
        let _g = manifest_lock();
        let mut m = self.manifest()?;
        let row = m
            .skills
            .iter_mut()
            .find(|s| s.name == name)
            .ok_or_else(|| InstallError::Missing(name.to_string()))?;
        row.status = status;
        if status == Status::Enabled {
            // On again, it answers for itself; and the ones it was written
            // from give it their place.
            row.merged_into = None;
            if row.retired.take().is_some() {
                row.failed = 0;
            }
            let from = row.merged_from.clone();
            let in_use = |s: &&mut Installed| s.status == Status::Enabled && from.contains(&s.name);
            for s in m.skills.iter_mut().filter(in_use) {
                s.status = Status::Disabled;
                s.merged_into = Some(name.to_string());
            }
        }
        self.save(&m)
    }

    /// A request `name` was loaded for went well, or its instructions were
    /// wrong. Gives back the row as it is now.
    pub fn record_outcome(&self, name: &str, worked: bool) -> Result<Option<Installed>> {
        let _g = manifest_lock();
        let mut m = self.manifest()?;
        let Some(row) = m.skills.iter_mut().find(|s| s.name == name) else {
            return Ok(None);
        };
        let n = if worked {
            &mut row.worked
        } else {
            &mut row.failed
        };
        *n = n.saturating_add(1);
        let now = row.clone();
        self.save(&m)?;
        Ok(Some(now))
    }

    /// Turns a skill off because it does not help; it stays on disk.
    pub fn retire(&self, name: &str, why: &str) -> Result<()> {
        let _g = manifest_lock();
        let mut m = self.manifest()?;
        let row = m
            .skills
            .iter_mut()
            .find(|s| s.name == name)
            .ok_or_else(|| InstallError::Missing(name.to_string()))?;
        row.status = Status::Disabled;
        row.retired = Some(why.to_string());
        self.save(&m)
    }

    /// Notes on `name` the skills it was written from; they stay as they are
    /// until it is enabled.
    pub(crate) fn record_merge(&self, name: &str, from: &[String], uses: u64) -> Result<()> {
        let _g = manifest_lock();
        let mut m = self.manifest()?;
        let row = m
            .skills
            .iter_mut()
            .find(|s| s.name == name)
            .ok_or_else(|| InstallError::Missing(name.to_string()))?;
        row.merged_from = from.to_vec();
        row.use_count = uses;
        self.save(&m)
    }

    /// Offers a folder of ready-made skills (the ones that ship with the app)
    /// to this library, **disabled**, once.
    ///
    /// - A skill already in the library is left alone: yours wins.
    /// - A skill you removed stays removed: its name is recorded in
    ///   `bundled-seen.json`, so the next start does not bring it back.
    /// - Nothing is enabled and nothing runs. They show up in the Skills screen
    ///   ready to be reviewed and switched on.
    ///
    /// Returns the names added. A skill that fails to install is skipped and
    /// reported in the second value; one bad folder must not stop the rest.
    pub fn seed_disabled(&self, bundle: &Path) -> Result<(Vec<String>, Vec<String>)> {
        let seen_path = self.root.join("bundled-seen.json");
        let mut seen: Vec<String> = std::fs::read(&seen_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let mut added = Vec::new();
        let mut failed = Vec::new();
        let Ok(entries) = std::fs::read_dir(bundle) else {
            return Ok((added, failed));
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.join("SKILL.md").is_file())
            .collect();
        dirs.sort();
        for dir in dirs {
            let folder = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if seen.contains(&folder) {
                continue;
            }
            match self.install_with_status(&dir, &format!("bundled:{folder}"), Status::Disabled) {
                Ok(row) => {
                    added.push(row.name);
                    seen.push(folder);
                }
                // Already there (the user installed it first): count it as seen.
                Err(InstallError::NameConflict(_)) => seen.push(folder),
                Err(e) => failed.push(format!("{folder}: {e}")),
            }
        }
        std::fs::write(&seen_path, serde_json::to_vec_pretty(&seen)?)?;
        Ok((added, failed))
    }

    /// Removes the files and the row. The backup copies are left alone: a
    /// removal the user regrets is still recoverable from disk. The skills
    /// joined into it come back.
    pub fn remove(&self, name: &str) -> Result<()> {
        self.remove_row(name, true)
    }

    pub(crate) fn remove_row(&self, name: &str, restore: bool) -> Result<()> {
        let _g = manifest_lock();
        let mut m = self.manifest()?;
        let idx = m
            .skills
            .iter()
            .position(|s| s.name == name)
            .ok_or_else(|| InstallError::Missing(name.to_string()))?;
        let dir = self.root.join(&m.skills[idx].dir);
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
        }
        m.skills.remove(idx);
        if restore {
            for s in &mut m.skills {
                if s.merged_into.as_deref() == Some(name) {
                    s.merged_into = None;
                    s.status = Status::Enabled;
                }
            }
        }
        self.save(&m)
    }

    /// Installed skills that the model is allowed to see. Disabled skills stay
    /// on disk but are absent from this list, which is the whole meaning of
    /// disabling one.
    pub fn enabled(&self) -> Result<Vec<Installed>> {
        let key = (self.root.clone(), self.extra.clone());
        let stamp = library_stamp(&self.root, &self.extra);
        if let Ok(cache) = enabled_cache().lock() {
            if let Some((cached_stamp, cached_list)) = cache.get(&key) {
                if *cached_stamp == stamp {
                    return Ok(cached_list.clone());
                }
            }
        }
        let m = self.manifest()?;
        let mut seen: HashSet<String> = m.skills.iter().map(|s| s.name.clone()).collect();
        let mut out: Vec<Installed> = m
            .skills
            .into_iter()
            .filter(|s| s.status == Status::Enabled)
            .collect();
        for dir in &self.extra {
            let Ok(sk) = scan(dir) else {
                continue;
            };
            if !seen.insert(sk.frontmatter.name.clone()) {
                continue;
            }
            out.push(Installed {
                name: sk.frontmatter.name,
                description: sk.frontmatter.description,
                license: sk.frontmatter.license.unwrap_or_default(),
                source: format!("plugin:{}", dir.display()),
                status: Status::Enabled,
                dir: dir.to_string_lossy().into_owned(),
                installed_at: 0,
                previous_dir: None,
                use_count: 0,
                last_used_at: None,
                worked: 0,
                failed: 0,
                retired: None,
                merged_from: Vec::new(),
                merged_into: None,
            });
        }
        if let Ok(mut cache) = enabled_cache().lock() {
            cache.insert(key, (stamp, out.clone()));
        }
        Ok(out)
    }

    /// The metadata catalog: name and description only. Loading every body
    /// into a prompt is what the spec forbids; this is the cheap half.
    pub fn catalog(&self) -> Result<Vec<(String, String)>> {
        Ok(self
            .enabled()?
            .into_iter()
            .map(|s| (s.name, s.description))
            .collect())
    }

    /// Reads one skill body on demand, which is the other half.
    pub fn load_body(&self, name: &str) -> Result<String> {
        let m = self.manifest()?;
        if let Some(row) = m.skills.iter().find(|s| s.name == name) {
            return Ok(std::fs::read_to_string(
                self.root.join(&row.dir).join("SKILL.md"),
            )?);
        }
        for dir in &self.extra {
            if let Ok(sk) = scan(dir) {
                if sk.frontmatter.name == name {
                    return Ok(std::fs::read_to_string(dir.join("SKILL.md"))?);
                }
            }
        }
        Err(InstallError::Missing(name.to_string()))
    }

    /// Folder of an enabled skill (user library or plugin): where its
    /// `scripts/` and `references/` live. Bodies cite them relative to it.
    pub fn skill_dir(&self, name: &str) -> Option<PathBuf> {
        let m = self.manifest().ok()?;
        if let Some(row) = m.skills.iter().find(|s| s.name == name) {
            return Some(self.root.join(&row.dir));
        }
        self.extra
            .iter()
            .find(|d| scan(d).is_ok_and(|sk| sk.frontmatter.name == name))
            .cloned()
    }

    /// Parsed header of one installed skill, read from disk on each call.
    pub fn frontmatter(&self, name: &str) -> Result<crate::Frontmatter> {
        let text = self.load_body(name)?;
        Ok(crate::parse(&text).map_err(SkillError::from)?.0)
    }

    /// The instruction body (frontmatter stripped) of an *enabled* skill, for
    /// progressive disclosure: the catalog carries descriptions, this carries
    /// the rest only when asked. `None` when missing, disabled or unreadable.
    /// An old name gives the skill it was joined into.
    pub fn skill_body(&self, name: &str) -> Option<String> {
        let name = &self.resolve(name);
        if !self.enabled().ok()?.iter().any(|s| s.name == *name) {
            return None;
        }
        let text = self.load_body(name).ok()?;
        Some(crate::parse(&text).ok()?.1.trim_start().to_string())
    }

    /// The tools an installed skill declares in `allowed-tools`, for the
    /// runtime to enforce. `Ok(None)` when the skill declares none.
    pub fn allowed_tools(&self, name: &str) -> Result<Option<Vec<String>>> {
        Ok(self.frontmatter(name)?.allowed_tools_list())
    }
}

/// A directory name is the skill name; anything that could escape the root is
/// rejected instead of sanitized, because cleaning it would install a skill
/// under a name its author did not choose.
pub fn validate_dir_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.starts_with('-')
        || name.ends_with('-')
        || name.contains("--")
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || !name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Err(InstallError::NameConflict(format!(
            "{name:?} is not a valid skill directory name"
        )));
    }
    Ok(())
}

/// Recursive copy that follows no symlink and caps depth. A skill is a small
/// directory; one that is not gets refused rather than walked forever.
pub(crate) fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    copy_at(from, to, 0)
}

fn copy_at(from: &Path, to: &Path, depth: usize) -> Result<()> {
    if depth > 6 {
        return Err(InstallError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "skill directory is nested too deeply",
        )));
    }
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let target = to.join(entry.file_name());
        if ty.is_symlink() {
            // Copying the link would let a skill point outside its own
            // directory after installation. Record nothing, copy nothing.
            continue;
        }
        if ty.is_dir() {
            copy_at(&entry.path(), &target, depth + 1)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> PathBuf {
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    /// A fresh, empty directory per call: `scratch()` is shared by every test.
    fn unique(tag: &str) -> PathBuf {
        let p = scratch().join(format!("{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn write_skill(dir: &Path, name: &str, body: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: teste\nlicense: MIT\n---\n\n{body}\n"),
        )
        .unwrap();
    }

    #[test]
    fn installing_copies_and_records_provenance() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let src = tmp.path().join("src");
        write_skill(&src, "demo", "corpo");
        let lib = Library::open(tmp.path().join("skills")).unwrap();
        let row = lib.install(&src, "github:a/b").unwrap();
        assert_eq!(row.status, Status::Enabled);
        assert!(lib.root().join("demo/SKILL.md").exists());
        assert_eq!(lib.catalog().unwrap().len(), 1);
    }

    #[test]
    fn disabled_install_is_written_once_and_concurrent_installs_keep_all_rows() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let lib = Library::open(tmp.path().join("skills")).unwrap();
        let src = tmp.path().join("src-off");
        write_skill(&src, "off", "corpo");
        let row = lib
            .install_with_status(&src, "x", Status::Disabled)
            .unwrap();
        assert_eq!(row.status, Status::Disabled);
        assert!(lib.catalog().unwrap().is_empty());

        let handles: Vec<_> = (0..8)
            .map(|i| {
                let lib = lib.clone();
                let src = tmp.path().join(format!("src{i}"));
                write_skill(&src, &format!("s{i}"), "corpo");
                std::thread::spawn(move || lib.install(&src, "x").unwrap())
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(lib.manifest().unwrap().skills.len(), 9);
    }

    #[test]
    fn a_second_install_with_the_same_name_is_refused() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let src = tmp.path().join("src");
        write_skill(&src, "demo", "corpo");
        let lib = Library::open(tmp.path().join("skills")).unwrap();
        lib.install(&src, "a").unwrap();
        assert!(matches!(
            lib.install(&src, "b"),
            Err(InstallError::NameConflict(_))
        ));
    }

    /// Diagnostic: seeds the real `bundled-skills` folder into a scratch root.
    #[test]
    #[ignore]
    fn seeds_the_shipped_bundle() {
        let bundle = std::env::var_os("SEED_FROM")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../bundled-skills")
            });
        let lib = Library::open(
            std::env::var_os("SEED_TO")
                .map(PathBuf::from)
                .unwrap_or_else(|| unique("real-seed")),
        )
        .unwrap();
        let r = lib.seed_disabled(&bundle);
        eprintln!("{r:?}");
        r.unwrap();
    }

    #[test]
    fn update_refreshes_the_manifest_header() {
        let root = unique("update-root");
        let src = unique("update-src");
        write_skill(&src, "demo", "body a");
        let lib = Library::open(root.join("lib")).unwrap();
        lib.install(&src, "t").unwrap();
        std::fs::write(
            src.join("SKILL.md"),
            "---\nname: demo\ndescription: novo gatilho\nlicense: MIT\n---\n\nbody b\n",
        )
        .unwrap();
        let fresh = lib.update("demo", &src).unwrap();
        assert_eq!(fresh.frontmatter.description, "novo gatilho");
        let row = lib
            .manifest()
            .unwrap()
            .skills
            .into_iter()
            .find(|s| s.name == "demo")
            .unwrap();
        assert_eq!(row.description, "novo gatilho");
        assert_eq!(row.license, "MIT");
    }

    #[test]
    fn bundled_skills_arrive_disabled_once_and_stay_removed() {
        let root = unique("seed-root");
        let bundle = unique("seed-bundle");
        write_skill(&bundle.join("alpha"), "alpha", "body a");
        write_skill(&bundle.join("beta"), "beta", "body b");
        let lib = Library::open(root.join("lib")).unwrap();

        let (added, failed) = lib.seed_disabled(&bundle).unwrap();
        assert_eq!(added, vec!["alpha", "beta"]);
        assert!(failed.is_empty());
        // Present, but off: nothing is offered to the model until reviewed.
        assert!(lib.enabled().unwrap().is_empty());
        assert_eq!(lib.manifest().unwrap().skills.len(), 2);

        // A skill the user removed is not brought back by the next start.
        lib.remove("alpha").unwrap();
        let (again, _) = lib.seed_disabled(&bundle).unwrap();
        assert!(again.is_empty(), "{again:?}");
        assert!(!lib
            .manifest()
            .unwrap()
            .skills
            .iter()
            .any(|s| s.name == "alpha"));
    }

    #[test]
    fn a_skill_the_user_already_has_is_not_overwritten_by_the_bundle() {
        let root = unique("keep-root");
        let bundle = unique("keep-bundle");
        write_skill(&bundle.join("alpha"), "alpha", "bundled body");
        let lib = Library::open(root.join("lib")).unwrap();
        let src = unique("keep-src");
        write_skill(&src.join("alpha"), "alpha", "my own body");
        lib.install(&src.join("alpha"), "mine").unwrap();
        let (added, _) = lib.seed_disabled(&bundle).unwrap();
        assert!(added.is_empty());
        assert!(lib.load_body("alpha").unwrap().contains("my own body"));
    }

    #[test]
    fn disable_hides_the_skill_without_deleting_it() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let src = tmp.path().join("src");
        write_skill(&src, "demo", "corpo");
        let lib = Library::open(tmp.path().join("skills")).unwrap();
        lib.install(&src, "a").unwrap();
        lib.set_status("demo", Status::Disabled).unwrap();
        assert!(lib.enabled().unwrap().is_empty());
        assert!(lib.root().join("demo/SKILL.md").exists());
        assert_eq!(lib.catalog().unwrap().len(), 0);
    }

    #[test]
    fn update_keeps_a_copy_and_rollback_restores_it() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let src = tmp.path().join("src");
        write_skill(&src, "demo", "versao um");
        let lib = Library::open(tmp.path().join("skills")).unwrap();
        lib.install(&src, "a").unwrap();
        write_skill(&src, "demo", "versao dois");
        lib.update("demo", &src).unwrap();
        let body = lib.load_body("demo").unwrap();
        assert!(body.contains("versao dois"));
        lib.rollback("demo").unwrap();
        assert!(lib.load_body("demo").unwrap().contains("versao um"));
    }

    #[test]
    fn body_and_allowed_tools_load_on_demand() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let src = tmp.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("SKILL.md"),
            "---\nname: demo\ndescription: d\nallowed-tools: Read Bash(git:*)\n---\n\n# Corpo\n",
        )
        .unwrap();
        let lib = Library::open(tmp.path().join("skills")).unwrap();
        lib.install(&src, "a").unwrap();
        assert_eq!(lib.skill_body("demo").as_deref(), Some("# Corpo\n"));
        assert_eq!(
            lib.allowed_tools("demo").unwrap(),
            Some(vec!["Read".to_string(), "Bash(git:*)".to_string()])
        );
        assert_eq!(lib.skill_body("nope"), None);
        lib.set_status("demo", Status::Disabled).unwrap();
        assert_eq!(lib.skill_body("demo"), None);
    }

    #[test]
    fn removing_leaves_no_row_and_no_directory() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let src = tmp.path().join("src");
        write_skill(&src, "demo", "corpo");
        let lib = Library::open(tmp.path().join("skills")).unwrap();
        lib.install(&src, "a").unwrap();
        lib.remove("demo").unwrap();
        assert!(lib.manifest().unwrap().skills.is_empty());
        assert!(!lib.root().join("demo").exists());
    }

    #[test]
    fn a_name_that_could_escape_the_root_is_rejected() {
        assert!(validate_dir_name("../evil").is_err());
        assert!(validate_dir_name("Demo").is_err());
        assert!(validate_dir_name("ok-name-1").is_ok());
    }

    #[test]
    fn with_plugins_reads_the_skills_of_enabled_plugins_only() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let plugins = tmp.path().join("plugins");
        let on = plugins.join("installed").join("on");
        let off = plugins.join("installed").join("off");
        write_skill(&on.join("skills").join("a"), "skill-on", "corpo on");
        write_skill(&off.join("skills").join("b"), "skill-off", "corpo off");
        let row = |dir: &Path, status: &str, skill: &str| {
            serde_json::json!({"manifest": {"name": "p", "skills": [skill]},
                               "status": status, "dir": dir, "trusted": false})
        };
        std::fs::write(
            plugins.join("plugins.json"),
            serde_json::json!({"plugins": [row(&on, "enabled", "skills/a"), row(&off, "disabled", "skills/b")]})
                .to_string(),
        )
        .unwrap();
        let lib = Library::open(tmp.path().join("skills"))
            .unwrap()
            .with_plugins(&plugins);
        let names: Vec<String> = lib.enabled().unwrap().into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["skill-on"]);
        assert_eq!(lib.skill_dir("skill-on"), Some(on.join("skills").join("a")));
        // No index at all: no extra skills, no error.
        let bare = Library::open(tmp.path().join("skills"))
            .unwrap()
            .with_plugins(&tmp.path().join("nada"));
        assert!(bare.enabled().unwrap().is_empty());
    }

    #[test]
    fn extra_dirs_load_after_user_manifest_with_user_precedence() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let user_src = tmp.path().join("user-demo");
        write_skill(&user_src, "demo", "corpo do usuario");
        let plugin_override = tmp.path().join("plugin-demo");
        write_skill(&plugin_override, "demo", "corpo do plugin");
        let plugin_only = tmp.path().join("plugin-extra");
        std::fs::create_dir_all(&plugin_only).unwrap();
        std::fs::write(
            plugin_only.join("SKILL.md"),
            "---\nname: extra-skill\ndescription: do plugin\nallowed-tools: Read\n---\n\n# Extra\n",
        )
        .unwrap();

        let lib = Library::open(tmp.path().join("skills"))
            .unwrap()
            .with_extra(vec![plugin_override, plugin_only]);

        // Extra skill is visible before any user skill is installed.
        let enabled = lib.enabled().unwrap();
        assert_eq!(enabled.len(), 2);
        let extra_row = enabled.iter().find(|s| s.name == "extra-skill").unwrap();
        assert!(extra_row.source.starts_with("plugin:"));
        assert_eq!(lib.skill_body("extra-skill").as_deref(), Some("# Extra\n"));
        assert_eq!(
            lib.allowed_tools("extra-skill").unwrap(),
            Some(vec!["Read".to_string()])
        );

        // Installing a user skill with the same name takes precedence over the plugin.
        lib.install(&user_src, "user").unwrap();
        assert_eq!(
            lib.skill_body("demo").as_deref(),
            Some("corpo do usuario\n")
        );

        // Even when disabled by the user, the plugin skill of the same name stays hidden.
        lib.set_status("demo", Status::Disabled).unwrap();
        assert_eq!(lib.skill_body("demo"), None);
        let names: Vec<String> = lib.enabled().unwrap().into_iter().map(|s| s.name).collect();
        assert_eq!(names, vec!["extra-skill".to_string()]);
    }

    #[test]
    fn record_use_increments_counter_and_timestamp() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let src = tmp.path().join("src");
        write_skill(&src, "demo", "ok");
        let lib = Library::open(tmp.path().join("skills")).unwrap();
        lib.install(&src, "ai-created:s1").unwrap();
        lib.record_use("demo").unwrap();
        lib.record_use("demo").unwrap();
        let row = lib
            .manifest()
            .unwrap()
            .skills
            .into_iter()
            .find(|s| s.name == "demo")
            .unwrap();
        assert_eq!(row.use_count, 2);
        assert!(row.last_used_at.is_some());
    }
}
