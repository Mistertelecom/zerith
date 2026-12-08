//! Keyword search over the enabled skills, so a library of hundreds stays
//! findable without listing every one in the prompt.
//!
//! BM25 (k1 = 1.2, b = 0.75) over two fields per skill, scored apart and added
//! (a light BM25F): the metadata the author wrote to say when to use it (name
//! ×3, description, category and tags ×2) counts double the body (headings and
//! the first chars). Scored together, a long body that repeats "ssh" ten times
//! would beat a skill whose name says exactly what was asked. Std only: a few
//! hundred short documents do not need an engine.
//!
//! Words are lowercased, stripped of accents and split on anything that is not
//! a letter or digit (so `mikrotik-routeros-cli` is three words). Each word also
//! matches on a short stem (trailing `s` dropped, first 5 chars), so `routers`
//! finds `router` and `legendas` finds `legenda`, at half weight.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::Library;

const K1: f64 = 1.2;
const B: f64 = 0.75;
/// How much of the body joins the index besides its headings.
const BODY_CHARS: usize = 1500;
const STEM: usize = 5;
/// A stem-only match counts half of an exact one.
const STEM_WEIGHT: f64 = 0.5;
/// The metadata field against the body.
const META_WEIGHT: f64 = 2.0;
/// A query word found in the body but not in the name or description.
const BODY_ONLY_WEIGHT: f64 = 0.15;

/// One ranked skill.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub name: String,
    pub description: String,
    /// `category` from the frontmatter, else the folder the skill came from
    /// (Hermes keeps `networking/mikrotik-routeros-cli`). Empty when neither.
    pub category: String,
    pub score: f64,
    /// Query words that matched: the "why" a person or the model can read.
    pub matched: Vec<String>,
}

#[derive(Default)]
struct Field {
    terms: HashMap<String, f64>,
    len: f64,
}

struct Doc {
    name: String,
    description: String,
    category: String,
    meta: Field,
    body: Field,
}

struct Index {
    docs: Vec<Doc>,
    /// Documents holding a term in either field.
    df: HashMap<String, usize>,
    avg_meta: f64,
    avg_body: f64,
}

/// Indexes by library root, rebuilt when the enabled set changes.
///
/// ponytail: the stamp hashes the manifest rows (name, dir, description,
/// installed_at), so install/remove/enable/update invalidate; editing a
/// SKILL.md by hand without going through the library is seen only after a
/// restart. Entries are never evicted (one per root a process opened); add an
/// LRU if a host ever cycles through many roots.
type Cache = HashMap<PathBuf, (u64, Arc<Index>)>;
static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

/// The `limit` enabled skills that best match `query`, best first. Skills
/// that match nothing are left out, so the result may be shorter or empty.
pub fn search(lib: &Library, query: &str, limit: usize) -> Vec<Hit> {
    search_boosted(lib, query, &[], limit)
}

/// [`search`] with extra strong terms the request implies but may not say,
/// e.g. the vendor of an inventory device it names (`concentrador` →
/// `mikrotik`, `routeros`). They count like platform words in the query.
pub fn search_boosted(lib: &Library, query: &str, boost: &[&str], limit: usize) -> Vec<Hit> {
    let Some(index) = index(lib) else {
        return Vec::new();
    };
    index.search(query, boost, limit)
}

/// Vendor and platform words: they say which skill fits far more than a
/// generic "configurar" or "firewall" does, so they weigh this much more.
const PLATFORM_WEIGHT: f64 = 2.5;
pub const PLATFORM: &[&str] = &[
    "mikrotik",
    "routeros",
    "winbox",
    "huawei",
    "vrp",
    "cisco",
    "ios",
    "iosxe",
    "iosxr",
    "nxos",
    "nexus",
    "junos",
    "juniper",
    "datacom",
    "dmos",
    "fiberhome",
    "parks",
    "vsol",
    "zte",
    "nokia",
    "ubiquiti",
    "airos",
    "fortigate",
    "fortinet",
    "fortios",
    "zabbix",
    "librenms",
    "proxmox",
    "pve",
    "syslog",
    "netflow",
    "sflow",
    "ipfix",
    "bgp",
    "ospf",
    "isis",
    "mpls",
    "gpon",
    "xgspon",
    "olt",
    "ont",
    "pppoe",
    "cgnat",
    "bng",
    "vyos",
    "frr",
    "wireguard",
    "dude",
];

/// Words that make a request about networks, besides [`PLATFORM`]. In such a
/// request a skill that matched none of them (it shared only "vps" or
/// "servidor") is weak, and gaming / Windows desktop ones weaker still.
const NETWORK: &[&str] = &[
    "firewall",
    "nat",
    "vlan",
    "router",
    "roteador",
    "switch",
    "udp",
    "tcp",
    "porta",
    "port",
    "interface",
    "rota",
    "route",
    "snmp",
    "ssh",
    "telnet",
    "concentrador",
    "dhcp",
    "dns",
    "network",
    "rede",
    "isp",
    "provedor",
    "mangle",
    "filter",
    "srcnat",
    "dstnat",
    "masquerade",
];
/// A skill that matched no network word in a network request.
const OFF_NETWORK: f64 = 0.5;
/// A gaming or Windows-desktop skill in a network request.
const OFF_TOPIC: f64 = 0.3;

