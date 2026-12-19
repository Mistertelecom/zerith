//! Did the turn check the code it edited? Not by keywords ("test" anywhere
//! in a command matched `cat test.log`, and `python app.py` passed for a
//! test): after Hermes Agent's verification ledger (MIT), a command counts
//! only when
//!
//! 1. it is one of the project's own verification commands, detected from
//!    its files (`cargo test`, `npm run test`, `pytest`, `make check`...), or,
//!    when the project declares none, it runs a file the turn just edited or a
//!    test file;
//! 2. its exit status is known: the shell's, when it is that command's own
//!    (last of a `;` list, an `&&` chain that succeeded; never behind `|`,
//!    `||` or `&`); one the line prints itself (`cargo test; echo
//!    "EXIT=$?"`, `npm test | tail; echo "${PIPESTATUS[0]}"`, `T=$?` echoed
//!    later); or, behind an output filter (`cargo test | tail -30`), the
//!    runner's own summary in the output with no failure in it;
//! 3. it passed (exit 0).
//!
//! Idea and rules from Hermes (`verification_evidence.py`,
//! `coding_context.py`); the code is Zerith's.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// package.json scripts / Makefile targets that verify.
const TARGETS: &[&str] = &["test", "tests", "lint", "typecheck", "check", "build"];

fn is_skipped_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "target"
            | "node_modules"
            | "dist"
            | "build"
            | ".next"
            | ".venv"
            | "venv"
            | "__pycache__"
            | ".cargo"
            | ".tox"
            | ".mypy_cache"
            | ".ruff_cache"
    )
}

fn collect_commands_at(dir: &Path, out: &mut Vec<String>) {
    let has = |f: &str| dir.join(f).is_file();
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap_or_default();
    if has("Cargo.toml") {
        out.extend(
            [
                "cargo test",
                "cargo check",
                "cargo build",
                "cargo clippy",
                "cargo nextest run",
                "cargo audit",
                "cargo deny check",
            ]
            .map(String::from),
        );
    }
    if has("package.json") {
        let pm = [
            ("pnpm-lock.yaml", "pnpm"),
            ("bun.lockb", "bun"),
            ("bun.lock", "bun"),
            ("yarn.lock", "yarn"),
        ]
        .iter()
        .find(|(lock, _)| has(lock))
        .map_or("npm", |(_, pm)| pm);
        let pkg_raw = read("package.json");
        let pkg_json = serde_json::from_str::<serde_json::Value>(&pkg_raw).ok();
        let scripts: Vec<String> = pkg_json
            .as_ref()
            .and_then(|v| {
                v["scripts"]
                    .as_object()
                    .map(|o| o.keys().cloned().collect())
            })
            .unwrap_or_default();
        let has_dep = |name: &str| {
            pkg_json.as_ref().is_some_and(|v| {
                ["dependencies", "devDependencies"]
                    .iter()
                    .any(|sec| v[sec].as_object().is_some_and(|o| o.contains_key(name)))
            })
        };
        for t in TARGETS {
            if scripts.iter().any(|s| s == t) {
                out.push(format!("{pm} run {t}"));
                if *t == "test" {
                    out.push(format!("{pm} test"));
                }
            }
        }
        out.extend(
            [
                "npx vitest",
                "vitest",
                "npx jest",
                "jest",
                "node --test",
                "npx vite build",
                "vite build",
                "npx biome check",
                "biome check",
                "npx eslint",
                "eslint",
                "npx playwright test",
                "playwright test",
            ]
            .map(String::from),
        );
        out.push(format!("{pm} audit"));
        if has("tsconfig.json") {
            out.push("npx tsc".into());
            out.push("tsc".into());
        }
        if has_dep("next")
            || has("next.config.js")
            || has("next.config.mjs")
            || has("next.config.ts")
        {
            out.push("npx next build".into());
            out.push("next build".into());
        }
        if has_dep("vue") || has_dep("vue-tsc") {
            out.push("npx vue-tsc".into());
            out.push("vue-tsc".into());
        }
        if has_dep("svelte") || has_dep("svelte-check") {
            out.push("npx svelte-check".into());
            out.push("svelte-check".into());
        }
        if has("src-tauri/tauri.conf.json") || has("tauri.conf.json") || has_dep("@tauri-apps/cli")
        {
            out.push("npx tauri build".into());
            out.push(format!("{pm} run tauri build"));
        }
    }
    let pyproject = read("pyproject.toml");
    let has_py_files = std::fs::read_dir(dir).is_ok_and(|rd| {
        rd.flatten()
            .any(|e| e.path().extension().is_some_and(|x| x == "py"))
    });
    let has_py_manifest = has("pyproject.toml") || has("setup.py") || has("requirements.txt");
    if has("pytest.ini")
        || pyproject.contains("[tool.pytest")
        || has("conftest.py")
        || (dir.join("tests").is_dir() && (has_py_manifest || has_py_files))
    {
        out.extend(
            [
                "pytest",
                "python -m pytest",
                "python3 -m pytest",
                "py -m pytest",
                "uv run pytest",
                "poetry run pytest",
            ]
            .map(String::from),
        );
    }
    if has_py_manifest || has_py_files {
        out.extend(
            [
                "python -m unittest",
                "python3 -m unittest",
                "python -m py_compile",
                "python3 -m py_compile",
                "ruff check",
                "mypy",
                "basedpyright",
                "bandit",
                "pip-audit",
            ]
            .map(String::from),
        );
    }
    if has("go.mod") {
        out.extend(
            [
                "go test",
                "go build",
                "go vet",
                "govulncheck",
                "staticcheck",
                "gosec",
            ]
            .map(String::from),
        );
    }
    let has_dotnet = std::fs::read_dir(dir).is_ok_and(|rd| {
        rd.flatten().any(|e| {
            e.path()
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| x.eq_ignore_ascii_case("csproj") || x.eq_ignore_ascii_case("sln"))
        })
    });
    if has_dotnet {
        out.extend(["dotnet test", "dotnet build"].map(String::from));
    }
    if has("pom.xml") {
        out.extend(["mvn test", "mvn verify", "mvn package"].map(String::from));
    }
    if has("build.gradle") || has("build.gradle.kts") {
        out.extend(
            [
                "gradle test",
                "./gradlew test",
                "gradlew test",
                "gradle build",
                "./gradlew build",
            ]
            .map(String::from),
        );
    }
    let makefile = read("Makefile");
    for t in TARGETS {
        if makefile.lines().any(|l| l.starts_with(&format!("{t}:"))) {
            out.push(format!("make {t}"));
        }
    }
    if has("scripts/run_tests.sh") {
        out.push("scripts/run_tests.sh".into());
    }
    if has("Cargo.toml") || has("go.mod") || has("package.json") || has_py_manifest {
        out.extend(["osv-scanner", "trivy fs"].map(String::from));
    }
}

