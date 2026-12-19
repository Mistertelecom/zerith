//! Diagnóstico depois de gravar: roda um verificador rápido de linha de
//! comando no arquivo antes e depois da edição e devolve só os erros que a
//! edição criou. Erro que já existia não volta para o modelo como se fosse
//! dele.
//!
//! Ideias de: Hermes `tools/file_operations_lint.py` (`_check_lint_delta`,
//! MIT: só os erros novos, o "antes" sem lint conta como limpo) e opencode
//! v1.19.6 `lsp/diagnostic.ts` + `tool/edit.ts` (MIT: só erros, no máximo 20
//! por arquivo). A doc do opencode recomenda CLI em vez de LSP para isso.
//!
//! Os dois lados rodam numa cópia em pasta temporária com o mesmo nome de
//! arquivo: saída simétrica, nada (`.pyc`, `.ruff_cache`) cai no workspace.
//! `.rs`, `.ts`, `.go` e C/C++ não têm verificador rápido (compilador
//! inteiro por arquivo é lento; tipos são do LSP aquecido e do
//! verify-on-stop). Para eles, e quando o verificador da extensão não está
//! instalado, a gramática tree-sitter acusa só sintaxe, dentro do processo.
//! ponytail: a comparação ignora números (linha mudou de lugar = mesmo erro);
//! dois erros de mesma mensagem trocados de lugar passam como velhos. Mapa
//! de deslocamento de linhas entra se isso aparecer na prática.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use regex::Regex;

const MAX_ERRORS: usize = 20;
const BUDGET: Duration = Duration::from_secs(10);
const PREFIX: &str = "[diagnóstico após gravar]";

#[derive(Debug, Clone, PartialEq)]
struct Diag {
    line: u32,
    msg: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Checker {
    Python,
    Ruff,
    Bash,
    ShellCheck,
    Node,
    Pwsh,
}

/// Em ordem: o primeiro que acusa algo encerra (sintaxe antes de lint, sem
/// o mesmo erro de sintaxe repetido por dois verificadores). Para Python,
/// `ruff` já verifica sintaxe (`E9`) e nomes indefinidos (`F82`) em um único
/// processo nativo; `python` só entra como fallback se `ruff` não estiver instalado.
fn checkers(path: &Path) -> &'static [Checker] {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "py" => &[Checker::Ruff, Checker::Python],
        "sh" | "bash" => &[Checker::Bash, Checker::ShellCheck],
        "js" | "mjs" | "cjs" => &[Checker::Node],
        "ps1" | "psm1" => &[Checker::Pwsh],
        _ => &[],
    }
}

// `compile()` em vez de `python -m py_compile`: mesma checagem de sintaxe sem gravar `.pyc`,
// seguida de análise léxica de escopos via `ast` + `builtins` para pegar `NameError` (`F821`)
// mesmo quando `ruff` não está instalado.
const PY_SCRIPT: &str = r#"import ast, builtins, sys
p = sys.argv[1]
src = open(p, 'rb').read()
try:
    compile(src, p, 'exec', dont_inherit=True)
except SyntaxError as e:
    print(f'{e.lineno or 1}: {type(e).__name__}: {e.msg}')
    sys.exit(0)
tree = ast.parse(src, filename=p)
for n in ast.walk(tree):
    if isinstance(n, ast.ImportFrom) and any(a.name == '*' for a in n.names):
        sys.exit(0)
BUILTINS = set(dir(builtins)) | {'__file__', '__name__', '__doc__', '__package__', '__spec__', '__loader__', '__cached__', '__builtins__', '__annotations__'}
TYPE_ALIAS_T = getattr(ast, 'TypeAlias', None)
TRY_STAR_T = getattr(ast, 'TryStar', None)
MATCH_T = getattr(ast, 'Match', None)
def target_names(t, out):
    if isinstance(t, ast.Name):
        out.add(t.id)
    elif isinstance(t, (ast.Tuple, ast.List)):
        for e in t.elts:
            target_names(e, out)
    elif isinstance(t, ast.Starred):
        target_names(t.value, out)
def pattern_names(pat, out):
    if isinstance(pat, ast.MatchAs):
        if pat.name:
            out.add(pat.name)
        if pat.pattern:
            pattern_names(pat.pattern, out)
    elif isinstance(pat, ast.MatchStar):
        if pat.name:
            out.add(pat.name)
    elif isinstance(pat, ast.MatchSequence):
        for p2 in pat.patterns:
            pattern_names(p2, out)
    elif isinstance(pat, ast.MatchMapping):
        if pat.rest:
            out.add(pat.rest)
        for p2 in pat.patterns:
            pattern_names(p2, out)
    elif isinstance(pat, ast.MatchClass):
        for p2 in pat.patterns:
            pattern_names(p2, out)
        for p2 in pat.kwd_patterns:
            pattern_names(p2, out)
    elif isinstance(pat, ast.MatchOr):
        for p2 in pat.patterns:
            pattern_names(p2, out)
def collect_walrus(node, out):
    for child in ast.iter_child_nodes(node):
        if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef, ast.Lambda)):
            continue
        if isinstance(child, ast.NamedExpr):
            out.add(child.target.id)
        collect_walrus(child, out)
def is_type_checking_test(test):
    return (isinstance(test, ast.Name) and test.id == 'TYPE_CHECKING') or (isinstance(test, ast.Attribute) and test.attr == 'TYPE_CHECKING')
def catches_name_error(handlers):
    for h in handlers:
        t = h.type
        if isinstance(t, ast.Name) and t.id == 'NameError':
            return True
        if isinstance(t, ast.Tuple) and any(isinstance(e, ast.Name) and e.id == 'NameError' for e in t.elts):
            return True
    return False