/// Gaming category (Hermes `gaming/`) or a Windows desktop skill
/// (`windows-*`, `devops/windows-*`): rarely what a network request needs.
fn off_topic_for_network(d: &Doc) -> bool {
    let c = d.category.to_lowercase();
    let n = d.name.to_lowercase();
    matches!(c.as_str(), "gaming" | "games" | "jogos")
        || c.starts_with("windows")
        || n.starts_with("windows-")
}

/// Whether `text` names a network platform, vendor or protocol
/// ([`PLATFORM`]: MikroTik, OLT, BGP, Proxmox, WireGuard…). One such name is
/// enough to make a request about networks; a generic word ("porta",
/// "interface") is not.
pub fn names_platform(text: &str) -> bool {
    tokens(text).iter().any(|w| PLATFORM.contains(&w.as_str()))
}

/// Whether `text` is a network/infra request: two or more distinct vendor,
/// platform or network words ([`PLATFORM`], [`NETWORK`]), the same rule the
/// ranking uses to demote off-topic skills.
pub fn is_network_request(text: &str) -> bool {
    let mut seen = HashSet::new();
    tokens(text)
        .into_iter()
        .filter(|w| PLATFORM.contains(&w.as_str()) || NETWORK.contains(&w.as_str()))
        .filter(|w| seen.insert(w.clone()))
        .count()
        >= 2
}

/// Words of a request for a screen people look at (site, page, interface).
const UI: &[&str] = &[
    "site",
    "website",
    "landing",
    "pagina",
    "page",
    "interface",
    "ui",
    "ux",
    "tela",
    "telas",
    "design",
    "layout",
    "frontend",
    "dashboard",
    "visual",
    "bonita",
    "bonito",
    "beautiful",
    "mockup",
];

/// Verbs that make something new or remake it.
const MAKE: &[&str] = &[
    "crie",
    "criar",
    "cria",
    "faca",
    "faz",
    "fazer",
    "construa",
    "construir",
    "monte",
    "montar",
    "desenhe",
    "redesenhe",
    "refaca",
    "build",
    "create",
    "make",
    "design",
    "redesign",
];

/// Whether `text` asks to build or remake a user interface: a UI word with a
/// making verb ("crie um site", "faz uma landing") or two UI words ("capriche
/// no design da interface"). A fix ("corrija o css") or a look at a tool's
/// panel ("olha o painel do grafana") is not.
pub fn is_ui_request(text: &str) -> bool {
    let words = tokens(text);
    let ui: HashSet<&str> = words
        .iter()
        .map(String::as_str)
        .filter(|w| UI.contains(w))
        .collect();
    !ui.is_empty() && (ui.len() >= 2 || words.iter().any(|w| MAKE.contains(&w.as_str())))
}

/// Whether `text` asks for a chart or plot ("gráfico de latência", "chart",
/// "sparkline", "histograma"). The general design skills filled every slot
/// of the likely list, so the chart skill never showed for an app with a
/// chart in it.
pub fn is_chart_request(text: &str) -> bool {
    const CHART: &[&str] = &[
        "grafico",
        "graficos",
        "chart",
        "charts",
        "sparkline",
        "sparklines",
        "plot",
        "plots",
        "plotar",
        "histograma",
        "histogram",
    ];
    tokens(text).iter().any(|w| CHART.contains(&w.as_str()))
}

/// Whether `text` is a backend task inside a UI project: its backend words
/// (Rust files, Cargo, "backend") outnumber its interface words two to one
/// (a backend task still names the frontend another agent builds). A
/// subagent told to "fix db.rs and commands.rs in src-tauri, another agent
/// edits the frontend" got ui-ux-pro-max preloaded because the task said
/// "Tauri app"; a request for a whole app names both sides and stays a UI
/// request.
pub fn is_backend_only(text: &str) -> bool {
    // Not `.py` (a PyQt window is Python too) nor `api` (`src/api.ts`).
    const BACKEND: &[&str] = &["rs", "rust", "cargo", "backend", "rusqlite", "tokio"];
    const FRONT: &[&str] = &[
        "tsx",
        "jsx",
        "css",
        "scss",
        "html",
        "vue",
        "svelte",
        "react",
        "frontend",
        "componente",
        "componentes",
        "component",
        "components",
        "tela",
        "telas",
        "layout",
        "estilo",
        "estilos",
        "tipografia",
        "cores",
    ];
    let words = tokens(text);
    let count = |list: &[&str]| words.iter().filter(|w| list.contains(&w.as_str())).count();
    let (back, front) = (count(BACKEND), count(FRONT));
    back >= 3 && back >= 2 * front
}

/// Desktop GUI toolkits and words: with an app/UI word or a making verb they
/// say "build or review a desktop interface". No `janela`/`window`: in an ISP
/// that is a maintenance window far more often than a GUI one.
const DESKTOP: &[&str] = &[
    "desktop",
    "gui",
    "tauri",
    "electron",
    "egui",
    "eframe",
    "iced",
    "slint",
    "pyside",
    "pyside6",
    "pyqt",
    "pyqt5",
    "pyqt6",
    "qt",
    "qml",
    "tkinter",
    "customtkinter",
    "wails",
    "fyne",
    "flet",
    "wxpython",
    "gtk",
    "winui",
    "wpf",
    "avalonia",
];