fn scan_subprojects(dir: &Path, depth: usize, out: &mut Vec<String>) {
    if depth == 0 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut subdirs: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| {
            e.file_type().is_ok_and(|t| t.is_dir())
                && !e.file_name().to_str().is_some_and(is_skipped_dir)
        })
        .map(|e| e.path())
        .collect();
    subdirs.sort();
    for sub in subdirs {
        collect_commands_at(&sub, out);
        scan_subprojects(&sub, depth - 1, out);
    }
}

/// The project's verification commands, from the files at `root` and monorepo
/// subprojects up to depth 3 (so frontend `npm run build` / `tsc` or nested
/// Python packages inside a Rust workspace are recognized too).
pub(crate) fn project_commands(root: &Path) -> Vec<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    collect_commands_at(root, &mut out);
    scan_subprojects(root, 3, &mut out);
    let mut seen = Vec::new();
    for c in out {
        let toks = tokens(&c);
        if !seen.contains(&toks) {
            seen.push(toks);
        }
    }
    seen
}

/// The verification commands declared at the project root, joined for display
/// in the system prompt. No monorepo subprojects: a bare `npm run build`
/// detected in `frontend/` would name the wrong working directory, and the
/// prompt is not the place for a guess.
pub(crate) fn root_commands(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    collect_commands_at(root, &mut out);
    let mut seen: Vec<Vec<String>> = Vec::new();
    for c in out {
        let toks = tokens(&c);
        if !toks.is_empty() && !seen.contains(&toks) {
            seen.push(toks);
        }
    }
    seen.into_iter().map(|t| t.join(" ")).collect()
}

/// The narrowest test command for each edited file, from the nearest
/// manifest at or above it inside `root`: `cargo test -p <crate>`, `go test
/// ./<pkg>/...`, `pytest <the test file>` or, for code, `pytest <its tests
/// dir>`, the package's own `npm test`. Deduplicated, at most 4. Empty when
/// nothing narrower than the whole project is known. Concept after
/// Agentless and pytest-testmon (map the change to the tests it can break);
/// the mapping is Zerith's, by manifest, not by call graph.
pub(crate) fn affected_tests(root: &Path, edited: &[String]) -> Vec<String> {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut out: Vec<String> = Vec::new();
    for e in edited {
        let p = Path::new(e);
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else {
            root.join(p)
        };
        let abs = std::fs::canonicalize(&abs).unwrap_or(abs);
        let Ok(rel) = abs.strip_prefix(&root) else {
            continue;
        };
        let rel_s = rel.to_string_lossy().replace('\\', "/");
        // The nearest manifest owns the file and decides alone: a frontend
        // package.json without a test script must not fall through to the
        // crate's Cargo.toml above it.
        let cmd = abs
            .ancestors()
            .skip(1)
            .take_while(|d| d.starts_with(&root))
            .find_map(|d| narrow_test(&root, d, &rel_s))
            .flatten();
        if let Some(c) = cmd.filter(|c| !out.contains(c)) {
            out.push(c);
        }
    }
    out.truncate(4);
    out
}

/// For [`affected_tests`]: `None` when `d` holds no manifest (keep climbing),
/// `Some(None)` when it does but knows nothing narrower than the project,
/// `Some(Some(cmd))` otherwise. `rel` is the edited file from `root`.
fn narrow_test(root: &Path, d: &Path, rel: &str) -> Option<Option<String>> {
    let dir = d
        .strip_prefix(root)
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");
    let inside = rel.strip_prefix(&format!("{dir}/")).unwrap_or(rel);
    let cd = |c: String| {
        Some(if dir.is_empty() {
            c
        } else {
            format!("cd {dir} && {c}")
        })
    };
    if let Ok(toml) = std::fs::read_to_string(d.join("Cargo.toml")) {
        // A workspace root alone says nothing narrower.
        let name = toml
            .parse::<toml::Table>()
            .ok()
            .and_then(|t| t.get("package")?.get("name")?.as_str().map(str::to_string));
        return Some(name.map(|n| format!("cargo test -p {n}")));
    }
    if d.join("go.mod").is_file() {
        let pkg = match inside.rsplit_once('/') {
            Some((p, _)) => format!("./{p}/..."),
            None => "./...".into(),
        };
        return Some(cd(format!("go test {pkg}")));
    }
    if ["pyproject.toml", "setup.py", "pytest.ini", "conftest.py"]
        .iter()
        .any(|m| d.join(m).is_file())
    {
        return Some(if is_test_file(inside) {
            cd(format!("pytest {inside}"))
        } else if d.join("tests").is_dir() {
            cd("pytest tests".into())
        } else {
            None
        });
    }
    let pkg = std::fs::read_to_string(d.join("package.json")).ok()?;
    let has_test = serde_json::from_str::<serde_json::Value>(&pkg)
        .is_ok_and(|v| v["scripts"]["test"].is_string());
    // The root's own `npm test` is the whole project, not narrower.
    Some(
        (has_test && d != root)
            .then(|| cd("npm test".into()))
            .flatten(),
    )
}

/// The project the turn works in: the workspace itself, when it holds a
/// manifest. Never a folder above it: a scratch folder inside another repo
/// (or a temp dir under `target/`) must not inherit that repo's commands.
pub(crate) fn project_root(workspace: &Path) -> Option<PathBuf> {
    const MARKERS: &[&str] = &[
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "setup.py",
        "requirements.txt",
        "go.mod",
        "pom.xml",
        "build.gradle",
        "build.gradle.kts",
        "Makefile",
    ];
    MARKERS
        .iter()
        .any(|m| workspace.join(m).exists())
        .then(|| workspace.to_path_buf())
}

/// One simple command of a shell line, and the operator that follows it.
#[derive(Debug, PartialEq)]
struct Segment {
    tokens: Vec<String>,
    next: Option<&'static str>,
    /// The command as written, quotes kept: status echoes are read from it.
    raw: String,
}

/// Splits `line` on `;`, `&&`, `||`, `|`, `&` and newlines outside quotes.
#[cfg(test)]
fn segments(line: &str) -> Vec<Segment> {
    segments_in(line, false)
}