def collect_bindings(stmts, names, globals_set, is_module=False):
    for st in stmts:
        if isinstance(st, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            names.add(st.name)
            if is_module:
                for sub in ast.walk(st):
                    if isinstance(sub, ast.Global):
                        globals_set.update(sub.names)
        elif TYPE_ALIAS_T is not None and isinstance(st, TYPE_ALIAS_T):
            names.add(st.name.id)
        elif isinstance(st, ast.Import):
            for a in st.names:
                names.add(a.asname or a.name.split('.')[0])
        elif isinstance(st, ast.ImportFrom):
            for a in st.names:
                names.add(a.asname or a.name)
        elif isinstance(st, ast.Assign):
            for t in st.targets:
                target_names(t, names)
        elif isinstance(st, ast.AugAssign):
            target_names(st.target, names)
        elif isinstance(st, ast.AnnAssign):
            if st.value is not None or not isinstance(st.target, ast.Name):
                target_names(st.target, names)
            elif st.simple:
                names.add(st.target.id)
        elif isinstance(st, (ast.For, ast.AsyncFor)):
            target_names(st.target, names)
            collect_bindings(st.body, names, globals_set, is_module)
            collect_bindings(st.orelse, names, globals_set, is_module)
        elif isinstance(st, ast.While):
            collect_bindings(st.body, names, globals_set, is_module)
            collect_bindings(st.orelse, names, globals_set, is_module)
        elif isinstance(st, ast.If):
            collect_bindings(st.body, names, globals_set, is_module)
            collect_bindings(st.orelse, names, globals_set, is_module)
        elif isinstance(st, (ast.With, ast.AsyncWith)):
            for item in st.items:
                if item.optional_vars is not None:
                    target_names(item.optional_vars, names)
            collect_bindings(st.body, names, globals_set, is_module)
        elif isinstance(st, ast.Try) or (TRY_STAR_T is not None and isinstance(st, TRY_STAR_T)):
            collect_bindings(st.body, names, globals_set, is_module)
            for h in st.handlers:
                if h.name:
                    names.add(h.name)
                collect_bindings(h.body, names, globals_set, is_module)
            collect_bindings(st.orelse, names, globals_set, is_module)
            collect_bindings(st.finalbody, names, globals_set, is_module)
        elif MATCH_T is not None and isinstance(st, MATCH_T):
            for c in st.cases:
                pattern_names(c.pattern, names)
                collect_bindings(c.body, names, globals_set, is_module)
        elif isinstance(st, ast.Global):
            globals_set.update(st.names)
        if not isinstance(st, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            collect_walrus(st, names)
class Checker(ast.NodeVisitor):
    def __init__(self):
        self.scopes = []
        self.errors = []
        self.module_globals = set()
    def is_bound(self, name):
        if name in BUILTINS:
            return True
        for _, names in reversed(self.scopes):
            if name in names:
                return True
        return False
    def check_module(self, node):
        mod_names = set()
        collect_bindings(node.body, mod_names, self.module_globals, is_module=True)
        mod_names |= self.module_globals
        self.scopes.append(('module', mod_names))
        for st in node.body:
            self.visit(st)
        self.scopes.pop()
    def visit_Name(self, node):
        if isinstance(node.ctx, (ast.Load, ast.Del)) and not self.is_bound(node.id):
            self.errors.append((node.lineno, node.id))
    def visit_AnnAssign(self, node):
        if node.value is not None:
            self.visit(node.value)
        if not isinstance(node.target, ast.Name):
            self.visit(node.target)
    def visit_TypeAlias(self, node):
        pass
    def visit_If(self, node):
        self.visit(node.test)
        if not is_type_checking_test(node.test):
            for s in node.body:
                self.visit(s)
        for s in node.orelse:
            self.visit(s)
    def visit_Try(self, node):
        if not catches_name_error(node.handlers):
            for s in node.body:
                self.visit(s)
        for h in node.handlers:
            if h.type is not None:
                self.visit(h.type)
            for s in h.body:
                self.visit(s)
        for s in node.orelse:
            self.visit(s)
        for s in node.finalbody:
            self.visit(s)
    def visit_TryStar(self, node):
        self.visit_Try(node)
    def _arg_names(self, args):
        out = set()
        for a in list(args.posonlyargs) + list(args.args) + list(args.kwonlyargs):
            out.add(a.arg)
        if args.vararg:
            out.add(args.vararg.arg)
        if args.kwarg:
            out.add(args.kwarg.arg)
        return out
    def _visit_func(self, node):
        for d in node.decorator_list:
            self.visit(d)
        for d in node.args.defaults:
            self.visit(d)
        for d in node.args.kw_defaults:
            if d is not None:
                self.visit(d)
        fn_names = self._arg_names(node.args)
        for tp in getattr(node, 'type_params', ()):
            fn_names.add(tp.name)
        g = set()
        collect_bindings(node.body, fn_names, g, is_module=False)
        saved = self.scopes
        self.scopes = [(k, n) for (k, n) in saved if k != 'class'] + [('func', fn_names)]
        for s in node.body:
            self.visit(s)
        self.scopes = saved
    def visit_FunctionDef(self, node):
        self._visit_func(node)
    def visit_AsyncFunctionDef(self, node):
        self._visit_func(node)
    def visit_Lambda(self, node):
        for d in node.args.defaults:
            self.visit(d)
        for d in node.args.kw_defaults:
            if d is not None:
                self.visit(d)
        fn_names = self._arg_names(node.args)
        saved = self.scopes
        self.scopes = [(k, n) for (k, n) in saved if k != 'class'] + [('func', fn_names)]
        self.visit(node.body)
        self.scopes = saved
    def visit_ClassDef(self, node):
        for d in node.decorator_list:
            self.visit(d)
        for b in node.bases:
            self.visit(b)
        for kw in node.keywords:
            self.visit(kw.value)
        cls_names = set()
        for tp in getattr(node, 'type_params', ()):
            cls_names.add(tp.name)
        g = set()
        collect_bindings(node.body, cls_names, g, is_module=False)
        self.scopes.append(('class', cls_names))
        for s in node.body:
            self.visit(s)
        self.scopes.pop()
    def _visit_comp(self, generators, exprs):
        saved = self.scopes
        comp_names = set()
        self.scopes = saved + [('comp', comp_names)]
        for i, gen in enumerate(generators):
            if i == 0:
                self.scopes = saved
                self.visit(gen.iter)
                self.scopes = saved + [('comp', comp_names)]
            else:
                self.visit(gen.iter)
            target_names(gen.target, comp_names)
            for cond in gen.ifs:
                self.visit(cond)
        for e in exprs:
            self.visit(e)
        self.scopes = saved
    def visit_ListComp(self, node):
        self._visit_comp(node.generators, [node.elt])
    def visit_SetComp(self, node):
        self._visit_comp(node.generators, [node.elt])
    def visit_GeneratorExp(self, node):
        self._visit_comp(node.generators, [node.elt])
    def visit_DictComp(self, node):
        self._visit_comp(node.generators, [node.key, node.value])
    def visit_MatchClass(self, node):
        self.visit(node.cls)
        for p2 in node.patterns:
            self.visit(p2)
        for p2 in node.kwd_patterns:
            self.visit(p2)
    def visit_MatchValue(self, node):
        self.visit(node.value)
    def visit_MatchSingleton(self, node):
        pass
    def visit_MatchAs(self, node):
        if node.pattern is not None:
            self.visit(node.pattern)
    def visit_MatchMapping(self, node):
        for k in node.keys:
            self.visit(k)
        for p2 in node.patterns:
            self.visit(p2)
    def visit_MatchSequence(self, node):
        for p2 in node.patterns:
            self.visit(p2)
    def visit_MatchOr(self, node):
        for p2 in node.patterns:
            self.visit(p2)
c = Checker()
c.check_module(tree)
for ln, nm in c.errors:
    print(f"{ln}: F821: undefined name '{nm}'")"#;

impl Checker {
    fn program(self) -> Option<PathBuf> {
        let names: &[&str] = match self {
            Checker::Python if cfg!(windows) => &["python", "python3"],
            Checker::Python => &["python3", "python"],
            Checker::Ruff => &["ruff"],
            // No Windows, `bash` do PATH pode ser o do WSL (outra máquina).
            Checker::Bash if cfg!(windows) => {
                return zerith_core::shellparse::windows_bash().map(Path::to_path_buf)
            }
            Checker::Bash => &["bash"],
            Checker::ShellCheck => &["shellcheck"],
            Checker::Node => &["node"],
            Checker::Pwsh => &["pwsh"],
        };
        names.iter().map(PathBuf::from).find(|p| available(p))
    }

    fn command(self, prog: &Path, file: &Path) -> Command {
        let mut c = Command::new(prog);
        // Git Bash e os demais leem `/` em qualquer SO.
        let f = file.to_string_lossy().replace('\\', "/");
        match self {
            Checker::Python => c.args(["-I", "-X", "utf8", "-c", PY_SCRIPT, &f]),
            Checker::Ruff => c.args([
                "check",
                "--output-format=concise",
                "--select",
                "E9,F63,F7,F82,B006,E722,ASYNC210,ASYNC220,ASYNC230,S102,S110,S113,S301,S307,S501,S506,S602,S608,S701",
                "--no-cache",
                "--isolated",
                &f,
            ]),
            Checker::Bash => c.args(["-n", &f]),
            // SC2148 (sem shebang) é estilo, não erro: não acusar todo script sem `#!`.
            Checker::ShellCheck => c.args(["-f", "gcc", "-S", "error", "-e", "SC2148", &f]),
            Checker::Node => c.args(["--check", &f]),
            Checker::Pwsh => c.args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!(
                    "[Console]::OutputEncoding=[Text.Encoding]::UTF8;$e=$null;[void][System.Management.Automation.Language.Parser]::ParseFile('{}',[ref]$null,[ref]$e);foreach($x in $e){{'{{0}}: {{1}}' -f $x.Extent.StartLineNumber,$x.Message}}",
                    f.replace('\'', "''")
                ),
            ]),
        };
        c
    }

    fn parse(self, out: &str) -> Vec<Diag> {
        static RE_COLON_PREFIX: OnceLock<Regex> = OnceLock::new();
        static RE_LINE_COL: OnceLock<Regex> = OnceLock::new();
        static RE_BASH_LINE: OnceLock<Regex> = OnceLock::new();
        static RE_NODE_LINE: OnceLock<Regex> = OnceLock::new();
        static RE_NODE_ERR: OnceLock<Regex> = OnceLock::new();

        let pick = |r: &Regex, skip: fn(&str) -> bool| -> Vec<Diag> {
            out.lines()
                .filter_map(|l| r.captures(l.trim_end()))
                .filter_map(|c| {
                    let msg = c[2].trim().to_string();
                    (!skip(&msg)).then(|| Diag {
                        line: c[1].parse().unwrap_or(1),
                        msg,
                    })
                })
                .collect()
        };
        match self {
            Checker::Python | Checker::Pwsh => pick(
                RE_COLON_PREFIX.get_or_init(|| Regex::new(r"^(\d+): (.+)$").expect("regex fixa")),
                |_| false,
            ),
            // ruff concise e shellcheck gcc: `arquivo:L:C: msg`.
            Checker::Ruff | Checker::ShellCheck => pick(
                RE_LINE_COL.get_or_init(|| Regex::new(r":(\d+):\d+: (.+)$").expect("regex fixa")),
                |_| false,
            ),
            // A linha que repete o código vem entre crases: não é erro.
            Checker::Bash => pick(
                RE_BASH_LINE
                    .get_or_init(|| Regex::new(r": line (\d+): (.+)$").expect("regex fixa")),
                |m| m.starts_with('`'),
            ),
            // `arquivo:L`, o trecho, o `^`, e `SyntaxError: msg`.
            Checker::Node => {
                let re_line =
                    RE_NODE_LINE.get_or_init(|| Regex::new(r":(\d+)$").expect("regex fixa"));
                let re_err =
                    RE_NODE_ERR.get_or_init(|| Regex::new(r"^\w*Error: ").expect("regex fixa"));
                let line = out
                    .lines()
                    .find_map(|l| re_line.captures(l.trim_end()))
                    .and_then(|c| c[1].parse().ok());
                let msg = out
                    .lines()
                    .find(|l| re_err.is_match(l))
                    .map(|l| l.trim().to_string());
                match (line, msg) {
                    (Some(line), Some(msg)) => vec![Diag { line, msg }],
                    _ => Vec::new(),
                }
            }
        }
    }
}

