//! `remote_project`: a project that lives on a server, worked on in a local
//! copy.
//!
//! Reading a project through a terminal took hundreds of steps of `sed -n`.
//! `pull` brings its files in one compressed stream (then only what changed),
//! the local tools do the work, and `push` sends back only the edited files.
//! The server needs `sh`, `tar`, `gzip`, `xargs`, `stat` and `sha256sum`.
//!
//! The state file keeps the hash each file had at the last sync, so a change
//! on either side is told apart and neither is ever overwritten blindly.

use super::path::ssh_target;
use super::ssh_native::{exec_stream, SshTarget};
use super::*;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::Read;
use std::path::PathBuf;
use zerith_providers::sha256_hex;

const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;
/// A project, not a disk: past these the path is too broad.
const MAX_FILES: usize = 20_000;
const MAX_TOTAL_BYTES: u64 = 400 * 1024 * 1024;
const MAX_DIFFS: usize = 5;

/// Never part of a project's source.
const NEVER: &[&str] = &[".git", "node_modules", "__pycache__", ".venv", "venv"];
/// Build output, left out when there is no git to say what is ignored.
const OUTPUTS: &[&str] = &[
    "target", "dist", "build", "out", ".next", ".cache", "coverage", "logs",
];

/// `$1` the project. NUL-separated names go to a file, then one line per
/// file: `<raw mode in hex> <bytes> <name>`.
const LIST: &str = r#"cd -- "$1" || exit 3
L=$(mktemp) || exit 5
trap 'rm -f "$L"' EXIT
if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  echo git; git ls-files -co --exclude-standard -z | sort -zu > "$L"
else
  echo find; find . \( PRUNE \) -prune -o -type f -print0 > "$L"
fi
[ -s "$L" ] || exit 0
xargs -0 stat -c '%f %s %n' < "$L" 2>/dev/null
exit 0"#;
const HASH: &str = r#"cd -- "$1" || exit 3
xargs -0 sha256sum -- 2>/dev/null
exit 0"#;
const PACK: &str = r#"cd -- "$1" || exit 3
tar --no-recursion --null -T - -cf - | gzip -1"#;

/// Shared by `push` and `undo`: `put <source> <file>` replaces the content in
/// one rename, keeping owner and mode; a file of another owner is written in
/// place, as only its content is ours to change.
const PUT: &str = r#"umask 022
put() {
  d=$(dirname -- "$2"); mkdir -p -- "$d" || return 1
  t="$d/.zerith-$STAMP.tmp"
  if [ -e "$2" ]; then
    cp -p -- "$2" "$t" || return 1
    if [ "$(stat -c %u:%g -- "$2")" = "$(stat -c %u:%g -- "$t")" ]; then
      cat < "$1" > "$t" && mv -f -- "$t" "$2"
    else
      rm -f -- "$t"; cat < "$1" > "$2"
    fi
  else
    cat < "$1" > "$t" && chmod "$3" "$t" && { chown --reference="$d" "$t" 2>/dev/null; mv -f -- "$t" "$2"; }
  fi || { rm -f -- "$t"; return 1; }
}
sum() { s=$(sha256sum < "$1") && echo "${s%% *}"; }
"#;

/// `$1` project, `$2` stamp, `$3` name of the undo folder. The archive on
/// stdin has `list` (`<hash expected on the server or -> <new hash> <mode>
/// <name>`) and `f/<name>`. Everything is checked before the first swap.
const PUSH: &str = r#"cd -- "$1" || exit 3
STAMP=$2; D="$HOME/.zerith-undo/$3/$2"
(umask 077; mkdir -p "$D/new" "$D/old") || exit 5
tar -xzf - -C "$D/new" || exit 5
L="$D/new/list"; bad=0
while read -r want new mode f; do
  if [ -L "$f" ]; then have=link; elif [ -e "$f" ]; then have=$(sum "$f"); else have=-; fi
  [ "$have" = "$want" ] || { echo "conflict $f"; bad=1; }
  [ "$(sum "$D/new/f/$f")" = "$new" ] || { echo "corrupt $f"; bad=1; }
done < "$L"
[ $bad = 0 ] || { rm -rf -- "$D"; exit 4; }
while read -r want new mode f; do
  [ "$want" = - ] && continue
  mkdir -p -- "$D/old/$(dirname -- "$f")" && cp -p -- "$f" "$D/old/$f" || exit 5
done < "$L"
cp -- "$L" "$D/list" || exit 5
while read -r want new mode f; do
  put "$D/new/f/$f" "$f" "$mode" && [ "$(sum "$f")" = "$new" ] || { echo "failed $f"; exit 6; }
  echo "ok $f"
done < "$L"
rm -rf -- "$D/new""#;