/// [`segments`]; with `cmd` a single `&` is cmd.exe's sequence operator
/// (`cd app & npm test`), not a background job: read as `&`, every
/// successful test run on Windows without bash counted as unverified.
fn segments_in(line: &str, cmd: bool) -> Vec<Segment> {
    let chars: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut i = 0;
    let push = |cur: &mut String, next: Option<&'static str>, out: &mut Vec<Segment>| {
        let t = tokens(cur);
        let raw = cur.trim().to_string();
        // `T=$?` has no words left once the assignment is skipped, but it
        // is a command of its own: it saves the status the line echoes later,
        // and the shell's status after it is its own 0, not the test's.
        if !t.is_empty() || status_assignment(&raw).is_some() {
            out.push(Segment {
                tokens: t,
                next,
                raw,
            });
        } else if let (Some(n), Some(last)) = (next, out.last_mut()) {
            last.next = Some(n);
        }
        cur.clear();
    };
    while i < chars.len() {
        let c = chars[i];
        match quote {
            Some(q) => {
                cur.push(c);
                if c == q {
                    quote = None;
                }
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    cur.push(c);
                }
                ';' | '\n' => push(&mut cur, Some(";"), &mut out),
                '&' if chars.get(i + 1) == Some(&'&') => {
                    push(&mut cur, Some("&&"), &mut out);
                    i += 1;
                }
                '|' if chars.get(i + 1) == Some(&'|') => {
                    push(&mut cur, Some("||"), &mut out);
                    i += 1;
                }
                '|' => push(&mut cur, Some("|"), &mut out),
                '&' if cur.ends_with('>') || chars.get(i + 1) == Some(&'>') => cur.push(c),
                '&' if cmd => push(&mut cur, Some(";"), &mut out),
                '&' => push(&mut cur, Some("&"), &mut out),
                _ => cur.push(c),
            },
        }
        i += 1;
    }
    push(&mut cur, None, &mut out);
    if let Some(last) = out.last_mut() {
        if last.next == Some(";") {
            last.next = None;
        }
    }
    out
}