/// `--version` respondeu? Uma vez por programa (o atalho da Microsoft Store
/// para `python` existe no PATH e só abre a loja).
fn available(prog: &Path) -> bool {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, bool>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(&hit) = cache.lock().ok().as_ref().and_then(|m| m.get(prog)) {
        return hit;
    }
    let ok = spawn(
        Command::new(prog).arg("--version"),
        Stdio::null(),
        Stdio::null(),
    )
    .and_then(|c| wait(c, Instant::now() + Duration::from_secs(5)))
    .is_some_and(|s| s.success());
    if let Ok(mut m) = cache.lock() {
        m.insert(prog.to_path_buf(), ok);
    }
    ok
}

fn spawn(cmd: &mut Command, out: Stdio, err: Stdio) -> Option<Child> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .spawn()
        .ok()
}

/// Espera até `deadline`; estourou, mata e devolve `None`.
fn wait(mut child: Child, deadline: Instant) -> Option<ExitStatus> {
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return Some(s),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Erros de `bytes` como se fossem o arquivo `name`. `None`: nenhum
/// verificador rodou até o fim (ausente ou tempo esgotado).
/// Nós `ERROR` e ausentes da árvore (Aider `linter.py` `basic_lint`,
/// Apache-2.0), só o mais externo de cada erro. Pilha em vez de recursão:
/// o Aider caía em `RecursionError` em arquivo grande.
fn syntax_errors(name: &Path, bytes: &[u8]) -> Option<Vec<Diag>> {
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&crate::syntax::language(name)?).ok()?;
    let tree = parser.parse(bytes, None)?;
    let mut out = Vec::new();
    let mut stack = vec![tree.root_node()];
    while let Some(n) = stack.pop() {
        if n.is_missing() {
            out.push(Diag {
                line: n.start_position().row as u32 + 1,
                msg: format!("syntax error: missing `{}`", n.kind()),
            });
        } else if n.is_error() {
            let text = String::from_utf8_lossy(&bytes[n.byte_range()]);
            let snip: String = text
                .trim()
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(40)
                .collect();
            out.push(Diag {
                line: n.start_position().row as u32 + 1,
                msg: format!("syntax error near `{}`", snip.trim_end()),
            });
        } else if n.has_error() {
            stack.extend(n.children(&mut n.walk()));
        }
    }
    out.sort_by_key(|d| d.line);
    Some(out)
}

const MAX_SECURITY_SCAN_BYTES: usize = 512 * 1024;

fn file_ext(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn is_skipped_security_file(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        name.as_str(),
        "cargo.lock"
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "bun.lock"
            | "bun.lockb"
            | "poetry.lock"
            | "go.sum"
            | "composer.lock"
            | "gemfile.lock"
    ) || name.ends_with(".min.js")
        || name.ends_with(".min.css")
        || name.ends_with(".map")
}

fn is_security_scannable(path: &Path) -> bool {
    if is_skipped_security_file(path) {
        return false;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if name == "dockerfile" || name.starts_with(".env") {
        return true;
    }
    matches!(
        file_ext(path).as_str(),
        "rs" | "py"
            | "js"
            | "jsx"
            | "ts"
            | "tsx"
            | "mjs"
            | "cjs"
            | "go"
            | "sh"
            | "bash"
            | "ps1"
            | "psm1"
            | "sql"
            | "html"
            | "htm"
            | "vue"
            | "svelte"
            | "php"
            | "rb"
            | "java"
            | "kt"
            | "cs"
            | "yaml"
            | "yml"
            | "toml"
            | "json"
            | "xml"
            | "conf"
            | "ini"
            | "env"
    )
}

fn is_placeholder_secret(tok: &str) -> bool {
    let low = tok.to_ascii_lowercase();
    if [
        "your_",
        "your-",
        "example",
        "placeholder",
        "replace_me",
        "replace-me",
        "changeme",
        "dummy",
        "sample",
        "redacted",
        "xxxx",
        "000000",
        "111111",
        "aaaaaa",
        "fake",
        "mock",
    ]
    .iter()
    .any(|p| low.contains(p))
    {
        return true;
    }
    // Ignore obvious repeated-char test tokens after the prefix (e.g. "sk-aaaa...").
    let tail = tok
        .split_once('_')
        .or_else(|| tok.split_once('-'))
        .map_or(tok, |(_, rest)| rest);
    tail.len() >= 8 && tail.bytes().all(|b| b == tail.as_bytes()[0])
}

fn is_comment_line(trimmed: &str, ext: &str) -> bool {
    if trimmed.is_empty() {
        return true;
    }
    match ext {
        "py" | "sh" | "bash" | "ps1" | "psm1" | "rb" | "yaml" | "yml" | "toml" | "conf" | "ini"
        | "env" => trimmed.starts_with('#'),
        "sql" => trimmed.starts_with("--"),
        "html" | "htm" | "xml" | "vue" | "svelte" => trimmed.starts_with("<!--"),
        _ => trimmed.starts_with("//") || trimmed.starts_with("/*") || trimmed.starts_with('*'),
    }
}

fn line_has_key_secret(line: &str) -> bool {
    line.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\''
                    | '`'
                    | '='
                    | ':'
                    | ','
                    | ';'
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | '<'
                    | '>'
            )
    })
    .filter(|t| t.len() > 12)
    .any(|tok| zerith_security::is_key_shaped(tok) && !is_placeholder_secret(tok))
}