const APP: &[&str] = &[
    "app",
    "apps",
    "aplicativo",
    "programa",
    "interface",
    "tela",
    "telas",
    "ui",
    "ux",
    "visual",
    "design",
    "layout",
    "menu",
    "tema",
    "theme",
    "gui",
];

/// Whether `text` builds or reviews a desktop app's interface ("crie uma
/// interface em PySide6", "melhore a GUI do programa", "review my desktop
/// app menu"): a desktop or toolkit word with an app/UI word or a making
/// verb. The agent-desktop skills (operating a finished GUI) match the word
/// "desktop" by name; this is what puts the design skills ahead of them.
pub fn is_desktop_ui_request(text: &str) -> bool {
    let words = tokens(text);
    let has = |list: &[&str]| words.iter().any(|w| list.contains(&w.as_str()));
    // "gui" is in both lists: on its own it is not a second word.
    let app = words
        .iter()
        .any(|w| w != "gui" && APP.contains(&w.as_str()));
    has(DESKTOP) && (app || has(MAKE) || has(&["melhore", "melhorar", "review", "improve"]))
}

/// Whether `text` builds or reviews the screen of a network map or topology
/// ("redesenhe o mapa da rede no app", "melhore o visual da topologia").
/// A map word and a look word. Not "site"/"page": in an ISP "o mapa do site
/// centro" is a POP, not a web page.
pub fn is_network_map_request(text: &str) -> bool {
    const MAP: &[&str] = &["mapa", "mapas", "map", "maps", "topologia", "topology"];
    const LOOK: &[&str] = &[
        "interface",
        "ui",
        "ux",
        "tela",
        "telas",
        "design",
        "layout",
        "frontend",
        "visual",
        "icone",
        "icones",
        "icon",
        "icons",
        "contraste",
        "contrast",
        "tipografia",
        "typography",
        "cores",
        "colors",
        "legibilidade",
    ];
    let words = tokens(text);
    let has = |list: &[&str]| words.iter().any(|w| list.contains(&w.as_str()));
    has(MAP) && has(LOOK)
}

/// How many skills the index holds (the enabled ones).
pub fn count(lib: &Library) -> usize {
    index(lib).map_or(0, |i| i.docs.len())
}

/// Every enabled skill as `(category, name, description)`, in manifest order;
/// the caller sorts. Read from the cached index, so the category (frontmatter,
/// Hermes folder or plugin) is parsed once per library change.
pub fn entries(lib: &Library) -> Vec<(String, String, String)> {
    index(lib).map_or_else(Vec::new, |i| {
        i.docs
            .iter()
            .map(|d| (d.category.clone(), d.name.clone(), d.description.clone()))
            .collect()
    })
}

fn index(lib: &Library) -> Option<Arc<Index>> {
    let rows = lib.enabled().ok()?;
    let mut h = DefaultHasher::new();
    for r in &rows {
        (&r.name, &r.dir, &r.description, r.installed_at).hash(&mut h);
    }
    let stamp = h.finish();
    let root = lib.root().to_path_buf();
    if let Some((s, idx)) = CACHE
        .lock()
        .ok()?
        .get_or_insert_with(HashMap::new)
        .get(&root)
    {
        if *s == stamp {
            return Some(idx.clone());
        }
    }
    // Built outside the lock: reading 300 bodies must not stall another turn.
    let idx = Arc::new(Index::build(lib, &rows));
    CACHE
        .lock()
        .ok()?
        .get_or_insert_with(HashMap::new)
        .insert(root, (stamp, idx.clone()));
    Some(idx)
}

impl Index {
    fn build(lib: &Library, rows: &[crate::Installed]) -> Self {
        let mut docs = Vec::with_capacity(rows.len());
        for r in rows {
            let direct = std::path::Path::new(&r.dir).join("SKILL.md");
            let text = if direct.is_file() {
                std::fs::read_to_string(direct).unwrap_or_default()
            } else {
                std::fs::read_to_string(lib.root().join(&r.dir).join("SKILL.md"))
                    .or_else(|_| lib.load_body(&r.name))
                    .unwrap_or_default()
            };
            let (fm, body) = match crate::parse(&text) {
                Ok((fm, body)) => (Some(fm), body),
                Err(_) => (None, ""),
            };
            let mut category = String::new();
            let mut tags = String::new();
            if let Some(fm) = &fm {
                for (k, v) in fm.metadata.iter().chain(&fm.extra) {
                    match k.as_str() {
                        "category" if category.is_empty() => category = v.clone(),
                        "tags" | "keywords" => {
                            tags.push(' ');
                            tags.push_str(v);
                        }
                        _ => {}
                    }
                }
            }
            if category.is_empty() {
                category = folder_category(&r.source);
            }
            let mut meta = Field::default();
            meta.add(&r.name, 3.0);
            meta.add(&r.description, 2.0);
            meta.add(&category, 2.0);
            meta.add(&tags, 2.0);
            let mut text = Field::default();
            let headings: String = body
                .lines()
                .filter(|l| l.starts_with('#'))
                .collect::<Vec<_>>()
                .join(" ");
            text.add(&headings.chars().take(BODY_CHARS).collect::<String>(), 1.0);
            text.add(&body.chars().take(BODY_CHARS).collect::<String>(), 1.0);
            docs.push(Doc {
                name: r.name.clone(),
                description: r.description.clone(),
                category,
                meta,
                body: text,
            });
        }
        let mut df: HashMap<String, usize> = HashMap::new();
        for d in &docs {
            let keys: HashSet<&String> = d.meta.terms.keys().chain(d.body.terms.keys()).collect();
            for t in keys {
                *df.entry(t.clone()).or_default() += 1;
            }
        }
        let n = docs.len().max(1) as f64;
        let avg_meta = docs.iter().map(|d| d.meta.len).sum::<f64>() / n;
        let avg_body = docs.iter().map(|d| d.body.len).sum::<f64>() / n;
        Index {
            docs,
            df,
            avg_meta,
            avg_body,
        }
    }

