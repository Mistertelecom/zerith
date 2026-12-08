//! Did the turn check the code it edited? Not by keywords ("test" anywhere
//! in a command matched `cat test.log`, and `python app.py` passed for a
//! test): after Hermes Agent's verification ledger (MIT), a command counts
//! only when
//!
//! 1. it is one of the project's own verification commands, detected from
//!    its files (`cargo test`, `npm run test`, `pytest`, `make check`...), or,
//!    when the project declares none, it runs a file the turn just edited or a
//!    test file;
//! 2. its exit status is that command's own (last of a `;` list, an `&&`
//!    chain that succeeded; never behind `|`, `||` or `&`);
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
        let scripts: Vec<String> = serde_json::from_str::<serde_json::Value>(&read("package.json"))
            .ok()
            .and_then(|v| {
                v["scripts"]
                    .as_object()
                    .map(|o| o.keys().cloned().collect())
            })
            .unwrap_or_default();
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
            ]
            .map(String::from),
        );
        if has("tsconfig.json") {
            out.push("npx tsc".into());
            out.push("tsc".into());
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
            ]
            .map(String::from),
        );
    }
    if has("go.mod") {
        out.extend(["go test", "go build", "go vet"].map(String::from));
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
        if !t.is_empty() {
            out.push(Segment { tokens: t, next });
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
    project: &[Vec<String>],
    edited: &[String],
) -> bool {
    if exit != 0 {
        return false;
    }
    let allow_edited = project.is_empty();
    let native_cmd =
        zerith_core::shellparse::Dialect::NATIVE() == zerith_core::shellparse::Dialect::Cmd;
    let (line, cmd) = unwrap_shell(line, native_cmd);
    let segs = segments_in(&line, cmd);
    segs.iter().enumerate().any(|(i, s)| {
        if !attributable(&segs, i, exit) {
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

/// Programs that run or check a file named in their arguments: `sh -n x.sh`,
/// `shellcheck x.sh`, `python export.py`, `nft -c -f x.nft`.
const CHECKERS: &[&str] = &[
    "shellcheck",
    "shfmt",
    "nft",
    "tsc",
    "eslint",
    "ruff",
    "mypy",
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
fn assignments(line: &str) -> HashMap<String, String> {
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
        let ok = |l: &str| is_verification(l, 0, &p, &[]);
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
        assert!(!is_verification("cargo test", 101, &p, &[]), "failed");
        assert!(!ok("echo 'cargo test'"));
    }

    #[test]
    fn without_project_commands_only_tests_or_edited_scripts_count() {
        let edited = vec!["app/calc.py".to_string()];
        let ok = |l: &str| is_verification(l, 0, &[], &edited);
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
        // SAMPLE-APP: a Go repository, deploy scripts edited and checked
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
        assert!(is_verification("python calc.py", 0, &[], &edited));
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
        assert!(is_verification("cargo test -p zerith-core", 0, &p, &[]));
        assert!(is_verification(
            "cd crates/app/frontend && npm run build",
            0,
            &p,
            &[]
        ));
        assert!(is_verification(
            "cd crates/app/frontend && tsc --noEmit",
            0,
            &p,
            &[]
        ));
        // Direct test files count even when a project manifest is present.
        assert!(is_verification(
            "node --experimental-strip-types src/lib/accountModels.check.ts",
            0,
            &p,
            &[]
        ));
        assert!(is_verification(
            "python tests/test_parks_gui.py",
            0,
            &p,
            &[]
        ));
        // Still rejects piped test runs (pipe hides exit status).
        assert!(!is_verification(
            "python tests/test_parks_gui.py | tail -25",
            0,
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