/// Fast, zero-dependency static security scan run on the saved file.
/// Returned diagnostics are diffed against the pre-edit bytes by `after()`, so
/// pre-existing findings never nag the model.
fn security_diags(path: &Path, bytes: &[u8], skip_py_sinks: bool) -> Vec<Diag> {
    if !is_security_scannable(path) {
        return Vec::new();
    }
    struct SecRegexes {
        inner_html: Regex,
        doc_write: Regex,
        js_eval: Regex,
        node_exec: Regex,
        tls_js: Regex,
        node_tls_env: Regex,
        web_storage_secret: Regex,
        web_target_blank: Regex,
        web_img_tag: Regex,
        web_clickable_nonbtn: Regex,
        tauri_csp_null: Regex,
        tauri_global: Regex,
        py_shell: Regex,
        py_os_system: Regex,
        py_pickle: Regex,
        py_yaml_load: Regex,
        py_verify_false: Regex,
        py_autoescape_false: Regex,
        go_tls: Regex,
        go_exec_sh: Regex,
        go_default_http: Regex,
        go_http_server: Regex,
        rs_tls: Regex,
        rs_exec_sh: Regex,
        rs_reqwest_new: Regex,
        rs_async_fn: Regex,
        rs_std_thread_sleep: Regex,
        rs_std_fs: Regex,
        rs_unwrap: Regex,
        sh_curl_pipe: Regex,
        sh_eval_var: Regex,
        sql_stmt: Regex,
        sql_interp: Regex,
        secret_fallback: Regex,
        cors_creds_star: Regex,
    }
    static SEC_RE: OnceLock<SecRegexes> = OnceLock::new();
    let re = SEC_RE.get_or_init(|| SecRegexes {
        inner_html: Regex::new(r"\.(?:inner|outer)HTML\s*=\s*[^=]").expect("regex fixa"),
        doc_write: Regex::new(r"\bdocument\.write\s*\(").expect("regex fixa"),
        js_eval: Regex::new(r"(?:\beval\s*\(|\bnew\s+Function\s*\()").expect("regex fixa"),
        node_exec: Regex::new(r"\b(?:child_process\.exec|execSync)\s*\(").expect("regex fixa"),
        tls_js: Regex::new(r"\brejectUnauthorized\s*:\s*false\b").expect("regex fixa"),
        node_tls_env: Regex::new(r#"NODE_TLS_REJECT_UNAUTHORIZED\s*=\s*['"]?0\b"#)
            .expect("regex fixa"),
        web_storage_secret: Regex::new(
            r#"(?i)\b(?:localStorage|sessionStorage)\.setItem\s*\(\s*["'`][^"'`]*(?:token|jwt|secret|password|apikey|api_key)[^"'`]*["'`]"#,
        )
        .expect("regex fixa"),
        web_target_blank: Regex::new(r#"target\s*=\s*["']_blank["']"#).expect("regex fixa"),
        web_img_tag: Regex::new(r"<img\b").expect("regex fixa"),
        web_clickable_nonbtn: Regex::new(r"<(?:div|span)\b").expect("regex fixa"),
        tauri_csp_null: Regex::new(r#""csp"\s*:\s*null\b"#).expect("regex fixa"),
        tauri_global: Regex::new(r#""withGlobalTauri"\s*:\s*true\b"#).expect("regex fixa"),
        py_shell: Regex::new(r"\bshell\s*=\s*True\b").expect("regex fixa"),
        py_os_system: Regex::new(r"\bos\.system\s*\(").expect("regex fixa"),
        py_pickle: Regex::new(r"\bpickle\.loads?\s*\(").expect("regex fixa"),
        py_yaml_load: Regex::new(r"\byaml\.load\s*\(").expect("regex fixa"),
        py_verify_false: Regex::new(r"\bverify\s*=\s*False\b").expect("regex fixa"),
        py_autoescape_false: Regex::new(r"\bautoescape\s*=\s*False\b").expect("regex fixa"),
        go_tls: Regex::new(r"\bInsecureSkipVerify\s*:\s*true\b").expect("regex fixa"),
        go_exec_sh: Regex::new(r#"exec\.Command\(\s*"(?:sh|bash)"\s*,\s*"-c""#).expect("regex fixa"),
        go_default_http: Regex::new(r"\bhttp\.(?:Get|Post|PostForm|Head)\s*\(|\bhttp\.DefaultClient\b")
            .expect("regex fixa"),
        go_http_server: Regex::new(r"&http\.Server\s*\{").expect("regex fixa"),
        rs_tls: Regex::new(r"danger_accept_invalid_certs\(\s*true\s*\)").expect("regex fixa"),
        rs_exec_sh: Regex::new(r#"Command::new\(\s*"(?:sh|bash|cmd)"\s*\).*format!\("#)
            .expect("regex fixa"),
        rs_reqwest_new: Regex::new(r"\breqwest::Client::new\s*\(\s*\)").expect("regex fixa"),
        rs_async_fn: Regex::new(r"\basync\s+fn\b").expect("regex fixa"),
        rs_std_thread_sleep: Regex::new(r"\bstd::thread::sleep\s*\(").expect("regex fixa"),
        rs_std_fs: Regex::new(r"\bstd::fs::").expect("regex fixa"),
        rs_unwrap: Regex::new(r"\.unwrap\s*\(\s*\)").expect("regex fixa"),
        sh_curl_pipe: Regex::new(r"\b(?:curl|wget)\b[^#\n]*\|\s*(?:sudo\s+)?(?:sh|bash)\b")
            .expect("regex fixa"),
        sh_eval_var: Regex::new(r#"\beval\s+"\$"#).expect("regex fixa"),
        sql_stmt: Regex::new(
            r"(?i)\b(?:SELECT\s+.+\s+FROM|INSERT\s+INTO|UPDATE\s+\w+\s+SET|DELETE\s+FROM)\b",
        )
        .expect("regex fixa"),
        sql_interp: Regex::new(r#"(?:\bf["']|\$\{|format!\(|\.format\(|["']\s*\+\s*[A-Za-z_])"#)
            .expect("regex fixa"),
        secret_fallback: Regex::new(
            r#"(?:JWT_SECRET|SECRET_KEY|AUTH_SECRET|SESSION_SECRET|SIGNING_KEY)[^=\n]*(?:\|\||\?\?|\bor\b)\s*["'][^"']+["']"#,
        )
        .expect("regex fixa"),
        cors_creds_star: Regex::new(
            r#"(?i)(?:allow_credentials\s*=\s*true.*\*|\*.*allow_credentials\s*=\s*true|origin\s*:\s*["']\*["'].*credentials\s*:\s*true|credentials\s*:\s*true.*origin\s*:\s*["']\*["'])"#,
        )
        .expect("regex fixa"),
    });

    let end = bytes.len().min(MAX_SECURITY_SCAN_BYTES);
    let text = String::from_utf8_lossy(&bytes[..end]);
    let ext = file_ext(path);
    let is_web_js = matches!(
        ext.as_str(),
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "html" | "htm" | "vue" | "svelte" | "php"
    );
    let is_tauri_conf = norm_path_is_tauri_conf(path);
    let is_code = matches!(
        ext.as_str(),
        "py" | "js"
            | "jsx"
            | "ts"
            | "tsx"
            | "mjs"
            | "cjs"
            | "vue"
            | "svelte"
            | "go"
            | "rs"
            | "php"
            | "rb"
            | "java"
            | "kt"
            | "cs"
    );
    let lines: Vec<&str> = text.lines().collect();
    let norm_path = path
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let is_go_test = ext == "go" && norm_path.ends_with("_test.go");
    let is_rs_test_file = ext == "rs"
        && (norm_path.contains("/tests/")
            || norm_path.starts_with("tests/")
            || norm_path.contains("/benches/")
            || norm_path.contains("/examples/")
            || norm_path.ends_with("/build.rs")
            || norm_path == "build.rs"
            || norm_path.ends_with("_test.rs"));
    let mut rs_brace_depth: i32 = 0;
    let mut rs_pending_test_mod = false;
    let mut rs_test_mod_depth: Option<i32> = None;
    let mut rs_pending_async_fn = false;
    let mut rs_async_fn_depth: Option<i32> = None;
    let mut out = Vec::new();
    for (idx, line) in lines.iter().copied().enumerate() {
        let ln = idx as u32 + 1;
        let trimmed = line.trim();
        if ext == "rs" && !is_comment_line(trimmed, &ext) {
            if trimmed.starts_with("#[cfg(test)]") {
                rs_pending_test_mod = true;
            }
            if re.rs_async_fn.is_match(line) {
                rs_pending_async_fn = true;
            }
        }
        let rs_in_test = is_rs_test_file
            || rs_test_mod_depth.is_some()
            || (rs_pending_test_mod && line.contains('{'));
        let rs_in_async =
            rs_async_fn_depth.is_some() || (rs_pending_async_fn && line.contains('{'));
        // 1. Secret checks run even in comments and config files.
        if line.contains("-----BEGIN ")
            && line.contains("PRIVATE KEY-----")
            && !line.contains("...")
        {
            out.push(Diag {
                line: ln,
                msg: "segurança: chave privada PEM hardcoded no arquivo (remova e use variável de ambiente ou cofre)".into(),
            });
        } else if line_has_key_secret(line) {
            out.push(Diag {
                line: ln,
                msg: "segurança: possível chave/token de API hardcoded (remova do código e use variável de ambiente ou cofre)".into(),
            });
        }
        if is_comment_line(trimmed, &ext) {
            continue;
        }
        // 2. Language-specific high-signal sinks.
        if is_tauri_conf {
            if re.tauri_csp_null.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "segurança (Tauri v2): `csp: null` desabilita a CSP e expõe a ponte IPC a XSS; defina uma CSP com `connect-src ipc: http://ipc.localhost`".into(),
                });
            }
            if re.tauri_global.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "segurança (Tauri v2): `withGlobalTauri: true` expõe `window.__TAURI__` globalmente; prefira `false` e importe `@tauri-apps/api/core`".into(),
                });
            }
        }
        if is_web_js {
            if line.contains("dangerouslySetInnerHTML") || line.contains("v-html=") {
                out.push(Diag {
                    line: ln,
                    msg: "segurança (XSS): `dangerouslySetInnerHTML`/`v-html` requer sanitização explícita (ex.: DOMPurify)".into(),
                });
            }
            if re.inner_html.is_match(line) && !line.contains("= \"\"") && !line.contains("= ''") {
                out.push(Diag {
                    line: ln,
                    msg: "segurança (XSS): atribuição direta a `innerHTML`/`outerHTML`; prefira `textContent` ou sanitização".into(),
                });
            }
            if re.doc_write.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "segurança (XSS): evite `document.write()` com conteúdo dinâmico".into(),
                });
            }
            if re.js_eval.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "segurança: `eval`/`new Function` permite execução arbitrária de código"
                        .into(),
                });
            }
            if re.node_exec.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "segurança (command injection): prefira `execFile`/`spawn` com array de argumentos em vez de `exec`/`execSync`".into(),
                });
            }
            if re.tls_js.is_match(line) || re.node_tls_env.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "segurança (TLS): verificação de certificado desabilitada".into(),
                });
            }
            if re.web_storage_secret.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "segurança (XSS): não salve token/segredo em `localStorage`/`sessionStorage`; use cookie `HttpOnly` (web) ou store/keychain no Rust (Tauri)".into(),
                });
            }
            if re.web_target_blank.is_match(line) {
                let tag = tag_window(&lines, idx, true);
                if !tag.contains("noopener") {
                    out.push(Diag {
                        line: ln,
                        msg: "segurança: `target=\"_blank\"` sem `rel=\"noopener noreferrer\"`"
                            .into(),
                    });
                }
            }
            if re.web_img_tag.is_match(line) {
                let tag = tag_window(&lines, idx, false);
                if !tag.contains("alt=") && !tag.contains(":alt=") {
                    out.push(Diag {
                        line: ln,
                        msg: "acessibilidade: `<img>` sem atributo `alt`".into(),
                    });
                }
            }
            if re.web_clickable_nonbtn.is_match(line) {
                let tag = tag_window(&lines, idx, false);
                if (tag.contains("onClick") || tag.contains("@click"))
                    && !tag.contains("role=")
                    && !tag.contains("tabIndex")
                    && !tag.contains("tabindex")
                {
                    out.push(Diag {
                        line: ln,
                        msg: "acessibilidade: `<div>`/`<span>` clicável sem `role`/`tabIndex`; prefira `<button type=\"button\">`".into(),
                    });
                }
            }
        } else if ext == "py" && !skip_py_sinks {
            if re.py_shell.is_match(line) && line.contains("subprocess") {
                out.push(Diag {
                    line: ln,
                    msg: "segurança (command injection): evite `subprocess` com `shell=True`; passe lista de argumentos".into(),
                });
            }
            if re.py_os_system.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "segurança (command injection): evite `os.system()`; use `subprocess.run([...])`".into(),
                });
            }
            if re.py_pickle.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "segurança: `pickle.load`/`loads` permite execução de código em dados não confiáveis".into(),
                });
            }
            if re.py_yaml_load.is_match(line)
                && !line.contains("SafeLoader")
                && !line.contains("BaseLoader")
                && !line.contains("CSafeLoader")
            {
                out.push(Diag {
                    line: ln,
                    msg:
                        "segurança: use `yaml.safe_load()` ou `SafeLoader` em vez de `yaml.load()`"
                            .into(),
                });
            }
            if re.py_verify_false.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "segurança (TLS): `verify=False` desabilita validação de certificado"
                        .into(),
                });
            }
            if re.py_autoescape_false.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "segurança (XSS): `autoescape=False` em template expõe saída sem escape"
                        .into(),
                });
            }
        } else if ext == "go" {
            if re.go_tls.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "segurança (TLS): `InsecureSkipVerify: true` desabilita validação de certificado".into(),
                });
            }
            if re.go_exec_sh.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "segurança (command injection): prefira `exec.Command` com binário e argumentos separados".into(),
                });
            }
            if !is_go_test && re.go_default_http.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "resiliência (timeout): `http.Get`/`http.DefaultClient` não tem timeout; use `http.Client{Timeout: ...}` e `context.WithTimeout`".into(),
                });
            }
            if !is_go_test && re.go_http_server.is_match(line) {
                let mut depth = 0i32;
                let mut has_rht = false;
                for ahead in lines.iter().skip(idx).take(20) {
                    if ahead.contains("ReadHeaderTimeout") {
                        has_rht = true;
                        break;
                    }
                    depth += ahead.matches('{').count() as i32;
                    depth -= ahead.matches('}').count() as i32;
                    if depth <= 0 {
                        break;
                    }
                }
                if !has_rht {
                    out.push(Diag {
                        line: ln,
                        msg: "resiliência (timeout): `&http.Server{}` sem `ReadHeaderTimeout` fica vulnerável a slowloris/conexão presa".into(),
                    });
                }
            }
        } else if ext == "rs" {
            if re.rs_tls.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "segurança (TLS): `danger_accept_invalid_certs(true)` desabilita validação de certificado".into(),
                });
            }
            if re.rs_exec_sh.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "segurança (command injection): evite `format!` em shell `-c`; passe argumentos diretamente".into(),
                });
            }
            if !rs_in_test && re.rs_reqwest_new.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "resiliência (timeout): `reqwest::Client::new()` não tem timeout; use `Client::builder().timeout(...).build()`".into(),
                });
            }
            if rs_in_async && !rs_in_test && re.rs_std_thread_sleep.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "resiliência (async): `std::thread::sleep` bloqueia o runtime Tokio; use `tokio::time::sleep`".into(),
                });
            }
            if rs_in_async && !rs_in_test && re.rs_std_fs.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "resiliência (async): `std::fs::` dentro de `async fn` bloqueia o runtime Tokio; use `tokio::fs` ou `spawn_blocking`".into(),
                });
            }
            if !rs_in_test && re.rs_unwrap.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "resiliência: evite `.unwrap()` em código de produção; propague erro com `?` ou use `.expect(...)` para invariantes".into(),
                });
            }
            let opens = line.matches('{').count() as i32;
            let closes = line.matches('}').count() as i32;
            let prev_depth = rs_brace_depth;
            if rs_pending_test_mod && opens > 0 {
                rs_test_mod_depth = Some(prev_depth);
                rs_pending_test_mod = false;
            }
            if rs_pending_async_fn && opens > 0 {
                rs_async_fn_depth = Some(prev_depth);
                rs_pending_async_fn = false;
            }
            if rs_pending_async_fn && trimmed.ends_with(';') {
                rs_pending_async_fn = false;
            }
            rs_brace_depth += opens - closes;
            if let Some(d) = rs_test_mod_depth {
                if rs_brace_depth <= d {
                    rs_test_mod_depth = None;
                }
            }
            if let Some(d) = rs_async_fn_depth {
                if rs_brace_depth <= d {
                    rs_async_fn_depth = None;
                }
            }
        } else if matches!(ext.as_str(), "sh" | "bash") {
            if re.sh_curl_pipe.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "segurança: evite executar script remoto via pipe direto para `sh`/`bash`"
                        .into(),
                });
            }
            if re.sh_eval_var.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "segurança (command injection): evite `eval` com variável expandida"
                        .into(),
                });
            }
        }
        // 3. Cross-language code checks.
        if is_code {
            if re.sql_stmt.is_match(line) && re.sql_interp.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "segurança (SQLi): possível query SQL montada por interpolação/concatenação; use parâmetros preparados".into(),
                });
            }
            if re.secret_fallback.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "segurança: fallback inseguro de segredo hardcoded; falhe fechado se a variável não estiver definida".into(),
                });
            }
            if re.cors_creds_star.is_match(line) {
                out.push(Diag {
                    line: ln,
                    msg: "segurança (CORS): não combine wildcard `*` com `credentials: true`"
                        .into(),
                });
            }
        }
    }
    out
}

