//! Gramáticas tree-sitter (MIT, compiladas no binário) das linguagens do
//! cliente LSP: erro de sintaxe depois de gravar (`postcheck.rs`) e
//! definições e referências para o `repo_map`.

use std::collections::{BTreeMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::sync::OnceLock;

use tree_sitter::{Language, Parser, Query, QueryCursor, StreamingIterator};

#[derive(Clone, Copy)]
enum Lang {
    Rust,
    Python,
    Js,
    Ts,
    Tsx,
    Go,
    C,
    Cpp,
}

fn lang(path: &Path) -> Option<Lang> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "rs" => Lang::Rust,
        "py" | "pyi" => Lang::Python,
        "js" | "jsx" | "mjs" | "cjs" => Lang::Js,
        "ts" | "mts" | "cts" => Lang::Ts,
        "tsx" => Lang::Tsx,
        "go" => Lang::Go,
        "c" => Lang::C,
        // `.h` pela de C++: aceita quase todo C, e a de C recusaria `class`.
        "h" | "hh" | "cc" | "cpp" | "cxx" | "hpp" | "hxx" => Lang::Cpp,
        _ => return None,
    })
}

impl Lang {
    fn grammar(self) -> Language {
        match self {
            Lang::Rust => tree_sitter_rust::LANGUAGE,
            Lang::Python => tree_sitter_python::LANGUAGE,
            Lang::Js => tree_sitter_javascript::LANGUAGE,
            Lang::Ts => tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
            Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX,
            Lang::Go => tree_sitter_go::LANGUAGE,
            Lang::C => tree_sitter_c::LANGUAGE,
            Lang::Cpp => tree_sitter_cpp::LANGUAGE,
        }
        .into()
    }

    /// O `tags.scm` da própria gramática mais o que falta nele: o de
    /// TypeScript só complementa o de JavaScript; Rust não tem `const`,
    /// `static` nem o cabeçalho `impl` (`@context`, mostrado acima dos
    /// métodos); TypeScript não tem `type`/`enum`; C++ não tem `namespace`.
    fn tags(self) -> String {
        let js = tree_sitter_javascript::TAGS_QUERY;
        match self {
            Lang::Rust => format!(
                "{}\n(impl_item) @context\n(const_item name: (identifier) @name) @definition.constant\n(static_item name: (identifier) @name) @definition.constant",
                tree_sitter_rust::TAGS_QUERY
            ),
            Lang::Python => tree_sitter_python::TAGS_QUERY.into(),
            Lang::Js => js.into(),
            Lang::Ts | Lang::Tsx => format!(
                "{js}\n{}\n(type_alias_declaration name: (type_identifier) @name) @definition.type\n(enum_declaration name: (identifier) @name) @definition.type",
                tree_sitter_typescript::TAGS_QUERY
            ),
            Lang::Go => tree_sitter_go::TAGS_QUERY.into(),
            Lang::C => tree_sitter_c::TAGS_QUERY.into(),
            Lang::Cpp => format!(
                "{}\n(namespace_definition name: (namespace_identifier) @name) @definition.module",
                tree_sitter_cpp::TAGS_QUERY
            ),
        }
    }
}

/// Gramática da extensão, ou `None` sem gramática embutida.
pub(crate) fn language(path: &Path) -> Option<Language> {
    lang(path).map(Lang::grammar)
}

fn query(l: Lang) -> Option<&'static Query> {
    static Q: [OnceLock<Option<Query>>; 8] = [const { OnceLock::new() }; 8];
    Q[l as usize]
        .get_or_init(|| Query::new(&l.grammar(), &l.tags()).ok())
        .as_ref()
}

/// Uma definição, ou com `name: None` um cabeçalho (`impl`) que a contém,
/// mostrado como contexto. Linhas a partir de 1.
pub(crate) struct Def {
    pub line: usize,
    pub end: usize,
    pub name: Option<String>,
}

pub(crate) struct Tags {
    /// Em ordem de linha.
    pub defs: Vec<Def>,
    /// Cada identificador que não é o nome de uma definição, com a contagem.
    pub refs: BTreeMap<String, usize>,
}