/// Words of one simple command: quotes removed, `./` dropped, env
/// assignments and wrapper programs (`timeout 60`, `env`, `sudo`) skipped.
fn tokens(cmd: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in cmd.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c.is_whitespace() => {
                if !cur.is_empty() {
                    words.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(c),
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    let mut w: Vec<String> = words
        .into_iter()
        .map(|t| t.trim_start_matches("./").replace('\\', "/"))
        .collect();
    loop {
        match w.first().map(String::as_str) {
            Some(first) if first.contains('=') && !first.starts_with('-') => {
                w.remove(0);
            }
            Some("env" | "sudo" | "time" | "nice" | "command") => {
                w.remove(0);
            }
            Some("timeout") => {
                w.remove(0);
                if w.first()
                    .is_some_and(|d| d.chars().next().is_some_and(|c| c.is_ascii_digit()))
                {
                    w.remove(0);
                }
            }
            _ => break,
        }
    }
    // `npm.cmd`, `cargo.exe`, `C:/x/python.exe` read as the plain program.
    if let Some(first) = w.first_mut() {
        let name = first.rsplit('/').next().unwrap_or(first).to_string();
        let lower = name.to_ascii_lowercase();
        let bare = [".exe", ".cmd", ".bat"]
            .iter()
            .find_map(|e| lower.strip_suffix(e).map(str::to_string))
            .unwrap_or(lower);
        if bare != *first {
            *first = bare;
        }
    }
    w
}

/// Whether the shell's exit status is this segment's own (Hermes' rule).
fn attributable(segs: &[Segment], i: usize, exit: i64) -> bool {
    if segs.iter().any(|s| s.next == Some("&")) {
        return false;
    }
    let start = segs[..segs.len().saturating_sub(1)]
        .iter()
        .enumerate()
        .filter(|(_, s)| s.next == Some(";"))
        .map(|(k, _)| k + 1)
        .max()
        .unwrap_or(0);
    if i < start {
        return false;
    }
    let ops: Vec<&str> = segs[start..segs.len() - 1]
        .iter()
        .filter_map(|s| s.next)
        .collect();
    if ops.iter().any(|o| matches!(*o, "|" | "||")) {
        return false;
    }
    ops.is_empty() || (exit == 0 && ops.iter().all(|o| *o == "&&"))
}

const INTERPRETERS: &[&str] = &[
    "python",
    "python3",
    "py",
    "node",
    "bun",
    "deno",
    "bash",
    "sh",
    "pwsh",
    "powershell",
    "ruby",
    "perl",
    "go",
];

/// A test file by its name (always verifiable), or one of `edited` (when no
/// project command list exists).
fn is_test_file(arg: &str) -> bool {
    let a = arg.replace('\\', "/");
    let name = a.rsplit('/').next().unwrap_or(&a).to_ascii_lowercase();
    name.starts_with("test_")
        || name.contains("_test.")
        || name.contains(".test.")
        || name.contains(".spec.")
        || name.contains(".check.")
        || a.split('/')
            .any(|p| matches!(p, "tests" | "test" | "__tests__" | "spec"))
}

fn is_target(arg: &str, edited: &[String], allow_edited: bool) -> bool {
    if is_test_file(arg) {
        return true;
    }
    if !allow_edited {
        return false;
    }
    let a = arg.replace('\\', "/");
    edited.iter().any(|e| {
        let e = e.replace('\\', "/");
        e == a || e.ends_with(&format!("/{a}")) || a.ends_with(&format!("/{e}"))
    })
}

/// Whether `line` (exit status `exit`) checked the code: a project command,
/// a direct execution of a test script (`tests/test_x.py`, `foo.check.ts`), or
/// — when the project declares no commands — a script the turn edited.
pub(crate) fn is_verification(
    line: &str,
    exit: i64,
    output: &str,
    project: &[Vec<String>],
    edited: &[String],
) -> bool {
    let allow_edited = project.is_empty();
    let native_cmd =
        zerith_core::shellparse::Dialect::NATIVE() == zerith_core::shellparse::Dialect::Cmd;
    let (line, cmd) = unwrap_shell(line, native_cmd);
    let segs = segments_in(&line, cmd);
    let echoed = echoed_statuses(&segs, output);
    let filtered = filtered_passes(&segs, output, &echoed);
    segs.iter().enumerate().any(|(i, s)| {
        let passed = match echoed.get(&i) {
            Some(code) => *code == 0,
            None => (exit == 0 && attributable(&segs, i, exit)) || filtered.contains(&i),
        };
        if !passed {
            return false;
        }
        let t = &s.tokens;
        if project
            .iter()
            .any(|p| t.len() >= p.len() && t[..p.len()] == p[..])
        {
            return true;
        }
        let Some(first) = t.first() else { return false };
        if is_target(first, edited, allow_edited) {
            return true;
        }
        if INTERPRETERS.contains(&first.as_str()) {
            // `go run x.go` / `go test` read past the subcommand.
            let rest = if first == "go" {
                t.get(2..).unwrap_or_default()
            } else {
                &t[1..]
            };
            if first == "go" && t.get(1).is_some_and(|s| s == "test") {
                return true;
            }
            if let Some(script) = rest.iter().find(|a| !a.starts_with('-')) {
                return is_target(script, edited, allow_edited);
            }
        }
        false
    })
}

/// Each simple command of `line` with its words and its own outcome, when
/// the line lets it be known, by the same rules as [`is_verification`]:
/// `Some(true)` passed, `Some(false)` failed, `None` unknown (behind a
/// pipe or `&`, or one link of a failed `&&` chain).
pub(crate) fn outcomes(line: &str, exit: i64, output: &str) -> Vec<(Vec<String>, Option<bool>)> {
    let native_cmd =
        zerith_core::shellparse::Dialect::NATIVE() == zerith_core::shellparse::Dialect::Cmd;
    let (line, cmd) = unwrap_shell(line, native_cmd);
    let segs = segments_in(&line, cmd);
    let echoed = echoed_statuses(&segs, output);
    let filtered = filtered_passes(&segs, output, &echoed);
    segs.iter()
        .enumerate()
        .map(|(i, s)| {
            let r = match echoed.get(&i) {
                Some(code) => Some(*code == 0),
                None if filtered.contains(&i) => Some(true),
                None if attributable(&segs, i, exit) => Some(exit == 0),
                None => None,
            };
            (s.tokens.clone(), r)
        })
        .collect()
}

/// What a status reference reads: `$?` (the status of the pipeline before
/// it) or `${PIPESTATUS[j]}` (the j-th command of that pipeline).
#[derive(Clone, Copy, Debug, PartialEq)]
enum StatusRef {
    Last,
    Pipe(usize),
}

/// A status reference at the start of `s`, and its length.
fn status_ref(s: &str) -> Option<(StatusRef, usize)> {
    if s.starts_with("$?") {
        return Some((StatusRef::Last, 2));
    }
    const PIPE: &str = "${PIPESTATUS[";
    let rest = s.strip_prefix(PIPE)?;
    let close = rest.find("]}")?;
    let j = rest[..close].parse().ok()?;
    Some((StatusRef::Pipe(j), PIPE.len() + close + 2))
}

/// `T=$?` or `T=${PIPESTATUS[0]}`: the variable and what it saved.
fn status_assignment(raw: &str) -> Option<(String, StatusRef)> {
    let (name, value) = raw.split_once('=')?;
    let valid = !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !name.starts_with(|c: char| c.is_ascii_digit());
    if !valid {
        return None;
    }
    let value = value.trim().trim_matches('"');
    match status_ref(value) {
        Some((r, len)) if len == value.len() => Some((name.to_string(), r)),
        _ => None,
    }
}

/// Exit statuses the line prints itself, by segment index: `cargo test;
/// echo "EXIT=$?"`, `npm test | tail; echo "X=${PIPESTATUS[0]}"`, or
/// `npm test > log; T=$?; ...; echo "TEST=$T"`, the value read back from
/// the output after the text the echo puts before it. Models wrap their
/// test runs this way all the time, and a wrapped run used to count as
/// nothing: every subagent of a benchmark run was told it had run nothing.
fn echoed_statuses(segs: &[Segment], output: &str) -> HashMap<usize, i64> {
    let mut out = HashMap::new();
    if output.is_empty() || segs.iter().any(|s| s.next == Some("&")) {
        return out;
    }
    // A variable that saved a status, and the last command before it.
    let mut saved: HashMap<String, (usize, StatusRef)> = HashMap::new();
    for k in 1..segs.len() {
        if segs[k - 1].next != Some(";") {
            continue;
        }
        if let Some((name, r)) = status_assignment(&segs[k].raw) {
            saved.insert(name, (k - 1, r));
            continue;
        }
        if segs[k].tokens.first().map(String::as_str) != Some("echo") {
            continue;
        }
        let text: String = segs[k]
            .raw
            .split_once(char::is_whitespace)
            .map_or("", |(_, args)| args)
            .chars()
            .filter(|c| *c != '"')
            .collect();
        let mut prefix_start = 0;
        let mut at = 0;
        while at < text.len() {
            let rest = &text[at..];
            let found = status_ref(rest)
                .map(|(r, len)| (k - 1, r, len))
                .or_else(|| saved_ref(rest, &saved));
            let Some((end, r, len)) = found else {
                at += rest.chars().next().map_or(1, char::len_utf8);
                continue;
            };
            if let Some(code) = printed_value(output, &text[prefix_start..at]) {
                for (i, c) in resolve_status(segs, end, r, code) {
                    out.insert(i, c);
                }
            }
            at += len;
            prefix_start = at;
        }
    }
    out
}

/// `$T` or `${T}` at the start of `s`, for a variable that saved a status.
fn saved_ref(
    s: &str,
    saved: &HashMap<String, (usize, StatusRef)>,
) -> Option<(usize, StatusRef, usize)> {
    let rest = s.strip_prefix('$')?;
    let (name, len) = match rest.strip_prefix('{') {
        Some(inner) => {
            let close = inner.find('}')?;
            (&inner[..close], close + 3)
        }
        None => {
            let n = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            (&rest[..n], n + 1)
        }
    };
    let (end, r) = saved.get(name)?;
    Some((*end, *r, len))
}

/// The number the output shows right after `prefix` (`EXIT=` -> `EXIT=0`),
/// its last occurrence. A prefix without a letter (`echo $?`, `= $?`) could
/// match anything and reads nothing.
fn printed_value(output: &str, prefix: &str) -> Option<i64> {
    let prefix = prefix.trim_start();
    let word = prefix.rsplit(char::is_whitespace).next().unwrap_or(prefix);
    let prefix = if word.chars().any(char::is_alphabetic) {
        word
    } else {
        prefix
    };
    if !prefix.chars().any(char::is_alphabetic) {
        return None;
    }
    output.rmatch_indices(prefix).find_map(|(i, _)| {
        let after = output[i + prefix.len()..].trim_start_matches(' ');
        let n = after
            .char_indices()
            .take_while(|(j, c)| c.is_ascii_digit() || (*j == 0 && *c == '-'))
            .count();
        after[..n].parse().ok()
    })
}

/// The commands a status speaks for. `$?` after `cd app && cargo test` is
/// 0 only when both passed; after a pipe it is the filter's, so it says
/// nothing about the test. `${PIPESTATUS[j]}` names one command.
fn resolve_status(segs: &[Segment], end: usize, r: StatusRef, code: i64) -> Vec<(usize, i64)> {
    let mut start = end;
    while start > 0 && segs[start - 1].next != Some(";") {
        start -= 1;
    }
    match r {
        StatusRef::Last => {
            let ops: Vec<&str> = segs[start..end].iter().filter_map(|s| s.next).collect();
            if ops.iter().all(|o| *o == "&&") {
                if code == 0 {
                    (start..=end).map(|i| (i, 0)).collect()
                } else if ops.is_empty() {
                    vec![(end, code)]
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            }
        }
        StatusRef::Pipe(j) => {
            let mut pipe = end;
            while pipe > start && segs[pipe - 1].next == Some("|") {
                pipe -= 1;
            }
            if pipe + j <= end {
                vec![(pipe + j, code)]
            } else {
                Vec::new()
            }
        }
    }
}

/// Programs that only reshape what comes through a pipe.
const FILTERS: &[&str] = &[
    "grep",
    "egrep",
    "fgrep",
    "rg",
    "tail",
    "head",
    "sed",
    "awk",
    "cut",
    "sort",
    "uniq",
    "tee",
    "cat",
    "findstr",
    "select-string",
    "select-object",
    "out-string",
    "more",
    "less",
];

/// Commands behind an output filter (`cargo test 2>&1 | tail -30`) whose
/// runner printed its own passing summary, with no failure anywhere in the
/// output. The pipe hides the exit status, but the summary is the evidence
/// the model read; a filter that cut the summary away proves nothing.
fn filtered_passes(segs: &[Segment], output: &str, echoed: &HashMap<usize, i64>) -> Vec<usize> {
    let mut out = Vec::new();
    if output.is_empty() || segs.iter().any(|s| s.next == Some("&")) {
        return out;
    }
    let clean = strip_ansi(output);
    for i in 0..segs.len() {
        let starts_pipe = segs[i].next == Some("|") && (i == 0 || segs[i - 1].next != Some("|"));
        if !starts_pipe || echoed.contains_key(&i) {
            continue;
        }
        let mut j = i + 1;
        let mut only_filters = true;
        while j < segs.len() {
            let first = segs[j].tokens.first().map(String::as_str).unwrap_or("");
            only_filters &= FILTERS.contains(&first);
            if segs[j].next != Some("|") {
                break;
            }
            j += 1;
        }
        let runs_tests = segs[i].tokens.iter().any(|t| {
            matches!(
                t.as_str(),
                "test" | "tests" | "pytest" | "vitest" | "jest" | "nextest"
            )
        });
        if only_filters && runner_summary(&clean, runs_tests) == Some(true) {
            out.push(i);
        }
    }
    out
}

/// What a test runner or build tool says about the run: `Some(false)` on a
/// failure line, `Some(true)` on its passing summary, `None` without either.
/// A test run needs a test summary: a build's "Finished" line comes before
/// the tests, so a `| head` that cut them proves nothing.
fn runner_summary(output: &str, tests: bool) -> Option<bool> {
    let mut pass = false;
    for line in output.lines() {
        let t = line.trim();
        let lower = t.to_ascii_lowercase();
        if t.starts_with("test result: FAILED")
            || t.starts_with("error[")
            || t.starts_with("error:")
            || t.starts_with("FAIL")
            || lower.starts_with("npm err")
            || failed_count(&lower)
        {
            return Some(false);
        }
        let test_pass = t.starts_with("test result: ok.")
            || ((lower.starts_with("tests") || lower.starts_with("test files"))
                && lower.contains(" passed"))
            || (t.starts_with('=') && lower.contains(" passed"))
            || t.starts_with("ok  ")
            || t.starts_with("ok\t")
            || t == "PASS";
        let build_pass = t.starts_with("Finished ") || t.starts_with("✓ built in");
        if test_pass || (!tests && build_pass) {
            pass = true;
        }
    }
    pass.then_some(true)
}

/// "2 failed", "1 failed" (pytest, vitest, jest), but not "0 failed".
fn failed_count(lower: &str) -> bool {
    let words: Vec<&str> = lower
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '|' | '(' | ';'))
        .filter(|w| !w.is_empty())
        .collect();
    words
        .windows(2)
        .any(|w| w[1].starts_with("failed") && w[0].parse::<u64>().is_ok_and(|n| n > 0))
}

/// The output without terminal color codes (`ESC[...m`).
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for d in chars.by_ref() {
                if d.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Programs that run or check a file named in their arguments: `sh -n x.sh`,
/// `shellcheck x.sh`, `python export.py`, `nft -c -f x.nft`.
const CHECKERS: &[&str] = &[
    "shellcheck",
    "shfmt",
    "nft",
    "tsc",
    "vue-tsc",
    "svelte-check",
    "biome",
    "eslint",
    "ruff",
    "mypy",
    "basedpyright",
    "bandit",
    "staticcheck",
    "pyflakes",
    "flake8",
    "black",
    "prettier",
    "gofmt",
    "rustfmt",
    "yamllint",
    "jq",
    "systemd-analyze",
    "php",
    "lua",
    "luac",
];

/// Edited files that one successful command of `line` ran or checked
/// directly: the file is the program itself, or an argument of an
/// interpreter or checker. Unlike [`is_verification`] this holds when the
/// project declares commands too: `sh -n deploy/install.sh` checks that
/// script even in a Go repository, and the nudge kept asking for it.
pub(crate) fn checked_files(line: &str, exit: i64, edited: &[String]) -> Vec<String> {
    if exit != 0 || edited.is_empty() {
        return Vec::new();
    }
    let vars = assignments(line);
    let native_cmd =
        zerith_core::shellparse::Dialect::NATIVE() == zerith_core::shellparse::Dialect::Cmd;
    let (line, cmd) = unwrap_shell(line, native_cmd);
    let segs = segments_in(&line, cmd);
    let mut out: Vec<String> = Vec::new();
    for (i, s) in segs.iter().enumerate() {
        if !attributable(&segs, i, exit) {
            continue;
        }
        let Some(first) = s.tokens.first() else {
            continue;
        };
        // `SC=/c/.../shellcheck.exe; "$SC" x.sh` (the first word arrives
        // lowercased, so names compare without case)
        let program = first
            .strip_prefix('$')
            .map(|v| {
                v.trim_matches(|c| c == '{' || c == '}')
                    .to_ascii_lowercase()
            })
            .and_then(|v| vars.get(&v))
            .map_or_else(|| first.clone(), |p| program_name(p));
        let runs_edited = edited.iter().any(|e| same_file(first, e));
        if !runs_edited
            && !CHECKERS.contains(&program.as_str())
            && !INTERPRETERS.contains(&program.as_str())
        {
            continue;
        }
        for e in edited {
            if s.tokens.iter().any(|t| same_file(t, e)) && !out.contains(e) {
                out.push(e.clone());
            }
        }
    }
    out
}

/// `NAME=value` assignments anywhere in a shell line, quotes removed.
pub(crate) fn assignments(line: &str) -> HashMap<String, String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in line.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c.is_whitespace() || matches!(c, ';' | '&' | '|') => {
                if !cur.is_empty() {
                    words.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(c),
        }
    }
    words.push(cur);
    let mut vars = HashMap::new();
    for word in words {
        let Some((name, value)) = word.split_once('=') else {
            continue;
        };
        let ok = !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !name.chars().next().is_some_and(|c| c.is_ascii_digit());
        if ok && !value.is_empty() {
            vars.insert(name.to_ascii_lowercase(), value.to_string());
        }
    }
    vars
}

/// `C:/tools/shellcheck.exe` → `shellcheck`.
fn program_name(path: &str) -> String {
    let p = path.replace('\\', "/");
    let name = p.rsplit('/').next().unwrap_or(&p).to_ascii_lowercase();
    [".exe", ".cmd", ".bat"]
        .iter()
        .find_map(|e| name.strip_suffix(e).map(str::to_string))
        .unwrap_or(name)
}

/// Whether a command argument names `edited`: the same path, or one is a
/// suffix of the other at a `/`. Git Bash spells `D:\x` as `/d/x`; Windows
/// paths compare without case. A bare word without `.` or `/` never matches.
fn same_file(arg: &str, edited: &str) -> bool {
    let norm = |s: &str| {
        let s = s
            .trim_start_matches("./")
            .replace('\\', "/")
            .to_ascii_lowercase();
        let b = s.as_bytes();
        if b.len() > 2 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b'/' {
            format!("{}:{}", b[1] as char, &s[2..])
        } else {
            s
        }
    };
    let (a, e) = (norm(arg), norm(edited));
    if a.len() < 3 || !(a.contains('.') || a.contains('/')) || a.starts_with('-') {
        return false;
    }
    e == a || e.ends_with(&format!("/{a}")) || a.ends_with(&format!("/{e}"))
}

/// The command inside `cmd /c "..."`, `powershell -Command "..."` or
/// `bash -c '...'`, and whether it is read in cmd's grammar (a single `&`
/// sequences). Anything else is returned as is, in the `cmd_default` grammar.
fn unwrap_shell(line: &str, cmd_default: bool) -> (String, bool) {
    const CMD: &[&str] = &[
        "cmd /c ",
        "cmd.exe /c ",
        "cmd /s /c ",
        "cmd.exe /s /c ",
        "cmd /k ",
        "powershell -command ",
        "powershell.exe -command ",
        "powershell -noprofile -command ",
        "powershell.exe -noprofile -command ",
        "powershell -c ",
        "pwsh -command ",
        "pwsh -noprofile -command ",
        "pwsh -c ",
    ];
    const SH: &[&str] = &["bash -c ", "bash -lc ", "sh -c ", "bash.exe -c "];
    let t = line.trim();
    let lower = t.to_ascii_lowercase();
    for (prefixes, cmd) in [(CMD, true), (SH, false)] {
        if let Some(p) = prefixes.iter().find(|p| lower.starts_with(**p)) {
            let rest = t[p.len()..].trim();
            let rest = ['"', '\'']
                .iter()
                .find_map(|q| rest.strip_prefix(*q).and_then(|r| r.strip_suffix(*q)))
                .unwrap_or(rest);
            return unwrap_shell(rest, cmd);
        }
    }
    (t.to_string(), cmd_default)
}

/// The exit status a `shell` result reports on its first line (`exit N`).
pub(crate) fn exit_of(output: &str) -> Option<i64> {
    output
        .lines()
        .next()?
        .trim()
        .strip_prefix("exit ")?
        .trim()
        .parse()
        .ok()
}

/// Extracts the inline `verify_cmd` exit code appended by `multi_edit`
/// (`[verificação: <cmd> (exit N)]`).
pub(crate) fn multi_edit_verification_exit(cmd: &str, output: &str) -> Option<i64> {
    let prefix = format!("[verificação: {} (exit ", cmd.trim());
    output.lines().find_map(|l| {
        let rest = l.trim().strip_prefix(&prefix)?;
        let code = rest.strip_suffix(")]")?;
        code.trim().parse().ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmd_ampersand_sequences_and_wrappers_are_unwrapped() {
        // In cmd, `&` runs the next command after the first; the test result
        // is the line's own.
        let s = segments_in("cd app & npm test", true);
        assert_eq!(s[0].next, Some(";"));
        assert!(attributable(&s, 1, 0));
        // In sh it is a background job: nothing is attributable.
        assert!(!attributable(&segments("cd app & npm test"), 1, 0));
        assert_eq!(
            unwrap_shell("cmd /c \"cd app & npm test\"", false),
            ("cd app & npm test".to_string(), true)
        );
        assert_eq!(
            unwrap_shell("bash -c 'cd app && cargo test'", true),
            ("cd app && cargo test".to_string(), false)
        );
        let project = cmds(&["npm test"]);
        assert!(is_verification(
            "cmd /c \"cd app & npm test\"",
            0,
            "",
            &project,
            &[]
        ));
    }

    fn cmds(list: &[&str]) -> Vec<Vec<String>> {
        list.iter().map(|c| tokens(c)).collect()
    }

    #[test]
    fn affected_tests_point_at_the_nearest_package() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        let w = |p: &str, s: &str| {
            let f = r.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, s).unwrap();
        };
        w("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n");
        w(
            "crates/net/Cargo.toml",
            "[package]\nname = \"zerith-net\"\n",
        );
        w("crates/net/src/lib.rs", "");
        w("crates/net/src/a.rs", "");
        w("svc/go.mod", "module x\n");
        w("svc/bgp/peer.go", "");
        w("py/pyproject.toml", "");
        w("py/tests/test_calc.py", "");
        w("py/calc.py", "");
        w("web/package.json", r#"{"scripts":{"test":"vitest"}}"#);
        w("web/src/x.ts", "");
        // A frontend without a test script inside a crate: nothing, not cargo.
        w(
            "crates/net/ui/package.json",
            r#"{"scripts":{"build":"vite build"}}"#,
        );
        w("crates/net/ui/src/App.tsx", "");
        w("README.md", "");
        let got = affected_tests(
            r,
            &[
                "crates/net/src/lib.rs".into(),
                "crates/net/src/a.rs".into(),
                "svc/bgp/peer.go".into(),
                "py/calc.py".into(),
                "README.md".into(),
                "crates/net/ui/src/App.tsx".into(),
            ],
        );
        assert_eq!(
            got,
            [
                "cargo test -p zerith-net",
                "cd svc && go test ./bgp/...",
                "cd py && pytest tests"
            ]
        );
        assert_eq!(
            affected_tests(r, &["py/tests/test_calc.py".into(), "web/src/x.ts".into()]),
            ["cd py && pytest tests/test_calc.py", "cd web && npm test"]
        );
    }

    #[test]
    fn project_commands_count_and_lookalikes_do_not() {
        let p = cmds(&["cargo test", "npm run test", "pytest"]);
        let ok = |l: &str| is_verification(l, 0, "", &p, &[]);
        assert!(ok("cargo test -q -p x"));
        assert!(ok("cd crates/x && cargo test"));
        assert!(ok("RUST_LOG=1 timeout 300 cargo test"));
        assert!(ok("npm.cmd run test"));
        assert!(ok("pytest tests/test_calc.py -x"));
        // The old keyword list said yes to all of these.
        assert!(!ok("cat test.log"));
        assert!(!ok("grep -r test src"));
        assert!(!ok("cargo test | tail -5"), "a pipe hides the status");
        assert!(!ok("cargo test || true"));
        assert!(!ok("cargo test & echo"));
        assert!(!ok("cargo test; echo feito"), "the status is echo's");
        assert!(!is_verification("cargo test", 101, "", &p, &[]), "failed");
        assert!(!ok("echo 'cargo test'"));
    }

    #[test]
    fn without_project_commands_only_tests_or_edited_scripts_count() {
        let edited = vec!["app/calc.py".to_string()];
        let ok = |l: &str| is_verification(l, 0, "", &[], &edited);
        assert!(ok("python app/calc.py"));
        assert!(ok("python3 -u tests/test_calc.py"));
        assert!(ok("node calc.test.js"));
        assert!(ok("go test ./..."));
        assert!(!ok("python outro.py"), "a script the turn did not touch");
        assert!(!ok("python -c 'print(1)'"));
        assert!(!ok("ls"));
    }

    #[test]
    fn checking_an_edited_script_counts_for_it_even_in_a_project() {
        // A Go repository, deploy scripts edited and checked
        // with `sh -n`, `python` and shellcheck, and the nudge still fired.
        let root = "D:\\PROJETOS TESTE\\SAMPLE-APP";
        let edited: Vec<String> = [
            "deploy\\linux\\install.sh",
            ".local-run\\export-data.py",
            "deploy\\alpine\\create-vm.sh",
            "server\\internal\\api\\server.go",
        ]
        .iter()
        .map(|p| format!("{root}\\{p}"))
        .collect();
        let line = "cd \"/d/PROJETOS TESTE/SAMPLE-APP\" && cp dist/x deploy/linux/x && python .local-run/export-data.py && sh -n deploy/linux/install.sh";
        let got = checked_files(line, 0, &edited);
        assert_eq!(got, vec![edited[1].clone(), edited[0].clone()]);
        let sc = "SC=/c/Users/J/AppData/Roaming/Python/Scripts/shellcheck.exe; cd \"/d/PROJETOS TESTE/SAMPLE-APP/deploy/alpine\" && \"$SC\" -s bash create-vm.sh";
        assert_eq!(checked_files(sc, 0, &edited), vec![edited[2].clone()]);
        // Copying, failing, or a Go file nobody ran: no credit.
        assert!(checked_files("cp deploy/linux/install.sh /tmp/", 0, &edited).is_empty());
        assert!(checked_files("sh -n deploy/linux/install.sh", 2, &edited).is_empty());
        assert!(checked_files("sh -n deploy/linux/install.sh | tail", 0, &edited).is_empty());
        assert!(checked_files("cat server/internal/api/server.go", 0, &edited).is_empty());
    }

    #[test]
    fn a_bare_script_name_matches_the_bare_edited_path() {
        let edited = vec!["calc.py".to_string()];
        assert!(is_verification("python calc.py", 0, "", &[], &edited));
    }

    #[test]
    fn backend_security_and_quality_commands_are_detected() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
        std::fs::write(d.path().join("go.mod"), "module x\n").unwrap();
        std::fs::write(d.path().join("pyproject.toml"), "[project]\nname=\"x\"\n").unwrap();
        let mut out = Vec::new();
        collect_commands_at(d.path(), &mut out);
        for cmd in [
            "cargo audit",
            "cargo deny check",
            "govulncheck",
            "staticcheck",
            "gosec",
            "basedpyright",
            "bandit",
            "pip-audit",
            "osv-scanner",
            "trivy fs",
        ] {
            assert!(out.iter().any(|c| c == cmd), "missing {cmd} in {out:?}");
        }
        let p = project_commands(d.path());
        assert!(is_verification("go test -race ./...", 0, "", &p, &[]));
        assert!(is_verification("govulncheck ./...", 0, "", &p, &[]));
        assert!(is_verification("cargo audit", 0, "", &p, &[]));
        assert!(is_verification("bandit -r src/", 0, "", &p, &[]));
        assert!(is_verification("osv-scanner scan -r .", 0, "", &p, &[]));
        assert!(is_verification("trivy fs .", 0, "", &p, &[]));
    }

    #[test]
    fn frontend_modern_commands_are_detected() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("package.json"),
            r#"{"dependencies":{"next":"15","vue":"3"},"devDependencies":{"@tauri-apps/cli":"2"}}"#,
        )
        .unwrap();
        std::fs::write(d.path().join("pnpm-lock.yaml"), "").unwrap();
        let mut out = Vec::new();
        collect_commands_at(d.path(), &mut out);
        for cmd in [
            "npx biome check",
            "npx eslint",
            "npx playwright test",
            "pnpm audit",
            "npx next build",
            "npx vue-tsc",
            "npx tauri build",
            "pnpm run tauri build",
        ] {
            assert!(out.iter().any(|c| c == cmd), "missing {cmd} in {out:?}");
        }
        let p = project_commands(d.path());
        assert!(is_verification("npx vue-tsc --noEmit", 0, "", &p, &[]));
        assert!(is_verification("npx next build", 0, "", &p, &[]));
        assert!(is_verification("pnpm audit", 0, "", &p, &[]));
    }

    /// The wrappers every subagent of the 2026-12-08 benchmark used; each
    /// one was told at the end that it had run nothing.
    #[test]
    fn a_status_the_line_prints_itself_counts() {
        let p = cmds(&["cargo test", "npm test", "npm run build", "cargo clippy"]);
        let ok = |line: &str, out: &str| is_verification(line, 0, out, &p, &[]);

        // `cmd; echo "X=$?"`: the echo's own exit is the shell's.
        let line = r#"cd "D:/app/src-tauri" && cargo test 2>&1; echo "CARGO_TEST_EXIT=$?""#;
        assert!(ok(
            line,
            "exit 0\ntest result: ok. 42 passed\nCARGO_TEST_EXIT=0"
        ));
        assert!(!ok(
            line,
            "exit 0\ntest result: FAILED\nCARGO_TEST_EXIT=101"
        ));
        assert!(
            !ok(line, "exit 0\nsem o status impresso"),
            "no value, no proof"
        );

        // `$?` after a pipe is the filter's: only PIPESTATUS names the test.
        let line = r#"cargo test 2>&1 | grep -E "^(running|test result)"; echo "TEST_EXIT=${PIPESTATUS[0]}""#;
        assert!(ok(line, "exit 0\ntest result: ok. 42 passed\nTEST_EXIT=0"));
        assert!(!ok(line, "exit 0\nTEST_EXIT=101"));
        let line = r#"cargo test 2>&1 | grep "^test result"; echo "EXIT=$?""#;
        assert!(!ok(line, "exit 0\nEXIT=0"), "grep's status says nothing");

        // A status saved in a variable and echoed later.
        let line = r#"npm test > .shots/test.log 2>&1; T=$?; npm run build > .shots/build.log 2>&1; B=$?; echo "TEST_EXIT=$T BUILD_EXIT=$B"; tail -6 .shots/test.log"#;
        assert!(ok(
            line,
            "exit 0\nTEST_EXIT=0 BUILD_EXIT=0\n Tests 30 passed"
        ));
        assert!(
            ok(line, "exit 0\nTEST_EXIT=1 BUILD_EXIT=0"),
            "the build passed on its own"
        );
        assert!(!ok(line, "exit 0\nTEST_EXIT=1 BUILD_EXIT=2"));
        // `cmd; T=$?` alone: the shell's 0 is the assignment's, not the test's.
        assert!(!ok("npm test; T=$?", "exit 0\nFAIL src/a.test.ts"));

        // A bare `echo $?` could match any number in the output.
        assert!(!ok("cargo test; echo $?", "exit 0\n0"));
        // An `&&` chain: 0 only when every command passed.
        assert!(ok("cd app && npm test; echo \"rc=$?\"", "exit 0\nrc=0"));
        // A background job's status is not the line's.
        assert!(!ok("cargo test & echo \"EXIT=$?\"", "exit 0\nEXIT=0"));
    }

    #[test]
    fn a_filtered_run_counts_on_the_runners_own_summary() {
        let p = cmds(&["cargo test", "npm test", "cargo build", "npm run build"]);
        let ok = |line: &str, out: &str| is_verification(line, 0, out, &p, &[]);

        let line = "cd app && cargo test 2>&1 | tail -45";
        assert!(ok(line, "exit 0\ntest result: ok. 42 passed; 0 failed"));
        assert!(!ok(
            line,
            "exit 0\ntest result: ok. 3 passed\ntest result: FAILED. 1 failed"
        ));
        assert!(!ok(line, "exit 0\nerror[E0425]: cannot find value `x`"));
        // `| head` that cut the tests away: compiling is not testing.
        assert!(!ok(
            "cargo test 2>&1 | head -3",
            "exit 0\n    Finished `test` profile"
        ));
        // vitest, colored, behind a filter.
        assert!(ok(
            "npm test 2>&1 | tail -5",
            "exit 0\n\u{1b}[2m Test Files \u{1b}[22m 5 passed (5)\n      Tests  30 passed (30)"
        ));
        assert!(!ok(
            "npm test 2>&1 | tail -5",
            "exit 0\n      Tests  2 failed | 28 passed (30)"
        ));
        // A build behind a filter: its own finish line.
        assert!(ok(
            "cargo build 2>&1 | tail -3",
            "exit 0\n    Finished `dev` profile [unoptimized]"
        ));
        assert!(ok("npm run build | tail -2", "exit 0\n✓ built in 2.31s"));
        // Not a filter: the summary may be someone else's.
        assert!(!ok(
            "cargo test | python judge.py",
            "exit 0\ntest result: ok."
        ));
    }

    #[test]
    fn segments_and_status_attribution() {
        let s = segments("cd a && cargo test; echo x | grep y");
        assert_eq!(s.len(), 4);
        assert_eq!(s[1].next, Some(";"));
        assert!(!attributable(&s, 1, 0));
        assert!(attributable(&segments("cd a && cargo test"), 1, 0));
        assert!(
            !attributable(&segments("cd a && cargo test"), 1, 1),
            "a failed chain proves nothing"
        );
        assert_eq!(exit_of("exit 0\nok"), Some(0));
        assert_eq!(exit_of("exit 101\n"), Some(101));
        assert_eq!(exit_of("sem cabeçalho"), None);
    }

    #[test]
    fn project_detection_reads_the_manifests() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("package.json"),
            r#"{"scripts":{"test":"vitest","dev":"vite"}}"#,
        )
        .unwrap();
        std::fs::write(d.path().join("pnpm-lock.yaml"), "").unwrap();
        std::fs::write(d.path().join("Makefile"), "check:\n\tgo vet\n").unwrap();
        let c = project_commands(d.path());
        assert!(c.contains(&tokens("pnpm run test")) && c.contains(&tokens("pnpm test")));
        assert!(!c.contains(&tokens("pnpm run dev")));
        assert!(c.contains(&tokens("make check")));
        assert_eq!(project_root(d.path()).as_deref(), Some(d.path()));
        // A folder without a manifest is not a project, even inside one.
        let sub = d.path().join("rascunho");
        std::fs::create_dir_all(&sub).unwrap();
        assert_eq!(project_root(&sub), None);
    }

    #[test]
    fn monorepo_subprojects_and_direct_test_scripts_count_as_verification() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("Cargo.toml"), "[workspace]\n").unwrap();
        let fe = d.path().join("crates/app/frontend");
        std::fs::create_dir_all(&fe).unwrap();
        std::fs::write(
            fe.join("package.json"),
            r#"{"scripts":{"build":"vite build","lint":"eslint ."}}"#,
        )
        .unwrap();
        std::fs::write(fe.join("tsconfig.json"), "{}").unwrap();

        let p = project_commands(d.path());
        assert!(is_verification("cargo test -p zerith-core", 0, "", &p, &[]));
        assert!(is_verification(
            "cd crates/app/frontend && npm run build",
            0,
            "",
            &p,
            &[]
        ));
        assert!(is_verification(
            "cd crates/app/frontend && tsc --noEmit",
            0,
            "",
            &p,
            &[]
        ));
        // Direct test files count even when a project manifest is present.
        assert!(is_verification(
            "node --experimental-strip-types src/lib/accountModels.check.ts",
            0,
            "",
            &p,
            &[]
        ));
        assert!(is_verification(
            "python tests/test_parks_gui.py",
            0,
            "",
            &p,
            &[]
        ));
        // Still rejects piped test runs (pipe hides exit status).
        assert!(!is_verification(
            "python tests/test_parks_gui.py | tail -25",
            0,
            "",
            &p,
            &[]
        ));
    }

    #[test]
    fn multi_edit_verification_exit_parses_inline_status() {
        let out = "1 edição atômica\n\n[verificação: python -m unittest (exit 0)]\nexit 0\nOK";
        assert_eq!(
            multi_edit_verification_exit("python -m unittest", out),
            Some(0)
        );
        let fail = "1 edição atômica\n\n[verificação: python -m unittest (exit 2)]\nFAILED";
        assert_eq!(
            multi_edit_verification_exit("python -m unittest", fail),
            Some(2)
        );
        assert_eq!(multi_edit_verification_exit("pytest", out), None);
    }
}