fn norm_path_is_tauri_conf(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("tauri.conf.json"))
}

/// Collects a compact slice around an opening markup tag (looking backward a
/// couple lines when requested so multiline `<a\n  href=...\n  target="_blank"\n  rel="...">`
/// matches cleanly without false positives).
fn tag_window(lines: &[&str], idx: usize, look_back: bool) -> String {
    let start = if look_back {
        let mut s = idx;
        for j in (idx.saturating_sub(5)..=idx).rev() {
            s = j;
            if lines[j].contains('<') {
                break;
            }
        }
        s
    } else {
        idx
    };
    let end = (idx + 6).min(lines.len());
    let mut buf = String::new();
    for (offset, l) in lines[start..end].iter().enumerate() {
        let cur = start + offset;
        buf.push(' ');
        if cur == idx && !look_back {
            if let Some(pos) = l
                .find("<img")
                .or_else(|| l.find("<div"))
                .or_else(|| l.find("<span"))
            {
                let rest = &l[pos..];
                if let Some(gt) = rest.find('>') {
                    buf.push_str(&rest[..=gt]);
                    break;
                }
                buf.push_str(rest);
                continue;
            }
        }
        if cur >= idx {
            if let Some(gt) = l.find('>') {
                buf.push_str(&l[..=gt]);
                break;
            }
        }
        buf.push_str(l);
    }
    buf
}