/// `$1` project, `$2` stamp, `$3` undo folder. The newest push not undone yet;
/// a file that changed since is left alone.
const UNDO: &str = r#"cd -- "$1" || exit 3
STAMP=$2; D=
for c in "$HOME/.zerith-undo/$3"/*; do [ -f "$c/list" ] && D=$c; done
[ -n "$D" ] || exit 7
while read -r want new mode f; do
  if [ -e "$f" ]; then have=$(sum "$f"); else have=-; fi
  if [ "$have" = "$want" ]; then echo "ok $want $f"
  elif [ "$have" != "$new" ]; then echo "changed - $f"
  elif [ "$want" = - ]; then rm -f -- "$f" && echo "ok - $f"
  else put "$D/old/$f" "$f" "$mode" && echo "ok $want $f" || echo "failed - $f"; fi
done < "$D/list"
mv -- "$D/list" "$D/list.undone""#;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
struct Synced {
    sha: String,
    mode: u32,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    device: String,
    remote: String,
    files: BTreeMap<String, Synced>,
}

struct Listed {
    size: u64,
    mode: u32,
}

/// Where one project lives on both sides.
struct Project {
    target: SshTarget,
    name: String,
    remote: String,
    slug: String,
    local: PathBuf,
    state_path: PathBuf,
    state: State,
}

/// Why a file stays out, or `None` when it is synced.
fn left_out(rel: &str, by_git: bool) -> Option<&'static str> {
    let lower = rel.to_ascii_lowercase();
    let parts: Vec<&str> = lower.split('/').collect();
    let name = parts.last().copied().unwrap_or("");
    let dirs = &parts[..parts.len() - 1];
    if dirs.iter().any(|d| NEVER.contains(d))
        || (!by_git && dirs.iter().any(|d| OUTPUTS.contains(d)))
    {
        return Some("dependências e saídas de build");
    }
    let example = [".example", ".sample", ".template", ".dist"]
        .iter()
        .any(|e| name.ends_with(e));
    if !example && zerith_security::holds_credentials(Path::new(rel)) {
        return Some("credenciais");
    }
    if [
        ".db", ".db-wal", ".db-shm", ".sqlite", ".sqlite3", ".mdb", ".dump",
    ]
    .iter()
    .any(|e| name.ends_with(e))
    {
        return Some("bancos de dados");
    }
    // They configure the agent itself: a server does not get to.
    if parts[0] == ".zerith" || lower == ".mcp.json" {
        return Some("configuração do agente");
    }
    None
}

/// A name this computer can hold, and that stays inside the folder.
fn safe_rel(rel: &str) -> bool {
    !rel.is_empty()
        && rel.split('/').all(|c| {
            let stem = c.split('.').next().unwrap_or("").to_ascii_uppercase();
            !c.is_empty()
                && c != "."
                && c != ".."
                && !c.starts_with(' ')
                && !c.ends_with([' ', '.'])
                && !c
                    .chars()
                    .any(|x| x.is_control() || "\\:*?\"<>|".contains(x))
                && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                && !(stem.len() == 4
                    && (stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem.ends_with(|d: char| d.is_ascii_digit()))
        })
}

fn slug(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    s.trim_matches(['-', '.']).to_string()
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn human(n: u64) -> String {
    match n {
        0..=1023 => format!("{n} B"),
        1024..=1_048_575 => format!("{} KB", n / 1024),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0).replace('.', ","),
    }
}

impl Project {
    fn open(target: SshTarget, name: &str, remote: &str, root: &Path) -> Result<Self> {
        let remote = remote.trim().trim_end_matches('/').to_string();
        let depth = remote.split('/').filter(|c| !c.is_empty()).count();
        if !remote.starts_with('/') || remote.contains("/../") || remote.ends_with("/..") {
            return Err(ToolError::BadArguments(
                "`path` é o caminho absoluto do projeto no servidor (ex.: /opt/meu-app)".into(),
            ));
        }
        let system = ["/etc", "/usr", "/var", "/home", "/root", "/opt", "/srv"];
        if depth == 0 || system.contains(&remote.as_str()) {
            return Err(ToolError::BadArguments(format!(
                "`{remote}/` é amplo demais: informe a pasta do projeto (ex.: /opt/meu-app)"
            )));
        }
        let (device, slug) = (slug(name), slug(&remote));
        let state_path = root
            .join(".state")
            .join(&device)
            .join(format!("{slug}.json"));
        let state = std::fs::read(&state_path)
            .ok()
            .and_then(|b| serde_json::from_slice::<State>(&b).ok())
            .unwrap_or_default();
        Ok(Self {
            local: root.join(&device).join(&slug),
            target,
            name: name.to_string(),
            remote,
            slug,
            state_path,
            state,
        })
    }

    fn save(&mut self) -> Result<()> {
        self.state.device = self.name.clone();
        self.state.remote = self.remote.clone();
        let bytes =
            serde_json::to_vec(&self.state).map_err(|e| ToolError::Failed(e.to_string()))?;
        write_file(&self.state_path, &bytes)
    }

    /// Runs `script` with `sh` on the server.
    fn run(
        &self,
        script: &str,
        extra: &[&str],
        stdin: Vec<u8>,
        exec: &Exec<'_>,
    ) -> Result<(Vec<u8>, u32)> {
        exec.check()?;
        let mut cmd = format!(
            "sh -c {} zerith {}",
            sh_quote(script),
            sh_quote(&self.remote)
        );
        for a in extra {
            cmd.push(' ');
            cmd.push_str(&sh_quote(a));
        }
        let left = exec
            .deadline
            .saturating_duration_since(std::time::Instant::now());
        let out = exec_stream(
            &self.target,
            &cmd,
            stdin,
            MAX_TOTAL_BYTES as usize,
            left,
            exec.cancel,
        )
        .map_err(|e| ToolError::Failed(format!("{}: {e}", self.name)))?;
        match out.exit {
            Some(3) => Err(ToolError::Failed(format!(
                "`{}` não existe em {} ou não pode ser aberto",
                self.remote, self.name
            ))),
            Some(code @ (0 | 4 | 6 | 7)) => Ok((out.stdout, code)),
            code => Err(ToolError::Failed(format!(
                "{} respondeu {}: {}",
                self.name,
                code.map_or("sem código de saída".into(), |c| format!("exit {c}")),
                zerith_security::redact_exact(out.stderr.trim())
            ))),
        }
    }

    /// The files of the project on the server, and what was left out.
    fn list(&self, exec: &Exec<'_>) -> Result<(BTreeMap<String, Listed>, Skipped)> {
        let prune = NEVER
            .iter()
            .chain(OUTPUTS)
            .map(|d| format!("-name {d}"))
            .collect::<Vec<_>>()
            .join(" -o ");
        let (out, _) = self.run(&LIST.replace("PRUNE", &prune), &[], Vec::new(), exec)?;
        let text = String::from_utf8_lossy(&out);
        let mut lines = text.lines();
        let by_git = lines.next() == Some("git");
        let (mut files, mut skipped) = (BTreeMap::new(), Skipped::default());
        let (mut total, mut lower) = (0u64, HashSet::new());
        for line in lines {
            let mut f = line.splitn(3, ' ');
            let (Some(raw), Some(size), Some(name)) = (f.next(), f.next(), f.next()) else {
                continue;
            };
            let (Ok(raw), Ok(size)) = (u32::from_str_radix(raw, 16), size.parse::<u64>()) else {
                continue;
            };
            let rel = name.strip_prefix("./").unwrap_or(name);
            let why = if raw & 0o170_000 != 0o100_000 {
                Some("links e arquivos especiais")
            } else if let Some(why) = left_out(rel, by_git) {
                Some(why)
            } else if size > MAX_FILE_BYTES {
                Some("maiores que 5 MB")
            } else if !safe_rel(rel) || !lower.insert(rel.to_lowercase()) {
                Some("nomes que este computador não aceita")
            } else {
                None
            };
            if let Some(why) = why {
                skipped.add(why, rel);
                continue;
            }
            total += size;
            files.insert(
                rel.to_string(),
                Listed {
                    size,
                    mode: raw & 0o777,
                },
            );
        }
        if files.len() > MAX_FILES || total > MAX_TOTAL_BYTES {
            return Err(ToolError::BadArguments(format!(
                "`{}` tem {} arquivos ({}): amplo demais, informe a pasta do projeto",
                self.remote,
                files.len(),
                human(total)
            )));
        }
        Ok((files, skipped))
    }

    /// The hash each of `names` has on the server now; a missing one is not
    /// in the map.
    fn hashes<'a>(
        &self,
        names: impl Iterator<Item = &'a String>,
        exec: &Exec<'_>,
    ) -> Result<BTreeMap<String, String>> {
        let input = nul_list(names);
        if input.is_empty() {
            return Ok(BTreeMap::new());
        }
        let (out, _) = self.run(HASH, &[], input, exec)?;
        Ok(String::from_utf8_lossy(&out)
            .lines()
            .filter_map(|l| {
                let (sha, name) = l.split_once("  ").or_else(|| l.split_once(" *"))?;
                Some((name.to_string(), sha.to_string()))
            })
            .collect())
    }

    fn fetch(
        &self,
        names: &BTreeSet<String>,
        exec: &Exec<'_>,
    ) -> Result<BTreeMap<String, Vec<u8>>> {
        if names.is_empty() {
            return Ok(BTreeMap::new());
        }
        let (out, _) = self.run(PACK, &[], nul_list(names.iter()), exec)?;
        unpack(&out, names)
    }

    fn local_path(&self, rel: &str) -> PathBuf {
        rel.split('/').fold(self.local.clone(), |p, c| p.join(c))
    }

    /// Hashes of the local copy: what was synced and what was created since.
    fn local_hashes(&self, exec: &Exec<'_>) -> Result<BTreeMap<String, String>> {
        let mut names: BTreeSet<String> = self.state.files.keys().cloned().collect();
        if self.local.is_dir() {
            for f in crate::builtin::walk_files(&self.local, exec) {
                let (rel, _) = f?;
                // With git on the server or not, an output made here by a
                // local build is not something to send.
                if left_out(&rel, false).is_none() && safe_rel(&rel) {
                    names.insert(rel);
                }
            }
        }
        let names: Vec<String> = names.into_iter().collect();
        let hashes = parallel(&names, |rel| {
            let p = self.local_path(rel);
            let meta = std::fs::symlink_metadata(&p).ok()?;
            if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
                return None;
            }
            std::fs::read(&p).ok().map(|b| sha256_hex(&b))
        });
        Ok(names
            .into_iter()
            .zip(hashes)
            .filter_map(|(rel, sha)| Some((rel, sha?)))
            .collect())
    }

    /// The server's version against the local one, for the files both changed.
    fn conflict_diffs(&self, names: &[String], exec: &Exec<'_>) -> Result<String> {
        let first: BTreeSet<String> = names.iter().take(MAX_DIFFS).cloned().collect();
        let theirs = self.fetch(&first, exec)?;
        let mut text = String::new();
        for (rel, bytes) in &theirs {
            let mine = std::fs::read(self.local_path(rel)).unwrap_or_default();
            let diff = match (std::str::from_utf8(bytes), std::str::from_utf8(&mine)) {
                (Ok(a), Ok(b)) => crate::host::file_diff(a, b).unwrap_or_default(),
                _ => "(binário)\n".into(),
            };
            text.push_str(&format!("\n--- servidor/{rel}\n+++ local/{rel}\n{diff}"));
        }
        Ok(text)
    }
}

#[derive(Default)]
struct Skipped(BTreeMap<&'static str, (usize, Vec<String>)>);

impl Skipped {
    fn add(&mut self, why: &'static str, rel: &str) {
        let e = self.0.entry(why).or_default();
        e.0 += 1;
        if e.1.len() < 5 {
            e.1.push(rel.to_string());
        }
    }

    fn text(&self) -> String {
        self.0
            .iter()
            .map(|(why, (n, some))| {
                format!("\nFora da cópia ({why}): {n}, ex.: {}", some.join(", "))
            })
            .collect()
    }
}

fn nul_list<'a>(names: impl Iterator<Item = &'a String>) -> Vec<u8> {
    names
        .flat_map(|n| n.bytes().chain(std::iter::once(0)))
        .collect()
}

/// Only regular files that were asked for: an archive entry never decides
/// where it is written.
fn unpack(gz: &[u8], wanted: &BTreeSet<String>) -> Result<BTreeMap<String, Vec<u8>>> {
    let bad = |e: std::io::Error| ToolError::Failed(format!("pacote do servidor inválido: {e}"));
    let mut files = BTreeMap::new();
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(gz));
    for entry in archive.entries().map_err(bad)? {
        let entry = entry.map_err(bad)?;
        let name = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
        let name = name.strip_prefix("./").unwrap_or(&name).to_string();
        if !entry.header().entry_type().is_file() || !wanted.contains(&name) || !safe_rel(&name) {
            continue;
        }
        let mut bytes = Vec::new();
        entry
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(bad)?;
        if bytes.len() as u64 <= MAX_FILE_BYTES {
            files.insert(name, bytes);
        }
    }
    Ok(files)
}

fn pack(files: &[(String, Vec<u8>)]) -> Result<Vec<u8>> {
    let bad = |e: std::io::Error| ToolError::Failed(format!("falha montando o pacote: {e}"));
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(gz);
    for (name, bytes) in files {
        let mut h = tar::Header::new_gnu();
        h.set_size(bytes.len() as u64);
        h.set_mode(0o600);
        tar.append_data(&mut h, name, bytes.as_slice())
            .map_err(bad)?;
    }
    tar.into_inner().and_then(|gz| gz.finish()).map_err(bad)
}

/// `f` over `items` on a few threads, in order: a project is a thousand small
/// files, and each open and close costs the same wait.
fn parallel<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let size = items.len().div_ceil(8).max(1);
    std::thread::scope(|s| {
        let parts: Vec<_> = items
            .chunks(size)
            .map(|part| s.spawn(|| part.iter().map(&f).collect::<Vec<_>>()))
            .collect();
        parts
            .into_iter()
            .flat_map(|t| t.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect()
    })
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let bad = |e: std::io::Error| ToolError::Failed(format!("{}: {e}", path.display()));
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(bad)?;
    // One per file: several are written into a folder at the same time.
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = dir.join(format!(".{name}.zerith.tmp"));
    std::fs::write(&tmp, bytes).map_err(bad)?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        bad(e)
    })
}

fn names(title: &str, list: &[String]) -> String {
    if list.is_empty() {
        return String::new();
    }
    let more = list.len().saturating_sub(30);
    format!(
        "\n{title} ({}): {}{}",
        list.len(),
        list.iter().take(30).cloned().collect::<Vec<_>>().join(", "),
        if more > 0 {
            format!(" e mais {more}")
        } else {
            String::new()
        }
    )
}

fn pull(p: &mut Project, exec: &Exec<'_>) -> Result<String> {
    let started = std::time::Instant::now();
    let (listed, skipped) = p.list(exec)?;
    let theirs = p.hashes(listed.keys(), exec)?;
    let mine = p.local_hashes(exec)?;
    let (mut fetch, mut kept, mut conflicts) = (BTreeSet::new(), Vec::new(), Vec::new());
    for (rel, sha) in &theirs {
        let base = p.state.files.get(rel).map(|b| &b.sha);
        match mine.get(rel) {
            Some(m) if m == sha => {}
            Some(m) if base != Some(m) => {
                if base == Some(sha) {
                    kept.push(rel.clone());
                } else {
                    conflicts.push(rel.clone());
                }
                continue;
            }
            // Deleted here since the last sync, and untouched there: the
            // deletion stands.
            None if base == Some(sha) => {
                kept.push(rel.clone());
                continue;
            }
            _ => {
                fetch.insert(rel.clone());
                continue;
            }
        }
        let mode = listed.get(rel).map_or(0o644, |l| l.mode);
        p.state.files.insert(
            rel.clone(),
            Synced {
                sha: sha.clone(),
                mode,
            },
        );
    }
    let bytes: u64 = fetch
        .iter()
        .filter_map(|r| listed.get(r))
        .map(|l| l.size)
        .sum();
    let got = p.fetch(&fetch, exec)?;
    let files: Vec<_> = got.iter().collect();
    let written = parallel(&files, |(rel, content)| -> Result<String> {
        exec.check()?;
        write_file(&p.local_path(rel), content)?;
        Ok(sha256_hex(content))
    });
    for ((rel, _), sha) in files.into_iter().zip(written) {
        p.state.files.insert(
            rel.clone(),
            Synced {
                sha: sha?,
                mode: listed.get(rel).map_or(0o644, |l| l.mode),
            },
        );
    }
    let missing: Vec<String> = fetch
        .iter()
        .filter(|r| !got.contains_key(*r))
        .cloned()
        .collect();
    // Gone from the server: the untouched copy goes too, an edited one stays.
    let gone: Vec<String> = p
        .state
        .files
        .keys()
        .filter(|r| !listed.contains_key(*r))
        .cloned()
        .collect();
    let mut removed = Vec::new();
    for rel in gone {
        let base = p.state.files.remove(&rel);
        match (mine.get(&rel), base) {
            (Some(m), Some(b)) if *m == b.sha => {
                let _ = std::fs::remove_file(p.local_path(&rel));
                removed.push(rel);
            }
            (Some(_), _) => conflicts.push(rel),
            _ => {}
        }
    }
    p.save()?;
    let diffs = p.conflict_diffs(&conflicts, exec)?;
    Ok(format!(
        "Projeto `{}` de {} em `{}`: {} arquivos, {} trazidos ({}) em {:.1}s.{}{}{}{}{}{diffs}\n\
         Trabalhe nessa pasta com as ferramentas locais (grep, repo_map, read_file, edit_file e os testes do projeto) e envie com remote_project push.",
        p.remote,
        p.name,
        p.local.display(),
        theirs.len(),
        got.len(),
        human(bytes),
        started.elapsed().as_secs_f32(),
        names("Alterados aqui e mantidos", &kept),
        names("Mudaram nos dois lados, NÃO sobrescritos", &conflicts),
        names("Removidos do servidor", &removed),
        names("Sem permissão de leitura no servidor", &missing),
        skipped.text(),
    ))
}

/// What the local copy changed since the last sync: `(edited or new, deleted)`.
fn local_changes(p: &Project, exec: &Exec<'_>) -> Result<(BTreeMap<String, String>, Vec<String>)> {
    if p.state.files.is_empty() {
        return Err(ToolError::Failed(format!(
            "ainda não há cópia de `{}`: use remote_project pull primeiro",
            p.remote
        )));
    }
    let mine = p.local_hashes(exec)?;
    let deleted = p
        .state
        .files
        .keys()
        .filter(|r| !mine.contains_key(*r))
        .cloned()
        .collect();
    let changed = mine
        .into_iter()
        .filter(|(r, sha)| p.state.files.get(r).is_none_or(|b| b.sha != *sha))
        .collect();
    Ok((changed, deleted))
}

fn status(p: &Project, exec: &Exec<'_>) -> Result<String> {
    let (changed, deleted) = local_changes(p, exec)?;
    let (listed, _) = p.list(exec)?;
    let theirs = p.hashes(listed.keys(), exec)?;
    let there: Vec<String> = theirs
        .iter()
        .filter(|(r, sha)| p.state.files.get(*r).is_none_or(|b| b.sha != **sha))
        .map(|(r, _)| r.clone())
        .collect();
    let gone: Vec<String> = p
        .state
        .files
        .keys()
        .filter(|r| !listed.contains_key(*r))
        .cloned()
        .collect();
    let here: Vec<String> = changed.into_keys().collect();
    let text = [
        names("Alterados aqui", &here),
        names("Apagados aqui (o push não apaga no servidor)", &deleted),
        names("Alterados no servidor", &there),
        names("Apagados no servidor", &gone),
    ]
    .concat();
    Ok(format!(
        "`{}` em {} | cópia em `{}`{}",
        p.remote,
        p.name,
        p.local.display(),
        if text.is_empty() {
            "\nIguais dos dois lados.".into()
        } else {
            text
        }
    ))
}

fn push(p: &mut Project, only: &[String], exec: &Exec<'_>) -> Result<String> {
    let started = std::time::Instant::now();
    let (mut changed, deleted) = local_changes(p, exec)?;
    if !only.is_empty() {
        changed.retain(|r, _| {
            only.iter()
                .any(|o| r == o || r.starts_with(&format!("{}/", o.trim_end_matches('/'))))
        });
    }
    let theirs = p.hashes(changed.keys(), exec)?;
    let (mut send, mut conflicts, mut same) = (Vec::new(), Vec::new(), 0);
    let mut list = String::new();
    for (rel, sha) in &changed {
        let (base, now) = (p.state.files.get(rel), theirs.get(rel));
        if now == Some(sha) {
            same += 1;
            let mode = base.map_or(0o644, |b| b.mode);
            p.state.files.insert(
                rel.clone(),
                Synced {
                    sha: sha.clone(),
                    mode,
                },
            );
            continue;
        }
        if now != base.map(|b| &b.sha) {
            conflicts.push(rel.clone());
            continue;
        }
        let bytes = std::fs::read(p.local_path(rel))
            .map_err(|e| ToolError::Failed(format!("{rel}: {e}")))?;
        let mode = base.map_or(
            if bytes.starts_with(b"#!") {
                0o755
            } else {
                0o644
            },
            |b| b.mode,
        );
        // The bytes read now, not the ones hashed a moment ago.
        let sha = sha256_hex(&bytes);
        list.push_str(&format!(
            "{} {sha} {mode:o} {rel}\n",
            now.map_or("-", String::as_str)
        ));
        send.push((rel.clone(), bytes, Synced { sha, mode }));
    }
    let mut done = Vec::new();
    let mut failed = None;
    if !send.is_empty() {
        let mut files = vec![("list".to_string(), list.into_bytes())];
        files.extend(send.iter().map(|(r, b, _)| (format!("f/{r}"), b.clone())));
        let (out, code) = p.run(
            &format!("{PUT}{PUSH}"),
            &[&stamp(), &p.slug],
            pack(&files)?,
            exec,
        )?;
        for line in String::from_utf8_lossy(&out).lines() {
            match line.split_once(' ') {
                Some(("ok", rel)) => done.push(rel.to_string()),
                // Changed between the check and the swap: nothing was sent.
                Some(("conflict", rel)) => conflicts.push(rel.to_string()),
                Some(("corrupt" | "failed", rel)) => failed = Some(rel.to_string()),
                _ => {}
            }
        }
        for (rel, _, synced) in send {
            if done.contains(&rel) {
                p.state.files.insert(rel, synced);
            }
        }
        if code == 4 {
            done.clear();
        }
    }
    p.save()?;
    let diffs = p.conflict_diffs(&conflicts, exec)?;
    if let Some(rel) = failed {
        return Err(ToolError::Failed(format!(
            "o envio parou em `{rel}` (permissão ou disco no servidor); já enviados: {}. remote_project undo desfaz",
            if done.is_empty() { "nenhum".into() } else { done.join(", ") }
        )));
    }
    let head = if done.is_empty() {
        "Nada enviado".to_string()
    } else {
        format!("{} arquivos enviados e conferidos", done.len())
    };
    Ok(format!(
        "{head} para `{}` em {} em {:.1}s.{}{}{}{}{diffs}{}",
        p.remote,
        p.name,
        started.elapsed().as_secs_f32(),
        names("Enviados", &done),
        names("Mudaram no servidor desde o pull, NÃO enviados", &conflicts),
        names("Apagados só aqui, mantidos no servidor", &deleted),
        if same > 0 {
            format!("\nJá iguais no servidor: {same}")
        } else {
            String::new()
        },
        if done.is_empty() {
            ""
        } else {
            "\nremote_project undo restaura a versão anterior. Build e reinício do serviço são com você, no terminal."
        }
    ))
}

fn undo(p: &mut Project, exec: &Exec<'_>) -> Result<String> {
    let (out, code) = p.run(
        &format!("{PUT}{UNDO}"),
        &[&stamp(), &p.slug],
        Vec::new(),
        exec,
    )?;
    if code == 7 {
        return Ok(format!("Nenhum envio a desfazer em `{}`.", p.remote));
    }
    let (mut ok, mut changed, mut failed) = (Vec::new(), Vec::new(), Vec::new());
    for line in String::from_utf8_lossy(&out).lines() {
        let mut f = line.splitn(3, ' ');
        let (Some(what), Some(sha), Some(rel)) = (f.next(), f.next(), f.next()) else {
            continue;
        };
        match what {
            "ok" => {
                if sha == "-" {
                    p.state.files.remove(rel);
                } else if let Some(s) = p.state.files.get_mut(rel) {
                    s.sha = sha.to_string();
                }
                ok.push(rel.to_string());
            }
            "changed" => changed.push(rel.to_string()),
            _ => failed.push(rel.to_string()),
        }
    }
    p.save()?;
    Ok(format!(
        "Último envio desfeito em `{}`. A cópia local não foi alterada.{}{}{}",
        p.remote,
        names("Restaurados", &ok),
        names("Mudaram depois do envio, deixados como estão", &changed),
        names("Não restaurados (permissão ou disco)", &failed),
    ))
}

/// Sorts by time, also as text.
fn stamp() -> String {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!("{ms:015}")
}

pub(super) fn action(args: &Value) -> Option<Action> {
    let what = opt_str(args, "action").unwrap_or("status");
    let path = opt_str(args, "path").unwrap_or("");
    let host = opt_str(args, "device")
        .or_else(|| opt_str(args, "host"))
        .unwrap_or("servidor");
    Some(match what {
        "push" | "undo" => Action::Shell(format!("remote_project {what} {host}:{path}")),
        _ => Action::Network(host.to_string()),
    })
}

pub(super) fn remote_project(args: &Value, ctx: &CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    let what = str_arg(args, "action")?;
    let path = str_arg(args, "path")?;
    let (dev, target, note) = ssh_target(args, ctx)?;
    let mut p = Project::open(
        target,
        &dev.display_qualified_name(),
        path,
        &zerith_core::Paths::remote_projects(),
    )?;
    let text = match what {
        "pull" => pull(&mut p, exec),
        "status" => status(&p, exec),
        "push" => push(&mut p, &str_list(args, "files"), exec),
        "undo" => undo(&mut p, exec),
        other => Err(ToolError::BadArguments(format!(
            "action `{other}` inválida: pull, status, push ou undo"
        ))),
    }?;
    Ok(format!("{note}{text}"))
}

#[cfg(test)]
mod tests {
    use super::super::ssh_native::tests::exec_server;
    use super::*;

    struct Lab {
        dir: tempfile::TempDir,
        target: SshTarget,
        host: crate::Host,
        cancel: zerith_providers::Cancel,
    }

    impl Lab {
        /// `None` where there is no `sh` to play the server.
        fn new() -> Option<Self> {
            let ok = std::process::Command::new("sh")
                .args(["-c", "command -v sha256sum tar gzip xargs stat"])
                .output()
                .is_ok_and(|o| o.status.success());
            if !ok {
                return None;
            }
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(dir.path().join("home")).unwrap();
            std::fs::create_dir_all(dir.path().join("srv/app")).unwrap();
            let target = exec_server(&dir.path().join("home"));
            Some(Self {
                dir,
                target,
                host: crate::Host::default(),
                cancel: Default::default(),
            })
        }

        fn exec(&self) -> Exec<'_> {
            Exec {
                cancel: &self.cancel,
                deadline: std::time::Instant::now() + Duration::from_secs(60),
                timeout: Duration::from_secs(60),
                host: &self.host,
            }
        }

        fn server(&self, rel: &str) -> PathBuf {
            self.dir.path().join("srv/app").join(rel)
        }

        fn put(&self, rel: &str, text: &str) {
            write_file(&self.server(rel), text.as_bytes()).unwrap();
        }

        fn read(&self, rel: &str) -> String {
            std::fs::read_to_string(self.server(rel)).unwrap()
        }

        /// The project as a new call sees it: state read from disk.
        fn project(&self) -> Project {
            let mut p = Project::open(
                self.target.clone(),
                "Lab/vps-1",
                "/srv/app",
                &self.dir.path().join("copies"),
            )
            .unwrap();
            // On this computer the server's folder is not at `/srv/app`.
            p.remote = self
                .dir
                .path()
                .join("srv/app")
                .to_string_lossy()
                .replace('\\', "/");
            p
        }
    }

    #[test]
    fn a_project_goes_both_ways_and_the_last_push_can_be_undone() {
        let Some(lab) = Lab::new() else { return };
        lab.put("main.go", "package main\n// v1\n");
        lab.put("sub dir/it's.txt", "a\n");
        lab.put("run.sh", "#!/bin/sh\necho 1\n");
        for (out, text) in [
            (".env", "KEY=1"),
            ("data.db", "x"),
            ("node_modules/x/i.js", "x"),
            ("dist/a.js", "x"),
            (".mcp.json", "{}"),
        ] {
            lab.put(out, text);
        }
        let text = pull(&mut lab.project(), &lab.exec()).unwrap();
        assert!(text.contains("3 arquivos, 3 trazidos"), "{text}");
        assert!(
            text.contains("credenciais") && text.contains("bancos de dados"),
            "{text}"
        );
        let p = lab.project();
        assert_eq!(
            std::fs::read(p.local_path("sub dir/it's.txt")).unwrap(),
            b"a\n"
        );
        assert!(!p.local_path(".env").exists() && !p.local_path("dist").exists());
        assert!(status(&p, &lab.exec())
            .unwrap()
            .contains("Iguais dos dois lados"));

        std::fs::write(p.local_path("main.go"), "package main\n// v2\n").unwrap();
        write_file(&p.local_path("novo/x.go"), b"package novo\n").unwrap();
        // A local build and its output are not the project's.
        write_file(&p.local_path("dist/out.js"), b"x").unwrap();
        let text = push(&mut lab.project(), &[], &lab.exec()).unwrap();
        assert!(text.contains("2 arquivos enviados e conferidos"), "{text}");
        assert!(lab.read("main.go").contains("v2"));
        assert_eq!(lab.read("novo/x.go"), "package novo\n");
        assert_eq!(lab.read("dist/a.js"), "x");
        assert!(!lab.server("dist/out.js").exists());
        let left: Vec<_> = walkdir::WalkDir::new(lab.server(""))
            .into_iter()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
        let again = push(&mut lab.project(), &[], &lab.exec()).unwrap();
        assert!(again.contains("Nada enviado"), "{again}");

        let text = undo(&mut lab.project(), &lab.exec()).unwrap();
        assert!(text.contains("Restaurados (2)"), "{text}");
        assert!(lab.read("main.go").contains("v1") && !lab.server("novo/x.go").exists());
        // The local edit is still there and can be sent again.
        let text = push(&mut lab.project(), &["main.go".into()], &lab.exec()).unwrap();
        assert!(text.contains("1 arquivos enviados"), "{text}");
        assert!(lab.read("main.go").contains("v2") && !lab.server("novo/x.go").exists());
    }

    #[test]
    fn what_changed_on_both_sides_is_never_overwritten() {
        let Some(lab) = Lab::new() else { return };
        for f in ["a.txt", "b.txt", "c.txt", "d.txt"] {
            lab.put(f, "base\n");
        }
        pull(&mut lab.project(), &lab.exec()).unwrap();
        let p = lab.project();
        for f in ["a.txt", "b.txt"] {
            std::fs::write(p.local_path(f), "local\n").unwrap();
        }
        lab.put("a.txt", "servidor\n");
        lab.put("c.txt", "servidor\n");
        std::fs::remove_file(lab.server("d.txt")).unwrap();

        let text = push(&mut lab.project(), &[], &lab.exec()).unwrap();
        assert!(text.contains("NÃO enviados (1): a.txt"), "{text}");
        assert!(
            text.contains("-servidor") && text.contains("+local"),
            "{text}"
        );
        assert_eq!(lab.read("a.txt"), "servidor\n");
        assert_eq!(lab.read("b.txt"), "local\n");

        let text = pull(&mut lab.project(), &lab.exec()).unwrap();
        assert!(text.contains("NÃO sobrescritos (1): a.txt"), "{text}");
        assert_eq!(std::fs::read(p.local_path("a.txt")).unwrap(), b"local\n");
        assert_eq!(std::fs::read(p.local_path("c.txt")).unwrap(), b"servidor\n");
        assert!(!p.local_path("d.txt").exists());

        // Changed after the push: undo leaves it alone.
        lab.put("b.txt", "outra pessoa\n");
        let text = undo(&mut lab.project(), &lab.exec()).unwrap();
        assert!(text.contains("deixados como estão (1): b.txt"), "{text}");
        assert_eq!(lab.read("b.txt"), "outra pessoa\n");
    }

    #[test]
    fn an_archive_never_decides_where_it_is_written() {
        let mut tar = tar::Builder::new(Vec::new());
        let mut add = |name: &str, kind: tar::EntryType| {
            let mut h = tar::Header::new_gnu();
            // `set_path` refuses `..`: a hostile server writes the bytes.
            h.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
            h.set_entry_type(kind);
            h.set_size(2);
            h.set_mode(0o644);
            h.set_cksum();
            tar.append(&h, &b"oi"[..]).unwrap();
        };
        for name in ["ok.txt", "../fora.txt", "/abs.txt", "nao-pedido.txt"] {
            add(name, tar::EntryType::Regular);
        }
        add("link", tar::EntryType::Symlink);
        let raw = tar.into_inner().unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, &raw).unwrap();
        let wanted = ["ok.txt", "../fora.txt", "/abs.txt", "link"]
            .map(String::from)
            .into();
        let got = unpack(&gz.finish().unwrap(), &wanted).unwrap();
        assert_eq!(got.keys().collect::<Vec<_>>(), ["ok.txt"]);

        for bad in [
            "../x",
            "a/../x",
            "/x",
            "a//b",
            "c:/x",
            "nul",
            "a/COM1.txt",
            "x ",
            "a\\b",
        ] {
            assert!(!safe_rel(bad), "{bad}");
        }
        assert!(safe_rel("src/it's ok/main.rs"));
        let open = |path| {
            let t = SshTarget {
                jump_host: None,
                jump_password: None,
                hop: super::super::ssh_native::SshHop {
                    host: String::new(),
                    port: 22,
                    user: String::new(),
                    password: None,
                    identity_file: None,
                },
            };
            Project::open(t, "x", path, Path::new(".")).is_ok()
        };
        assert!(open("/opt/app") && !open("/opt") && !open("/") && !open("app"));
        assert!(!open("/opt/../etc"));
    }

    /// Goals: 1,000 files in 3 s, and 1 s when nothing changed.
    #[test]
    fn measures_a_pull_of_a_thousand_files() {
        let Some(lab) = Lab::new() else { return };
        for i in 0..1000 {
            lab.put(
                &format!("pkg{}/f{i}.go", i % 40),
                &format!(
                    "package p{i}\n{}",
                    "// linha de código do projeto\n".repeat(150)
                ),
            );
        }
        for round in ["primeiro", "sem mudança", "um arquivo"] {
            if round == "um arquivo" {
                lab.put("pkg0/f0.go", "package p0\n");
            }
            let t = std::time::Instant::now();
            let text = pull(&mut lab.project(), &lab.exec()).unwrap();
            println!(
                "MEDIDA pull {round}: {:.2}s | {}",
                t.elapsed().as_secs_f32(),
                text.lines().next().unwrap().rsplit(": ").next().unwrap()
            );
            assert!(text.contains("1000 arquivos"), "{text}");
        }
    }
}
