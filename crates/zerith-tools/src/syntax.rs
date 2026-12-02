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
        defs.push(Def {
            line: node.start_position().row + 1,
            end: node.end_position().row + 1,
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

#[cfg(test)]
mod tests {
    use super::*;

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