/// Verificador de linha de comando; sem nenhum rodando, a gramática.
/// Sempre acrescenta o scan rápido de segurança (`security_diags`), pulando
/// sinks Python duplicados apenas quando `ruff` já rodou.
fn diags(name: &Path, bytes: &[u8], deadline: Instant) -> Option<Vec<Diag>> {
    let (cli, ruff_ran) = if checkers(name).is_empty() {
        (None, false)
    } else {
        cli_diags(name, bytes, deadline)
    };
    let mut out = cli
        .or_else(|| syntax_errors(name, bytes))
        .unwrap_or_default();
    let sec = security_diags(name, bytes, ruff_ran);
    out.extend(sec);
    Some(out)
}

fn cli_diags(name: &Path, bytes: &[u8], deadline: Instant) -> (Option<Vec<Diag>>, bool) {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("zerith-postcheck-{}-{n}", std::process::id()));
    if std::fs::create_dir_all(&dir).is_err() {
        return (None, false);
    }
    let mut ruff_ran = false;
    let res = (|| {
        let file = dir.join(name.file_name()?);
        std::fs::write(&file, bytes).ok()?;
        let log = dir.join("saida.log");
        let mut ran = false;
        for &c in checkers(name) {
            let Some(prog) = c.program() else { continue };
            let f = std::fs::File::create(&log).ok()?;
            let child = spawn(
                c.command(&prog, &file).current_dir(&dir),
                f.try_clone().ok()?.into(),
                f.into(),
            )?;
            wait(child, deadline)?;
            ran = true;
            if c == Checker::Ruff {
                ruff_ran = true;
            }
            let found = c.parse(&String::from_utf8_lossy(&std::fs::read(&log).ok()?));
            if !found.is_empty() {
                return Some(found);
            }
            // Ruff already covers Python syntax (E9) + lint; skip python fallback when Ruff passed.
            if c == Checker::Ruff {
                break;
            }
        }
        ran.then(Vec::new)
    })();
    let _ = std::fs::remove_dir_all(&dir);
    (res, ruff_ran)
}

/// Mensagem sem números: o mesmo erro deslocado de linha é o mesmo erro.
fn key(d: &Diag) -> String {
    let mut k = String::with_capacity(d.msg.len());
    for ch in d.msg.chars() {
        if !ch.is_ascii_digit() {
            k.push(ch);
        } else if !k.ends_with('#') {
            k.push('#');
        }
    }
    k
}

/// `after` menos `before`, contando repetições (dois `x` indefinidos onde
/// havia um = um novo).
fn new_errors(before: &[Diag], after: Vec<Diag>) -> Vec<Diag> {
    let mut pool: Vec<String> = before.iter().map(key).collect();
    after
        .into_iter()
        .filter(|d| match pool.iter().position(|k| *k == key(d)) {
            Some(i) => {
                pool.swap_remove(i);
                false
            }
            None => true,
        })
        .collect()
}

fn render(errs: &[Diag]) -> String {
    let mut lines: Vec<String> = errs
        .iter()
        .take(MAX_ERRORS)
        .map(|d| format!("{PREFIX} linha {}: {}", d.line, d.msg))
        .collect();
    if errs.len() > MAX_ERRORS {
        lines.push(format!("{PREFIX} ... e mais {}", errs.len() - MAX_ERRORS));
    }
    lines.join("\n")
}

/// O conteúdo do arquivo antes da gravação (`None` dentro: não existia).
pub(crate) struct Before(Option<Vec<u8>>);

type FileStamp = Option<(u64, Option<SystemTime>)>;
type SettingsKey = (PathBuf, PathBuf);
type SettingsStamp = (FileStamp, FileStamp, FileStamp);
type EnabledSettingsCache = Mutex<HashMap<SettingsKey, (SettingsStamp, bool)>>;