    fn search(&self, query: &str, boost: &[&str], limit: usize) -> Vec<Hit> {
        let n = self.docs.len() as f64;
        let idf = |t: &str| {
            let df = *self.df.get(t).unwrap_or(&0) as f64;
            (1.0 + (n - df + 0.5) / (df + 0.5)).ln()
        };
        let mut words = query_words(query);
        for b in boost.iter().flat_map(|b| tokens(b)) {
            if !words.iter().flatten().any(|w| *w == b) {
                words.push(vec![b]);
            }
        }
        let platform = |alts: &[String]| alts.iter().any(|w| PLATFORM.contains(&w.as_str()));
        let netty =
            |alts: &[String]| platform(alts) || alts.iter().any(|w| NETWORK.contains(&w.as_str()));
        let weights: Vec<(f64, bool)> = words
            .iter()
            .map(|a| (if platform(a) { PLATFORM_WEIGHT } else { 1.0 }, netty(a)))
            .collect();
        let network_request = weights.iter().filter(|w| w.1).count() >= 2;
        // One entry per query word, with its glossary twins: a concept scores
        // once (its best spelling), so a skill that says "subtitles" and
        // "legenda" is not counted twice for the same idea.
        let concepts: Vec<Vec<(String, String)>> = words
            .into_iter()
            .map(|alts| {
                alts.into_iter()
                    .map(|w| {
                        let s = stem_term(&w);
                        (w, s)
                    })
                    .collect()
            })
            .collect();
        let mut hits: Vec<Hit> = Vec::new();
        for d in &self.docs {
            let field = |f: &Field, avg: f64, w: &str, st: &str| {
                let norm = K1 * (1.0 - B + B * f.len / avg.max(1e-9));
                let bm = |t: &str| {
                    f.terms
                        .get(t)
                        .map_or(0.0, |tf| idf(t) * tf * (K1 + 1.0) / (tf + norm))
                };
                bm(w) + STEM_WEIGHT * bm(st)
            };
            let mut score = 0.0;
            let mut matched = Vec::new();
            let mut matched_net = false;
            for (alts, &(weight, net)) in concepts.iter().zip(&weights) {
                let best = alts
                    .iter()
                    .map(|(w, st)| {
                        let meta = field(&d.meta, self.avg_meta, w, st);
                        // A word only in the body (a step, an example) says
                        // little about what the skill is for: a fraction.
                        let body = field(&d.body, self.avg_body, w, st);
                        let s = if meta > 0.0 {
                            META_WEIGHT * meta + body
                        } else {
                            BODY_ONLY_WEIGHT * body
                        };
                        (s, w)
                    })
                    .max_by(|a, b| a.0.total_cmp(&b.0));
                if let Some((s, w)) = best.filter(|b| b.0 > 0.0) {
                    score += s * weight;
                    matched_net |= net;
                    matched.push(w.clone());
                }
            }
            // A network request: what shares only "vps" or "servidor" with it
            // is weak, and a game server or Windows desktop skill weaker.
            if network_request {
                if off_topic_for_network(d) {
                    score *= OFF_TOPIC;
                } else if !matched_net {
                    score *= OFF_NETWORK;
                }
            }
            if score > 0.0 {
                hits.push(Hit {
                    name: d.name.clone(),
                    description: d.description.clone(),
                    category: d.category.clone(),
                    score,
                    matched,
                });
            }
        }
        hits.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.name.cmp(&b.name)));
        hits.truncate(limit);
        hits
    }
}

impl Field {
    fn add(&mut self, text: &str, weight: f64) {
        for t in tokens(text) {
            *self.terms.entry(stem_term(&t)).or_default() += weight;
            *self.terms.entry(t).or_default() += weight;
            self.len += weight;
        }
    }
}

/// Hermes records where a skill came from (`.../skills/networking/<name>`);
/// the parent folder is its category unless it is the skills root itself. A
/// plugin skill (`plugin:.../installed/<plugin>/skills/<name>`) without one
/// falls under its plugin's name.
fn folder_category(source: &str) -> String {
    let parts: Vec<&str> = source
        .split(['/', '\\'])
        .filter(|p| !p.is_empty())
        .collect();
    let at = |back: usize| parts.len().checked_sub(back).map(|i| parts[i]);
    match at(2) {
        Some("skills") if source.starts_with("plugin:") => at(3)
            .filter(|p| !p.contains(':'))
            .unwrap_or_default()
            .to_string(),
        Some(p) if p != "skills" && !p.contains(':') => p.to_string(),
        _ => String::new(),
    }
}