/// Definições pela consulta de tags; referências são todas as folhas
/// identificador (o fallback do Aider `repomap.py`, Apache-2.0, para
/// gramática sem referências, usado em todas: as consultas de C/C++ não têm
/// nenhuma e a de Rust não vê uso de tipo).
pub(crate) fn tags(path: &Path, text: &str) -> Option<Tags> {
    let l = lang(path)?;
    let q = query(l)?;
    let mut parser = Parser::new();
    parser.set_language(&l.grammar()).ok()?;
    let src = text.as_bytes();
    let tree = parser.parse(src, None)?;
    let names = q.capture_names();
    let mut own: HashSet<Range<usize>> = HashSet::new();
    let mut defs = Vec::new();
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(q, tree.root_node(), src);
    while let Some(m) = matches.next() {
        let (mut node, mut name, mut context) = (None, None, false);
        for c in m.captures() {
            match names[c.index as usize] {
                "name" => name = Some(c.node),
                "context" => (node, context) = (Some(c.node), true),
                k if k.starts_with("definition.") => node = Some(c.node),
                _ => {}
            }
        }
        let Some(node) = node else { continue };
        let name = if context {
            None
        } else {
            // O mesmo nome casado por dois padrões (método de Rust) conta uma vez.
            let Some(n) = name.filter(|n| own.insert(n.byte_range())) else {
                continue;
            };
            let Ok(t) = n.utf8_text(src) else { continue };
            Some(t.to_string())
        };
        let (s, e) = (node.start_position(), node.end_position());
        defs.push(Def {
            line: s.row + 1,
            // Terminar na coluna 0 é ter levado a quebra de linha: a última
            // linha com texto é a anterior.
            end: if e.column == 0 && e.row > s.row {
                e.row
            } else {
                e.row + 1
            },
            name,
        });
    }
    defs.sort_by_key(|d| d.line);

    let mut refs = BTreeMap::new();
    let mut c = tree.walk();
    loop {
        let n = c.node();
        if n.child_count() == 0
            && n.is_named()
            && n.kind().ends_with("identifier")
            && !own.contains(&n.byte_range())
        {
            if let Ok(t) = n.utf8_text(src) {
                *refs.entry(t.to_string()).or_insert(0) += 1;
            }
        }
        if c.goto_first_child() || c.goto_next_sibling() {
            continue;
        }
        loop {
            if !c.goto_parent() {
                return Some(Tags { defs, refs });
            }
            if c.goto_next_sibling() {
                break;
            }
        }
    }
}

/// Where `name` is used in the file, definitions left out: the line (from 1)
/// and whether it is a call. Strings and comments do not count.
pub(crate) fn uses(path: &Path, text: &str, name: &str) -> Vec<(usize, bool)> {
    let Some(l) = lang(path) else {
        return Vec::new();
    };
    let mut parser = Parser::new();
    if parser.set_language(&l.grammar()).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(text, None) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (at, _) in text.match_indices(name) {
        let end = at + name.len();
        let Some(n) = tree.root_node().descendant_for_byte_range(at, end) else {
            continue;
        };
        if n.byte_range() != (at..end) || !n.kind().ends_with("identifier") {
            continue;
        }
        // The `name` field of a declaration is the definition itself.
        let defines = n.parent().is_some_and(|p| {
            p.child_by_field_name("name") == Some(n)
                && ["definition", "declaration", "_item", "_spec", "signature"]
                    .iter()
                    .any(|k| p.kind().contains(k))
        });
        if defines {
            continue;
        }
        let rest = text[end..].trim_start();
        let call = rest.starts_with('(')
            || rest.starts_with("::<")
            || rest.starts_with("!(")
            || rest.starts_with("?.(");
        out.push((n.start_position().row + 1, call));
    }
    out
}