fn file_stamp(path: &Path) -> FileStamp {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

fn post_write_check_enabled(workspace: &Path) -> bool {
    static CACHE: OnceLock<EnabledSettingsCache> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let paths = zerith_core::Paths::resolve();
    let user_file = paths.settings();
    let key = (user_file.clone(), workspace.to_path_buf());
    let stamp = (
        file_stamp(&user_file),
        file_stamp(&workspace.join(".zerith").join("settings.toml")),
        file_stamp(&workspace.join(".zerith").join("settings.local.toml")),
    );
    if let Ok(g) = cache.lock() {
        if let Some((cached_stamp, enabled)) = g.get(&key) {
            if *cached_stamp == stamp {
                return *enabled;
            }
        }
    }
    let enabled = zerith_core::Settings::load(&paths, Some(workspace))
        .settings
        .context
        .post_write_check;
    if let Ok(mut g) = cache.lock() {
        g.insert(key, (stamp, enabled));
    }
    enabled
}

/// Chamar antes de gravar. `None` quando não há verificador para a
/// extensão ou `[context] post_write_check = false`.
pub(crate) fn before(workspace: &Path, path: &Path) -> Option<Before> {
    if checkers(path).is_empty()
        && crate::syntax::language(path).is_none()
        && !is_security_scannable(path)
    {
        return None;
    }
    if !post_write_check_enabled(workspace) {
        return None;
    }
    Some(Before(std::fs::read(path).ok()))
}

/// Chamar depois de gravar: as linhas dos erros novos, ou vazio. Nunca
/// falha: verificador ausente, lento ou quebrado vira silêncio.
pub(crate) fn after(path: &Path, before: Option<Before>) -> String {
    let Some(Before(old)) = before else {
        return String::new();
    };
    let Ok(new) = std::fs::read(path) else {
        return String::new();
    };
    let deadline = Instant::now() + BUDGET;
    let post = match diags(path, &new, deadline) {
        Some(p) if !p.is_empty() => p,
        _ => return String::new(),
    };
    // Sem "antes" (arquivo novo, ou não deu para checar): tudo é novo.
    let pre = old
        .and_then(|o| diags(path, &o, deadline))
        .unwrap_or_default();
    render(&new_errors(&pre, post))
}

/// `after`, já com a linha em branco antes, para colar no resultado.
pub(crate) fn append(msg: &mut String, path: &Path, before: Option<Before>) {
    let block = after(path, before);
    if !block.is_empty() {
        msg.push_str("\n\n");
        msg.push_str(&block);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(line: u32, msg: &str) -> Diag {
        Diag {
            line,
            msg: msg.into(),
        }
    }

    #[test]
    fn parses_each_checker_output() {
        assert_eq!(
            Checker::Python.parse("2: IndentationError: expected an indented block after function definition on line 1\n"),
            vec![d(2, "IndentationError: expected an indented block after function definition on line 1")]
        );
        assert_eq!(
            Checker::Ruff.parse("C:\\t\\a.py:2:7: F821 Undefined name `x`\nFound 1 error.\n"),
            vec![d(2, "F821 Undefined name `x`")]
        );
        assert_eq!(
            Checker::Bash.parse("C:/t/a.sh: line 2: syntax error near unexpected token `fi'\nC:/t/a.sh: line 2: `fi'\n"),
            vec![d(2, "syntax error near unexpected token `fi'")]
        );
        assert_eq!(
            Checker::ShellCheck
                .parse("/t/a.sh:3:1: error: Couldn't parse this if expression. [SC1073]\n"),
            vec![d(3, "error: Couldn't parse this if expression. [SC1073]")]
        );
        assert_eq!(
            Checker::Node.parse("C:\\t\\a.js:1\nlet x = ;\n        ^\n\nSyntaxError: Unexpected token ';'\n    at wrapSafe (node:internal/modules/cjs/loader:1861:18)\n\nNode.js v24.21.0\n"),
            vec![d(1, "SyntaxError: Unexpected token ';'")]
        );
        assert_eq!(
            Checker::Pwsh.parse("1: Missing ')' in function parameter list.\r\n"),
            vec![d(1, "Missing ')' in function parameter list.")]
        );
        assert!(Checker::Node.parse("").is_empty());
        assert!(checkers(Path::new("a.rs")).is_empty());
        assert_eq!(
            checkers(Path::new("A.PY")),
            &[Checker::Ruff, Checker::Python]
        );
    }

    #[test]
    fn only_errors_the_edit_created_survive_and_at_most_twenty_are_shown() {
        let before = vec![
            d(3, "F821 Undefined name `x`"),
            d(9, "erro velho na linha 9"),
        ];
        let after = vec![
            d(5, "F821 Undefined name `x`"),
            d(12, "erro velho na linha 12"),
            d(6, "F821 Undefined name `x`"),
            d(7, "F821 Undefined name `y`"),
        ];
        let new = new_errors(&before, after);
        assert_eq!(
            new,
            vec![
                d(6, "F821 Undefined name `x`"),
                d(7, "F821 Undefined name `y`")
            ]
        );
        assert_eq!(
            render(&new[1..]),
            "[diagnóstico após gravar] linha 7: F821 Undefined name `y`"
        );
        let many: Vec<Diag> = (1..=25).map(|i| d(i, "e")).collect();
        let out = render(&many);
        assert_eq!(out.lines().count(), MAX_ERRORS + 1);
        assert!(out.ends_with("... e mais 5"), "{out}");
        assert!(render(&[]).is_empty());
    }

    /// Com o binário de verdade; pula onde ele não existe.
    #[test]
    fn tree_sitter_reports_only_new_syntax_errors_where_no_checker_exists() {
        let dir =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&dir).unwrap();
        let dir = tempfile::Builder::new().tempdir_in(dir).unwrap();
        for (name, ok, broken) in [
            ("a.rs", "fn main() {}\n", "fn main() {\n    let x = ;\n}\n"),
            (
                "a.ts",
                "const x: number = 1;\n",
                "const x: number = 1;\nfunction f( {\n",
            ),
            (
                "a.tsx",
                "const a = <div />;\n",
                "const a = <div />;\nconst b = <div>;\n",
            ),
            ("a.go", "package a\n", "package a\nfunc f( {\n"),
            (
                "a.c",
                "int main(void) { return 0; }\n",
                "int main(void) {\n  return 0\n}\n",
            ),
            ("a.hpp", "class A { int x; };\n", "class A {};\nint f( {\n"),
        ] {
            let path = dir.path().join(name);
            assert_eq!(syntax_errors(&path, ok.as_bytes()), Some(vec![]), "{name}");
            std::fs::write(&path, broken).unwrap();
            let out = after(&path, Some(Before(Some(ok.into()))));
            assert!(
                out.starts_with("[diagnóstico após gravar] linha 2: syntax error"),
                "{name}: {out}"
            );
            // Já estava quebrado: nada novo.
            assert_eq!(
                after(&path, Some(Before(Some(broken.into())))),
                "",
                "{name}"
            );
        }
        assert_eq!(syntax_errors(Path::new("a.txt"), b"x"), None);
    }

    #[test]
    fn real_checkers_report_only_the_new_error() {
        let dir =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&dir).unwrap();
        let dir = tempfile::Builder::new().tempdir_in(dir).unwrap();
        let cases = [
            (
                "a.py",
                "def f(:\n    pass\n",
                "x = 1\ndef f(:\n    pass\n",
                "def f():\n    return (\n",
            ),
            (
                "a.sh",
                "if true; then\necho\n",
                "x=1\nif true; then\necho\n",
                "echo ok\nfi\n",
            ),
        ];
        for (name, broken, shifted, other) in cases {
            let path = dir.path().join(name);
            if !checkers(&path).iter().any(|c| c.program().is_some()) {
                eprintln!("{name}: verificador ausente, pulando");
                continue;
            }
            let run = |old: Option<&str>, new: &str| {
                std::fs::write(&path, new).unwrap();
                after(&path, Some(Before(old.map(|o| o.as_bytes().to_vec()))))
            };
            // O mesmo erro, só deslocado: nada novo.
            assert_eq!(run(Some(broken), shifted), "", "{name}");
            // Arquivo novo quebrado: tudo é novo.
            let out = run(None, broken);
            assert!(
                out.starts_with("[diagnóstico após gravar] linha "),
                "{name}: {out}"
            );
            // Outro erro onde havia um: aparece.
            let out = run(Some(broken), other);
            assert!(out.contains("linha 2"), "{name}: {out}");
            // Arquivo limpo: silêncio.
            // Arquivo limpo em Python e em shell (`echo = 1` é SC2283 no shellcheck).
            assert_eq!(run(Some(broken), "# ok\n"), "", "{name}");
        }
    }

    #[test]
    fn python_fallback_catches_undefined_names_without_false_positives() {
        assert_eq!(
            Checker::Python.parse("2: F821: undefined name 'UNREACHABLE_PATTERNS'\n"),
            vec![d(2, "F821: undefined name 'UNREACHABLE_PATTERNS'")]
        );
        let Some(prog) = Checker::Python.program() else {
            eprintln!("python ausente, pulando teste AST");
            return;
        };
        let dir =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&dir).unwrap();
        let dir = tempfile::Builder::new().tempdir_in(dir).unwrap();
        let run_py = |name: &str, code: &str| -> Vec<Diag> {
            let file = dir.path().join(name);
            std::fs::write(&file, code).unwrap();
            let out = Checker::Python
                .command(&prog, &file)
                .current_dir(dir.path())
                .stdin(Stdio::null())
                .output()
                .unwrap();
            let combined = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            Checker::Python.parse(&combined)
        };

        let errs = run_py("undef.py", "def f():\n    return UNREACHABLE_PATTERNS\n");
        assert_eq!(
            errs,
            vec![d(2, "F821: undefined name 'UNREACHABLE_PATTERNS'")],
            "expected F821 on undefined name"
        );

        let valid_code = r#"
from __future__ import annotations
import math as m
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from nonexistent_mod import GhostType

def outer(items: list[GhostType]) -> int:
    acc = len(items)
    def inner(v):
        return v + int(m.pi) + LATE_CONST
    try:
        alias = maybe_missing_symbol
    except NameError:
        alias = 0
    vals = [last := x * 2 for x in items if x > 0]
    try:
        with open("x.txt") as fh:
            acc += len(fh.read())
    except Exception as exc:
        print(exc)
    return inner(alias) + len(vals) + (last if vals else 0) + acc

class Box:
    SCALE = 2
    DOUBLE = SCALE * 2
    def measure(self, factor: int) -> int:
        return self.SCALE + Box.DOUBLE * factor

LATE_CONST = 7
"#;
        assert!(
            run_py("valid.py", valid_code).is_empty(),
            "valid Python must not trigger F821"
        );
        assert!(
            run_py("star.py", "from math import *\nprint(sin(1), ANYTHING)\n").is_empty(),
            "star import must not trigger false-positive F821"
        );
    }

    #[test]
    fn security_diags_catch_new_appsec_issues_without_noise() {
        let fake_key = ["sk-", "live9f82a4b6c1d3e5f7g9h1j2"].concat();
        let js_bad = format!(
            "const k = \"{fake_key}\";\n\
             el.innerHTML = userInput;\n\
             const s = process.env.JWT_SECRET || \"dev\";\n\
             const q = `SELECT * FROM users WHERE id = ${{id}}`;\n\
             fetch(url, {{ rejectUnauthorized: false }});\n\
             // el.innerHTML = ignoredInComment;\n"
        );
        let js_hits = security_diags(Path::new("app.ts"), js_bad.as_bytes(), false);
        assert!(
            js_hits
                .iter()
                .any(|d| d.line == 1 && d.msg.contains("chave/token")),
            "{js_hits:?}"
        );
        // Secret value itself must never appear in the diagnostic.
        assert!(
            js_hits.iter().all(|d| !d.msg.contains(&fake_key)),
            "{js_hits:?}"
        );
        assert!(
            js_hits.iter().any(|d| d.line == 2 && d.msg.contains("XSS")),
            "{js_hits:?}"
        );
        assert!(
            js_hits
                .iter()
                .any(|d| d.line == 3 && d.msg.contains("fallback inseguro")),
            "{js_hits:?}"
        );
        assert!(
            js_hits
                .iter()
                .any(|d| d.line == 4 && d.msg.contains("SQLi")),
            "{js_hits:?}"
        );
        assert!(
            js_hits.iter().any(|d| d.line == 5 && d.msg.contains("TLS")),
            "{js_hits:?}"
        );
        assert!(
            js_hits.iter().all(|d| d.line != 6),
            "comment line should be ignored: {js_hits:?}"
        );

        let py_bad = "import subprocess, pickle, yaml\n\
                      subprocess.run(cmd, shell=True)\n\
                      pickle.loads(data)\n\
                      yaml.load(raw)\n";
        let py_hits = security_diags(Path::new("svc.py"), py_bad.as_bytes(), false);
        assert_eq!(py_hits.len(), 3, "{py_hits:?}");
        assert!(security_diags(Path::new("svc.py"), py_bad.as_bytes(), true).is_empty());

        let clean = "const k = \"sk-YOUR_API_KEY_HERE\";\n\
                     const q = db.prepare(\"SELECT * FROM users WHERE id = ?\");\n\
                     yaml.load(raw, Loader=yaml.SafeLoader)\n\
                     el.innerHTML = \"\";\n";
        assert!(
            security_diags(Path::new("ok.py"), clean.as_bytes(), false).is_empty(),
            "placeholders and safe patterns must not warn"
        );
        assert!(
            security_diags(Path::new("ok.ts"), clean.as_bytes(), false).is_empty(),
            "placeholders and safe patterns must not warn"
        );

        // Delta check: pre-existing finding stays silent; newly added one warns.
        let dir =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&dir).unwrap();
        let dir = tempfile::Builder::new().tempdir_in(dir).unwrap();
        let f = dir.path().join("handler.go");
        let old = "package main\nfunc a() { _ = InsecureSkipVerify: true }\n";
        let same = "package main\n// shift\nfunc a() { _ = InsecureSkipVerify: true }\n";
        let added = format!("{same}func b() {{ _ = exec.Command(\"sh\", \"-c\", x) }}\n");
        std::fs::write(&f, same).unwrap();
        assert_eq!(after(&f, Some(Before(Some(old.as_bytes().to_vec())))), "");
        std::fs::write(&f, &added).unwrap();
        let out = after(&f, Some(Before(Some(same.as_bytes().to_vec()))));
        assert!(out.contains("command injection"), "{out}");
    }

    #[test]
    fn backend_resilience_diags_for_go_and_rust() {
        let go_bad = "package main\n\
                      func fetch() { http.Get(\"https://example.com\") }\n\
                      func srv() { s := &http.Server{Addr: \":8080\"}; _ = s }\n\
                      func srvOk() {\n\
                          s := &http.Server{\n\
                              Addr: \":8080\",\n\
                              ReadHeaderTimeout: 10,\n\
                          }\n\
                          _ = s\n\
                      }\n";
        let go_hits = security_diags(Path::new("server.go"), go_bad.as_bytes(), false);
        assert!(
            go_hits
                .iter()
                .any(|d| d.line == 2 && d.msg.contains("http.DefaultClient")),
            "{go_hits:?}"
        );
        assert!(
            go_hits
                .iter()
                .any(|d| d.line == 3 && d.msg.contains("ReadHeaderTimeout")),
            "{go_hits:?}"
        );
        assert!(
            go_hits.iter().all(|d| d.line != 5),
            "multiline Server with ReadHeaderTimeout must stay quiet: {go_hits:?}"
        );
        assert!(
            security_diags(Path::new("server_test.go"), go_bad.as_bytes(), false).is_empty(),
            "Go test files should skip resilience warnings"
        );

        let rs_code = "fn sync_ok() { let _ = std::fs::read(\"a\"); }\n\
                       async fn handler() {\n\
                           let c = reqwest::Client::new();\n\
                           std::thread::sleep(d);\n\
                           let _ = std::fs::read_to_string(\"a\");\n\
                           let _ = c.get(u).send().await.unwrap();\n\
                       }\n\
                       async fn oneliner() { std::thread::sleep(d); }\n\
                       #[cfg(test)]\n\
                       mod tests {\n\
                           fn t() { let _ = x.unwrap(); }\n\
                       }\n";
        let rs_hits = security_diags(Path::new("src/api.rs"), rs_code.as_bytes(), false);
        assert!(
            rs_hits.iter().all(|d| d.line != 1),
            "sync std::fs is ok: {rs_hits:?}"
        );
        assert!(
            rs_hits
                .iter()
                .any(|d| d.line == 3 && d.msg.contains("reqwest")),
            "{rs_hits:?}"
        );
        assert!(
            rs_hits
                .iter()
                .any(|d| d.line == 4 && d.msg.contains("std::thread::sleep")),
            "{rs_hits:?}"
        );
        assert!(
            rs_hits
                .iter()
                .any(|d| d.line == 5 && d.msg.contains("std::fs::")),
            "{rs_hits:?}"
        );
        assert!(
            rs_hits
                .iter()
                .any(|d| d.line == 6 && d.msg.contains(".unwrap()")),
            "{rs_hits:?}"
        );
        assert!(
            rs_hits
                .iter()
                .any(|d| d.line == 8 && d.msg.contains("std::thread::sleep")),
            "{rs_hits:?}"
        );
        assert!(
            rs_hits.iter().all(|d| d.line < 9),
            "cfg(test) mod must skip resilience warnings: {rs_hits:?}"
        );
    }

    #[test]
    fn frontend_web_vue_and_tauri_diags() {
        let vue = "<template>\n\
                   <div v-html=\"raw\"></div>\n\
                   <a href=\"https://x.com\" target=\"_blank\">x</a>\n\
                   <a\n  href=\"https://x.com\"\n  target=\"_blank\"\n  rel=\"noopener noreferrer\"\n>ok</a>\n\
                   <img src=\"a.png\">\n\
                   <img src=\"b.png\" alt=\"logo\">\n\
                   <div @click=\"go\">go</div>\n\
                   <div role=\"button\" tabindex=\"0\" @click=\"go\">ok</div>\n\
                   </template>\n\
                   <script setup lang=\"ts\">\n\
                   localStorage.setItem(\"access_token\", tok);\n\
                   </script>\n";
        let hits = security_diags(Path::new("App.vue"), vue.as_bytes(), false);
        assert!(
            hits.iter().any(|d| d.line == 2 && d.msg.contains("v-html")),
            "{hits:?}"
        );
        assert!(
            hits.iter()
                .any(|d| d.line == 3 && d.msg.contains("noopener")),
            "{hits:?}"
        );
        assert!(
            hits.iter().all(|d| d.line != 6),
            "multiline rel=noopener ok: {hits:?}"
        );
        assert!(
            hits.iter().any(|d| d.line == 9 && d.msg.contains("alt")),
            "{hits:?}"
        );
        assert!(
            hits.iter().all(|d| d.line != 10),
            "img with alt ok: {hits:?}"
        );
        assert!(
            hits.iter().any(|d| d.line == 11 && d.msg.contains("role")),
            "{hits:?}"
        );
        assert!(
            hits.iter().all(|d| d.line != 12),
            "div with role+tabindex ok: {hits:?}"
        );
        assert!(
            hits.iter()
                .any(|d| d.line == 15 && d.msg.contains("localStorage")),
            "{hits:?}"
        );

        let tauri = "{\n  \"app\": {\n    \"withGlobalTauri\": true,\n    \"security\": { \"csp\": null }\n  }\n}\n";
        let tauri_hits = security_diags(
            Path::new("src-tauri/tauri.conf.json"),
            tauri.as_bytes(),
            false,
        );
        assert!(
            tauri_hits
                .iter()
                .any(|d| d.line == 3 && d.msg.contains("withGlobalTauri")),
            "{tauri_hits:?}"
        );
        assert!(
            tauri_hits
                .iter()
                .any(|d| d.line == 4 && d.msg.contains("csp: null")),
            "{tauri_hits:?}"
        );
        assert!(security_diags(Path::new("other.json"), tauri.as_bytes(), false).is_empty());
    }
}