/// Lowercase, accent-free words of two or more chars, split on anything that
/// is not a letter or digit.
pub fn tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in text.chars().flat_map(char::to_lowercase).map(fold) {
        if c.is_alphanumeric() {
            cur.push(c);
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    out.push(cur);
    out.retain(|t| t.chars().count() >= 2);
    out
}

fn fold(c: char) -> char {
    match c {
        'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
        'ú' | 'ù' | 'û' | 'ü' => 'u',
        'ç' => 'c',
        'ñ' => 'n',
        c => c,
    }
}

/// The light stem: trailing `s` dropped, first 5 chars. `routers` → `route`,
/// `redes` → `rede`, `legendas` → `legen`.
fn stem(t: &str) -> String {
    let t = t.strip_suffix('s').filter(|r| r.len() >= 2).unwrap_or(t);
    t.chars().take(STEM).collect()
}

/// The stem as an index key, apart from exact words.
fn stem_term(t: &str) -> String {
    format!("~{}", stem(t))
}

/// Words that say nothing about which skill fits (English and Portuguese).
const STOP: &[&str] = &[
    "an",
    "and",
    "are",
    "as",
    "at",
    "be",
    "by",
    "for",
    "from",
    "how",
    "in",
    "into",
    "is",
    "it",
    "of",
    "on",
    "or",
    "the",
    "this",
    "to",
    "use",
    "used",
    "using",
    "when",
    "with",
    "you",
    "your",
    "skill",
    "skills",
    "want",
    "wants",
    "user",
    "do",
    "da",
    "de",
    "das",
    "dos",
    "em",
    "no",
    "na",
    "nos",
    "nas",
    "ao",
    "aos",
    "um",
    "uma",
    "para",
    "pra",
    "por",
    "com",
    "sem",
    "que",
    "como",
    "se",
    "eu",
    "me",
    "meu",
    "minha",
    "voce",
    "numa",
    "num",
    "isso",
    "este",
    "esta",
    "essa",
    "esse",
    "usar",
    "faca",
    "preciso",
    "quero",
    "certa",
    "certo",
    "qual",
    "oi",
    "ola",
    "ok",
    "so",
    "sim",
    "nao",
    "responda",
    "resposta",
    "obrigado",
    "hi",
    "hello",
    "thanks",
    "please",
    "yes",
    // articles and connectives
    "a",
    "o",
    "e",
    "os",
    "as",
    "ou",
    "mas",
    "nem",
    "ate",
    "apos",
    "sobre",
    "entre",
    "pelo",
    "pela",
    "pelos",
    "pelas",
    "cada",
    "todo",
    "toda",
    "todos",
    "tudo",
    "outro",
    "outros",
    "mais",
    "menos",
    "muito",
    "pouco",
    "tambem",
    "ja",
    "ainda",
    "aqui",
    "ali",
    "onde",
    "quando",
    "depois",
    "antes",
    "sempre",
    "nunca",
    "final",
    "seu",
    "sua",
    "seus",
    "suas",
    "isto",
    "aquilo",
    "ele",
    "ela",
    "eles",
    "elas",
    "vai",
    "vou",
    "tem",
    "ter",
    "ser",
    "estar",
    "estao",
    "esta",
    "foi",
    "sao",
    "pode",
    "podem",
    "deve",
    "devem",
    "existir",
    "tipo",
    "linhas",
    "linha",
    "pocas",
    "poucas",
    "parecido",
    "qualquer",
    "nada",
    "algo",
    "coisa",
    "coisas",
    // how a request is phrased, not what it is about
    "leia",
    "ler",
    "rode",
    "rodar",
    "execute",
    "corrija",
    "corrigir",
    "altere",
    "alterar",
    "mude",
    "mudar",
    "entregue",
    "entregar",
    "diga",
    "liste",
    "listar",
    "resuma",
    "resumo",
    "explique",
    "mostre",
    "veja",
    "ver",
    "faz",
    "fazer",
    "crie",
    "criar",
    "procure",
    "encontre",
    "passar",
    "passe",
    "funcionar",
    "precisa",
    "favor",
    "obrigada",
    // asking and reporting work, any topic
    "pedir",
    "pedi",
    "peco",
    "peca",
    "analisar",
    "analise",
    "analisa",
    "analyze",
    "analyse",
    "fiz",
    "feito",
    "fazendo",
    "varias",
    "varios",
    "mudanca",
    "mudancas",
    "oque",
    "chamada",
    "chamado",
];

/// A tiny Portuguese ↔ English glossary, applied to the query both ways, so a
/// Portuguese request reaches English descriptions and the reverse.
///
/// ponytail: ~40 common words, not a translator; the `skill_search` tool tells
/// the model to search in both languages, which is the real fix. Grow the list
/// when a miss shows up in practice.
const GLOSSARY: &[(&str, &str)] = &[
    ("legenda", "subtitles"),
    ("roteador", "router"),
    ("rede", "network"),
    ("comutador", "switch"),
    ("servidor", "server"),
    ("provedor", "isp"),
    ("fibra", "fiber"),
    ("transcrever", "transcribe"),
    ("transcricao", "transcription"),
    ("traduzir", "translate"),
    ("traducao", "translation"),
    ("imagem", "image"),
    ("planilha", "spreadsheet"),
    ("apresentacao", "presentation"),
    ("documento", "document"),
    ("arquivo", "file"),
    ("pasta", "folder"),
    ("senha", "password"),
    ("banco", "database"),
    ("diagrama", "diagram"),
    ("musica", "music"),
    ("jogo", "game"),
    ("navegador", "browser"),
    ("teste", "test"),
    ("depurar", "debug"),
    ("erro", "error"),
    ("implantar", "deploy"),
    ("agendar", "schedule"),
    ("tarefa", "task"),
    ("nota", "note"),
    ("pesquisa", "research"),
    ("buscar", "search"),
    ("codigo", "code"),
    ("revisao", "review"),
    ("anuncio", "ads"),
    ("vendas", "sales"),
    ("preco", "pricing"),
    ("concorrente", "competitor"),
    ("impressora", "printer"),
    ("bateria", "battery"),
    ("energia", "power"),
    ("baixar", "download"),
    ("correio", "email"),
    ("reuniao", "meeting"),
    ("tunel", "wireguard"),
    ("virtualizacao", "proxmox"),
    ("monitoramento", "zabbix"),
    ("alerta", "alert"),
    ("incidente", "incident"),
    ("lentidao", "latency"),
    ("queda", "outage"),
    ("sinal", "optical"),
    ("atenuacao", "attenuation"),
    ("firewall", "fortigate"),
    ("container", "docker"),
    ("disco", "disk"),
    ("memoria", "memory"),
];

/// The query's words, stop words out, each with its glossary twins (the word
/// itself first).
fn query_words(query: &str) -> Vec<Vec<String>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for w in tokens(query) {
        if STOP.contains(&w.as_str()) || !seen.insert(w.clone()) {
            continue;
        }
        // Whole word or its plural; a 5-char stem here would pair
        // "transcribe" with "translate".
        let is = |x: &str| {
            w == x
                || w.strip_suffix('s')
                    .is_some_and(|r| r == x || r.strip_suffix('e') == Some(x))
        };
        let mut alts = vec![w.clone()];
        for (pt, en) in GLOSSARY {
            if is(pt) {
                alts.push(en.to_string());
            } else if is(en) {
                alts.push(pt.to_string());
            }
        }
        // "roteador router" is one idea, not two.
        seen.extend(alts.iter().cloned());
        out.push(alts);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shapes of the 2026-12-08 orchestrator tasks: the backend ones
    /// name the frontend another agent builds, and still are backend work.
    #[test]
    fn a_backend_task_in_a_ui_project_is_backend_only() {
        let fix = "Projeto Tauri 2 em `src-tauri/`. Edite SOMENTE arquivos em `src-tauri/src/` \
            (outro agente edita o frontend). 1. `db.rs`: ordene por id. 2. `commands.rs`: \
            Argon2 em spawn_blocking. 3. `monitor.rs`: pule dispositivo excluído. \
            Rode cargo test e cargo clippy.";
        assert!(is_backend_only(fix));
        let create =
            "Crie o backend Rust (Tauri 2) do app desktop em `src-tauri` (outro agente cria \
            o frontend: package.json, vite, src/, index.html). Arquivos: Cargo.toml, build.rs, \
            src/main.rs, src/lib.rs, src/db.rs (rusqlite bundled), src/monitor.rs (tokio), \
            src/auth.rs. Rode cargo test.";
        assert!(is_backend_only(create));
        let front =
            "Crie o frontend React + TypeScript em `src/`: App.tsx, components/DeviceList.tsx, \
            components/LatencyChart.tsx, styles.css com tema escuro. Os comandos do backend Rust \
            são list_devices e test_now.";
        assert!(!is_backend_only(front));
        // A whole app names both sides: a UI request, design skills apply.
        let app = "Crie um aplicativo desktop com Tauri 2 (backend Rust) e frontend React + \
            TypeScript + Vite. Interface em português, tema escuro, tela de desbloqueio, gráfico \
            em SVG. Testes Rust com cargo test e rusqlite.";
        assert!(!is_backend_only(app));
        // A PyQt window is Python: no `.py` counts as backend.
        assert!(!is_backend_only(
            "edite main.py, janela.py e estilos.py para melhorar a tela"
        ));
    }

    #[test]
    fn a_network_request_needs_two_network_words() {
        assert!(is_network_request("liberar syslog no firewall da MikroTik"));
        assert!(is_network_request("nat nat no concentrador"));
        assert!(!is_network_request("corrija o teste de firewall"));
        assert!(!is_network_request("refatore o parser em Rust"));
        assert!(is_ui_request("crie um site para uma casa de temporada"));
        assert!(is_ui_request("faz uma landing pra minha loja"));
        assert!(is_ui_request("capriche no design da interface"));
        assert!(!is_ui_request("corrija o css"));
        assert!(!is_ui_request("olha o painel do grafana"));
        assert!(!is_ui_request("refatore o parser em Rust"));
        assert!(is_desktop_ui_request("crie uma interface em PySide6"));
        assert!(is_desktop_ui_request(
            "melhore a GUI do programa em Tkinter"
        ));
        assert!(is_desktop_ui_request("review my desktop app menu bar"));
        assert!(is_desktop_ui_request("make a Tauri app"));
        // A toolkit alone, or a desktop word with no UI or making word: no.
        assert!(!is_desktop_ui_request(
            "qual versão do egui está no Cargo.lock"
        ));
        assert!(!is_desktop_ui_request(
            "agende a janela de manutenção do desktop do NOC"
        ));
        assert!(!is_desktop_ui_request(
            "corrija o erro de compilação no parser em Rust"
        ));
    }

    #[test]
    fn a_network_map_screen_request_is_recognized() {
        // The real request that produced the unreadable map.
        assert!(is_network_map_request(
            "icones de submapas ficaram pequenos demais, conexoes estao horriveis, design geral do mapa esta ruim"
        ));
        assert!(is_network_map_request(
            "redesenhe a topologia no app com cores legíveis"
        ));
        // A map without a look word is network work, not a screen.
        assert!(!is_network_map_request(
            "qual o mapa de VLANs do site centro"
        ));
        assert!(!is_network_map_request(
            "melhore o visual do formulário de login"
        ));
    }

    fn scratch() -> PathBuf {
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    /// Real names and descriptions from the Hermes library, short bodies.
    const FIXTURE: &[(&str, &str, &str)] = &[
        ("mikrotik-routeros-cli", "Use when accessing a MikroTik RouterOS device via SSH.", "# MikroTik RouterOS over SSH\nLog into a RouterOS device, inspect it, apply config."),
        ("mikrotik-ssh-mkcli", "Consultar/validar MikroTik via SSH com a tool Go mkcli.", "# mkcli\nFerramenta Go para consultas."),
        ("network-gear-ssh", "Use when SSH to legacy network hardware (Huawei, Cisco).", "# Legacy SSH\nOld ciphers and kex."),
        ("huawei-ma5800-olt-ops", "Use when operating a Huawei MA5800 OLT (ONT, VLAN, save).", "# Huawei MA5800\nONT provisioning, service-port, save."),
        ("isp-gpon-olt", "Use when helping with ISP GPON/FTTH networks (OLTs routers).", "# Redes ISP — GPON/FTTH e Roteadores\nOLTs GPON (VSOL, Parks, Huawei)."),
        ("cisco-iosxe-bng-ops", "Use when operating a Cisco ASR/IOS-XE ISP router (BNG).", "# Cisco BNG\nPPPoE sessions."),
        ("video-subtitles", "Use when generating subtitles for video files.", "# Video subtitles\nTranscribe audio, translate, deliver .srt beside each video."),
        ("stash-subtitles-pt-br", "Use when subtitling Stash videos to PT-BR.", "# Legendas PT-BR para a biblioteca Stash\nGemini transcreve, DeepSeek traduz, Whisper sincroniza."),
        ("audio-transcription", "Use when transcribing audio to text: whisper large-v3.", "# Audio transcription\nwhisper large-v3 locally."),
        ("youtube-content", "YouTube transcripts to summaries, threads, blogs.", "# YouTube\nFetch transcript."),
        ("ab-testing", "When the user wants to plan, design, or implement an A/B test or experiment.", "# A/B tests\nHypothesis, sample size."),
        ("minecraft-server-hosting", "Use when hosting a Minecraft Java server on Linux.", "# Minecraft\nJava server, systemd."),
        ("xlsx", "Create, read, edit Excel .xlsx workbooks and CSVs.", "# Excel\nopenpyxl."),
        ("github-pr-workflow", "GitHub PR lifecycle: branch, commit, open, CI, merge.", "# PRs\ngh pr create."),
    ];

    fn fixture() -> (tempfile::TempDir, Library) {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let lib = Library::open(tmp.path().join("skills")).unwrap();
        for (name, desc, body) in FIXTURE {
            add(&lib, tmp.path(), name, desc, body);
        }
        (tmp, lib)
    }

    fn add(lib: &Library, tmp: &std::path::Path, name: &str, desc: &str, body: &str) {
        let src = tmp.join("src").join(name);
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: \"{desc}\"\n---\n\n{body}\n"),
        )
        .unwrap();
        lib.install(&src, "t").unwrap();
    }

    fn names(lib: &Library, q: &str) -> Vec<String> {
        search(lib, q, 8).into_iter().map(|h| h.name).collect()
    }

    #[test]
    fn words_are_lowercased_unaccented_and_split_on_hyphens() {
        assert_eq!(
            tokens("Configuração do Roteador-MikroTik, legendas!"),
            ["configuracao", "do", "roteador", "mikrotik", "legendas"]
        );
        assert_eq!(stem("routers"), "route");
        assert_eq!(stem("redes"), stem("rede"));
    }

    #[test]
    fn rankings_put_the_right_skill_on_top() {
        let (_t, lib) = fixture();
        assert_eq!(
            names(&lib, "mikrotik routeros ssh")[0],
            "mikrotik-routeros-cli"
        );
        let olt = names(&lib, "olt huawei gpon");
        assert!(olt[..3].iter().any(|n| n.contains("olt")), "{olt:?}");
        assert_eq!(names(&lib, "legenda de vídeo")[0], "video-subtitles");
        assert_eq!(names(&lib, "subtitles")[0], "video-subtitles");
        // Accents and Portuguese: "transcrição de áudio" reaches the English one.
        assert_eq!(
            names(&lib, "transcrição de áudio")[0],
            "audio-transcription"
        );
        // Stems: a plural finds the singular.
        assert!(names(&lib, "roteadores")
            .iter()
            .any(|n| n == "isp-gpon-olt"));
    }

    #[test]
    fn a_hit_says_why_and_nonsense_finds_nothing() {
        let (_t, lib) = fixture();
        let top = &search(&lib, "mikrotik ssh", 3)[0];
        assert_eq!(top.matched, ["mikrotik", "ssh"]);
        assert!(search(&lib, "qwertyuiop", 8).is_empty());
        assert!(search(&lib, "", 8).is_empty());
        assert!(search(&lib, "oi, responda só 'ok'", 8).is_empty());
        // A word and its glossary twin count once.
        let both = &search(&lib, "roteador router", 1)[0];
        assert_eq!(both.matched.len(), 1, "{both:?}");
        assert_eq!(search(&lib, "ssh", 2).len(), 2);
    }

    /// A long request is mostly phrasing ("leia", "corrija", "até passar"):
    /// those words used to pile up on a skill whose body shares them, and a
    /// CI skill outranked the security one on a security review.
    #[test]
    fn phrasing_words_do_not_outrank_what_the_request_is_about() {
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let lib = Library::open(tmp.path().join("skills")).unwrap();
        add(
            &lib,
            tmp.path(),
            "ci-no-loop",
            "Use quando o CI falhar ou os checks do PR ficarem vermelhos.",
            "# CI\nLeia o log, corrija o código, rode os testes até passar e diga o que mudou.",
        );
        add(
            &lib,
            tmp.path(),
            "security-audit",
            "Security review of codebases and APIs: injection, path traversal, secrets.",
            "# Security audit\nReview the service before production.",
        );
        let q = "Leia o código, corrija até os testes passarem e revise a segurança contra \
                 injection e path traversal antes de ir para produção. Diga o que mudou.";
        assert_eq!(
            names(&lib, q)[0],
            "security-audit",
            "{:?}",
            search(&lib, q, 3)
        );
    }

    /// The chart skill (zerith-dev plugin) leads a chart request, ahead of
    /// the general interface skills that also name "painel" and "React".
    #[test]
    fn a_chart_request_ranks_the_chart_skill_first() {
        fn description(skill_md: &str) -> String {
            skill_md
                .lines()
                .find_map(|l| l.strip_prefix("description: "))
                .unwrap()
                .trim_matches('"')
                .to_string()
        }
        let tmp = tempfile::tempdir_in(scratch()).unwrap();
        let lib = Library::open(tmp.path().join("skills")).unwrap();
        for (name, md) in [
            (
                "chart-design",
                include_str!("../../../plugins/zerith-dev/skills/chart-design/SKILL.md"),
            ),
            (
                "gui-engineering",
                include_str!("../../../plugins/zerith-dev/skills/gui-engineering/SKILL.md"),
            ),
        ] {
            add(&lib, tmp.path(), name, &description(md), "# corpo");
        }
        add(
            &lib,
            tmp.path(),
            "frontend-design",
            "Create distinctive, production-grade frontend interfaces with high design quality.",
            "# corpo",
        );
        for q in [
            "gráfico de latência do dispositivo selecionado em SVG próprio",
            "os rótulos do eixo do gráfico estão sobrepostos",
            "painel com indicadores e gráfico de tráfego por interface",
        ] {
            assert_eq!(
                names(&lib, q)[0],
                "chart-design",
                "{q}: {:?}",
                search(&lib, q, 3)
            );
        }
    }

    #[test]
    fn the_cache_sees_a_new_skill() {
        let (t, lib) = fixture();
        assert!(search(&lib, "zebra", 8).is_empty());
        assert_eq!(count(&lib), FIXTURE.len());
        add(
            &lib,
            t.path(),
            "zebra-printer",
            "Use when printing labels on a Zebra printer.",
            "# ZPL",
        );
        assert_eq!(names(&lib, "zebra")[0], "zebra-printer");
        assert_eq!(count(&lib), FIXTURE.len() + 1);
        lib.set_status("zebra-printer", crate::Status::Disabled)
            .unwrap();
        assert!(search(&lib, "zebra", 8).is_empty());
    }

    #[test]
    fn the_category_comes_from_the_hermes_folder() {
        assert_eq!(
            folder_category(r"hermes:C:\h\skills\networking\mikrotik-routeros-cli"),
            "networking"
        );
        assert_eq!(folder_category(r"hermes:C:\h\skills\ab-testing"), "");
        assert_eq!(folder_category("t"), "");
        assert_eq!(
            folder_category(r"plugin:C:\z\plugins\installed\zerith-infra\skills\mudanca-segura"),
            "zerith-infra"
        );
    }

    /// The imported 307-skill library, when this checkout has it (not in git).
    #[test]
    fn the_real_hermes_library_ranks_when_present() {
        let root =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/home-hermes/skills");
        if !root.join("manifest.json").is_file() {
            return;
        }
        let lib = Library::open(root).unwrap();
        for (q, want, top) in [
            ("mikrotik routeros ssh", "mikrotik-routeros-cli", 1),
            ("olt huawei gpon", "olt", 3),
            ("legenda de video", "video-subtitles", 1),
            ("subtitles", "video-subtitles", 1),
        ] {
            let got = names(&lib, q);
            assert!(got[..top].iter().any(|n| n.contains(want)), "{q}: {got:?}");
        }
    }
}