/// Linhas (a partir de 1, inclusivas) da definição que `query` nomeia:
/// `nome`, ou `Pai.nome` / `Pai::nome` para escolher a que fica dentro de
/// algo cuja primeira linha cita `Pai` (classe, `impl`, receptor de Go).
/// O erro é texto para o modelo.
pub(crate) fn find_symbol(
    path: &Path,
    text: &str,
    query: &str,
) -> std::result::Result<(usize, usize), String> {
    let Some(t) = tags(path, text) else {
        return Err(format!(
            "symbol lookup covers Rust, Python, JS/TS, Go and C/C++, not {}; use offset/limit or old_string",
            path.display()
        ));
    };
    let q = query.trim();
    let (parent, name) = match q.rsplit_once("::").or_else(|| q.rsplit_once('.')) {
        Some((p, n)) => (p.rsplit([':', '.']).next(), n),
        None => (None, q),
    };
    let lines: Vec<&str> = text.lines().collect();
    let first = |d: &Def| lines.get(d.line - 1).map_or("", |l| l.trim());
    let cites = |d: &Def, w: &str| {
        first(d)
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .any(|x| x == w)
    };
    let hits: Vec<&Def> = t
        .defs
        .iter()
        .filter(|d| d.name.as_deref() == Some(name))
        .filter(|d| {
            parent.is_none_or(|p| {
                t.defs
                    .iter()
                    .any(|c| c.line <= d.line && d.end <= c.end && cites(c, p))
            })
        })
        .collect();
    match hits.as_slice() {
        [d] => Ok((d.line, d.end)),
        [] => Err(format!(
            "no definition named `{q}` in {}; repo_map with path lists its symbols",
            path.display()
        )),
        many => Err(format!(
            "`{q}` matches {} definitions in {}: {}; qualify it as Parent.name or use offset/limit",
            many.len(),
            path.display(),
            many.iter()
                .map(|d| format!("L{}: {}", d.line, first(d)))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_symbol_picks_one_definition_and_lists_the_ambiguous_ones() {
        let rs = "struct A;\nimpl A {\n    fn new() -> Self {\n        A\n    }\n}\nstruct B;\nimpl B {\n    fn new() -> Self { B }\n}\n";
        let p = Path::new("a.rs");
        assert_eq!(find_symbol(p, rs, "A::new"), Ok((3, 5)));
        assert_eq!(find_symbol(p, rs, "B.new"), Ok((9, 9)));
        let err = find_symbol(p, rs, "new").unwrap_err();
        assert!(
            err.contains("matches 2") && err.contains("L3: fn new() -> Self {"),
            "{err}"
        );
        assert!(find_symbol(p, rs, "nope")
            .unwrap_err()
            .contains("no definition"));
        // Python: o bloco não inclui a linha em branco seguinte.
        let py = "class Peer:\n    def dial(self):\n        return 1\n\n\ndef dial():\n    pass\n";
        assert_eq!(find_symbol(Path::new("a.py"), py, "Peer.dial"), Ok((2, 3)));
        // Go: o receptor fica na própria linha do método.
        let go = "package a\n\nfunc (p *Peer) Dial() error {\n\treturn nil\n}\n";
        assert_eq!(find_symbol(Path::new("a.go"), go, "Peer.Dial"), Ok((3, 5)));
        assert!(find_symbol(Path::new("a.cfg"), "x", "x").is_err());
    }

    #[test]
    fn every_tags_query_compiles_and_rust_yields_defs_context_and_refs() {
        for l in [
            Lang::Rust,
            Lang::Python,
            Lang::Js,
            Lang::Ts,
            Lang::Tsx,
            Lang::Go,
            Lang::C,
            Lang::Cpp,
        ] {
            if let Err(e) = Query::new(&l.grammar(), &l.tags()) {
                panic!("{}: {e}", l as usize);
            }
        }
        let src = "struct Peer;\nimpl Peer {\n    fn dial(&self) { helper(); }\n}\nconst MAX: usize = 1;\nfn helper() {}\n";
        let t = tags(Path::new("a.rs"), src).unwrap();
        let got: Vec<_> = t
            .defs
            .iter()
            .map(|d| (d.line, d.end, d.name.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                (1, 1, Some("Peer")),
                (2, 4, None),
                (3, 3, Some("dial")),
                (5, 5, Some("MAX")),
                (6, 6, Some("helper"))
            ]
        );
        // `Peer` no `impl` e a chamada `helper()` são referências; os nomes
        // das próprias definições não.
        assert_eq!(t.refs.get("Peer"), Some(&1));
        assert_eq!(t.refs.get("helper"), Some(&1));
        assert_eq!(t.refs.get("dial"), None);
        assert!(tags(Path::new("a.txt"), "x").is_none());
    }
}
