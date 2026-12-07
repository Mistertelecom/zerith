//! The platform-free half of `desktop_inspect read`: UI Automation nodes and
//! OCR words in, text in reading order out.
//!
//! - [`nodes_to_items`]: one label per control, with its state (`[x] Remember`,
//!   `Host: [172.20.40.2]`, `[OK] (disabled)`); title and scroll bars dropped.
//! - [`fix_ocr`]: the characters OCR swaps in codes and addresses (O/0, l/1,
//!   S/5...) fixed from the word itself (`172.2O.40.2`, `gponI/2`) and from the
//!   other rows of the same table column (`HWTCOOOOO` under `HWTC00002`).
//! - [`fuse`]: OCR only where UI Automation has no text, so nothing is said
//!   twice; custom-drawn apps (Tkinter, canvases) still come out whole.
//! - [`render`]: items grouped into lines by vertical overlap, columns kept
//!   apart, blocks separated by a blank line.

/// A box in window pixels (origin: the window's top-left corner).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    fn right(&self) -> f32 {
        self.x + self.w
    }
    fn bottom(&self) -> f32 {
        self.y + self.h
    }
    fn area(&self) -> f32 {
        self.w.max(0.0) * self.h.max(0.0)
    }
    pub fn is_empty(&self) -> bool {
        self.w < 1.0 || self.h < 1.0
    }
    fn overlap(&self, o: &Rect) -> f32 {
        let w = self.right().min(o.right()) - self.x.max(o.x);
        let h = self.bottom().min(o.bottom()) - self.y.max(o.y);
        if w <= 0.0 || h <= 0.0 {
            0.0
        } else {
            w * h
        }
    }
    fn union(&self, o: &Rect) -> Rect {
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        Rect::new(
            x,
            y,
            self.right().max(o.right()) - x,
            self.bottom().max(o.bottom()) - y,
        )
    }
}

/// A piece of text placed on the window.
#[derive(Debug)]
pub(crate) struct Item {
    pub rect: Rect,
    pub text: String,
}

/// One OCR word; `line` is the OCR line it came in.
#[derive(Clone, Debug)]
pub(crate) struct Word {
    pub rect: Rect,
    pub text: String,
    pub line: usize,
}

/// UI Automation control types (`UIA_*ControlTypeId`).
pub(crate) mod ct {
    pub const BUTTON: i32 = 50000;
    pub const CHECK_BOX: i32 = 50002;
    pub const COMBO_BOX: i32 = 50003;
    pub const EDIT: i32 = 50004;
    pub const HYPERLINK: i32 = 50005;
    pub const IMAGE: i32 = 50006;
    pub const LIST_ITEM: i32 = 50007;
    pub const LIST: i32 = 50008;
    pub const MENU: i32 = 50009;
    pub const MENU_BAR: i32 = 50010;
    pub const MENU_ITEM: i32 = 50011;
    pub const PROGRESS_BAR: i32 = 50012;
    pub const RADIO_BUTTON: i32 = 50013;
    pub const SCROLL_BAR: i32 = 50014;
    pub const SLIDER: i32 = 50015;
    pub const SPINNER: i32 = 50016;
    pub const STATUS_BAR: i32 = 50017;
    pub const TAB: i32 = 50018;
    pub const TAB_ITEM: i32 = 50019;
    pub const TEXT: i32 = 50020;
    pub const TOOL_BAR: i32 = 50021;
    pub const TREE: i32 = 50023;
    pub const TREE_ITEM: i32 = 50024;
    pub const CUSTOM: i32 = 50025;
    pub const GROUP: i32 = 50026;
    pub const DATA_GRID: i32 = 50028;
    pub const DATA_ITEM: i32 = 50029;
    pub const DOCUMENT: i32 = 50030;
    pub const SPLIT_BUTTON: i32 = 50031;
    pub const WINDOW: i32 = 50032;
    pub const PANE: i32 = 50033;
    pub const HEADER: i32 = 50034;
    pub const HEADER_ITEM: i32 = 50035;
    pub const TABLE: i32 = 50036;
    pub const TITLE_BAR: i32 = 50037;
}

/// A UI Automation element, in pre-order (`depth` 0 is the window itself).
#[derive(Clone, Debug, Default)]
pub(crate) struct Node {
    pub ctype: i32,
    pub name: String,
    pub value: Option<String>,
    pub rect: Rect,
    pub offscreen: bool,
    pub enabled: bool,
    pub focused: bool,
    pub password: bool,
    /// ToggleState: 0 off, 1 on, 2 indeterminate.
    pub toggle: Option<i32>,
    pub selected: Option<bool>,
    /// ExpandCollapseState: 0 collapsed, 1 expanded, 2 partial, 3 leaf.
    pub expand: Option<i32>,
    /// RangeValue: value, minimum, maximum.
    pub range: Option<(f64, f64, f64)>,
    pub depth: usize,
    pub children: usize,
}

/// Elements that hold others: their box covers their children, so it never
/// hides OCR text, and their name (a group caption) sits on their top edge.
fn is_container(t: i32) -> bool {
    matches!(
        t,
        ct::WINDOW
            | ct::PANE
            | ct::GROUP
            | ct::CUSTOM
            | ct::LIST
            | ct::TREE
            | ct::TABLE
            | ct::DATA_GRID
            | ct::TAB
            | ct::TOOL_BAR
            | ct::MENU
            | ct::MENU_BAR
            | ct::HEADER
            | ct::STATUS_BAR
    )
}

/// One line, inner whitespace collapsed.
fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// How a control reads on the page; `None` for the ones with nothing to say.
fn label(n: &Node) -> Option<String> {
    let name = one_line(&n.name);
    let raw_value = n.value.as_deref().unwrap_or("");
    let value = one_line(raw_value);
    let named = |s: &str| (!s.is_empty()).then(|| s.to_string());
    let field = |shown: String| {
        if name.is_empty() || name == value {
            format!("[{shown}]")
        } else {
            format!("{name}: [{shown}]")
        }
    };
    let base = match n.ctype {
        ct::BUTTON => named(&name).map(|s| format!("[{s}]")),
        ct::SPLIT_BUTTON => named(&name).map(|s| format!("[{s} ▾]")),
        ct::HYPERLINK => named(&name).map(|s| format!("{s} (link)")),
        // Windows hides a password box's value from UI Automation: whether it
        // is filled cannot be known, and its text is never read.
        ct::EDIT | ct::DOCUMENT => Some(field(if n.password {
            "password".to_string()
        } else if raw_value.trim().is_empty() {
            " ".to_string()
        } else if raw_value.contains('\n') {
            // A text area: its lines stay lines.
            clip(raw_value.trim_end(), 3000)
        } else {
            clip(&value, 500)
        })),
        ct::COMBO_BOX => Some(field(format!("{value} ▾").trim_start().to_string())),
        ct::CHECK_BOX => Some(format!(
            "{} {name}",
            match n.toggle {
                Some(1) => "[x]",
                Some(2) => "[-]",
                _ => "[ ]",
            }
        )),
        ct::RADIO_BUTTON => Some(format!(
            "{} {name}",
            if n.selected == Some(true) {
                "(•)"
            } else {
                "( )"
            }
        )),
        ct::SLIDER | ct::PROGRESS_BAR | ct::SPINNER => {
            let shown = match n.range {
                Some((v, lo, hi)) => format!("{} ({}–{})", num(v), num(lo), num(hi)),
                None => value.clone(),
            };
            (!shown.is_empty() || !name.is_empty()).then(|| {
                if name.is_empty() {
                    shown
                } else {
                    format!("{name}: {shown}")
                }
            })
        }
        ct::TREE_ITEM => named(&name).map(|s| match n.expand {
            Some(0) => format!("+ {s}"),
            Some(1) => format!("- {s}"),
            _ => s,
        }),
        ct::WINDOW => named(&name).map(|s| format!("[window: {s}]")),
        ct::TEXT => named(if name.is_empty() { &value } else { &name }),
        ct::LIST_ITEM
        | ct::DATA_ITEM
        | ct::MENU_ITEM
        | ct::TAB_ITEM
        | ct::HEADER_ITEM
        | ct::STATUS_BAR
        | ct::GROUP => named(&name),
        ct::PANE | ct::CUSTOM if n.children == 0 => {
            named(if name.is_empty() { &value } else { &name })
        }
        _ => None,
    }?;
    let mut s = base;
    if n.selected == Some(true) && n.ctype != ct::RADIO_BUTTON {
        s.push_str(" (selected)");
    }
    if !n.enabled {
        s.push_str(" (disabled)");
    }
    if n.focused {
        s.push_str(" (focused)");
    }
    Some(s)
}

fn num(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.2}")
    }
}

/// The labels of `nodes` and the boxes where the app's own text is already
/// known (for [`fuse`]). The window node itself and the title and scroll
/// bars (Minimize, Close, Line up...) are left out.
pub(crate) fn nodes_to_items(nodes: &[Node]) -> (Vec<Item>, Vec<Rect>) {
    let mut items = Vec::new();
    let mut covered = Vec::new();
    let mut skip_below: Option<usize> = None;
    // Text of the labelled ancestors: a child repeating it (a list item and
    // its inner text) is said once.
    let mut said: Vec<(usize, String)> = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        if let Some(d) = skip_below {
            if n.depth > d {
                continue;
            }
            skip_below = None;
        }
        said.retain(|(d, _)| *d < n.depth);
        if matches!(n.ctype, ct::TITLE_BAR | ct::SCROLL_BAR) {
            skip_below = Some(n.depth);
            continue;
        }
        if i == 0 || n.offscreen || n.rect.is_empty() {
            continue;
        }
        let own = if n.name.trim().is_empty() {
            n.value.as_deref().unwrap_or("").trim()
        } else {
            n.name.trim()
        };
        let own = one_line(own);
        if matches!(n.ctype, ct::EDIT | ct::DOCUMENT | ct::COMBO_BOX)
            || (!own.is_empty() && !is_container(n.ctype))
        {
            covered.push(n.rect);
        }
        if !own.is_empty()
            && matches!(n.ctype, ct::TEXT | ct::IMAGE)
            && said.iter().any(|(_, t)| *t == own)
        {
            continue;
        }
        if let Some(text) = label(n) {
            let rect = if is_container(n.ctype) {
                // The caption, not the whole area.
                Rect::new(n.rect.x, n.rect.y, n.rect.w, n.rect.h.min(18.0))
            } else {
                n.rect
            };
            items.push(Item { rect, text });
            said.push((n.depth, own));
        }
    }
    drop_echoed_labels(&mut items);
    (items, covered)
}

/// A label whose text a field right next to it already carries as its name
/// (`Host` beside `Host: [10.0.0.1]`): WinForms and Win32 name a field after
/// the label before it, so the label would be said twice.
fn drop_echoed_labels(items: &mut Vec<Item>) {
    let fields: Vec<(Rect, String)> = items
        .iter()
        .filter_map(|i| {
            let (name, _) = i.text.split_once(": [")?;
            Some((i.rect, name.to_string()))
        })
        .collect();
    items.retain(|i| {
        !fields.iter().any(|(r, name)| {
            *name == i.text
                && !i.text.contains(": [")
                && (i.rect.y - r.y).abs() <= r.h.max(i.rect.h)
                && (r.x - i.rect.right()).abs() <= 3.0 * r.h.max(12.0)
        })
    });
}

/// OCR words outside every `covered` box, joined back into the phrases of
/// their OCR line (a wide gap starts a new piece: another column).
pub(crate) fn fuse(words: Vec<Word>, covered: &[Rect]) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::new();
    let mut last_line = usize::MAX;
    for w in words {
        let area = w.rect.area().max(1.0);
        if covered.iter().any(|c| c.overlap(&w.rect) / area >= 0.5) {
            last_line = usize::MAX;
            continue;
        }
        if let Some(prev) = out.last_mut() {
            let gap = w.rect.x - prev.rect.right();
            if w.line == last_line && gap <= 1.2 * w.rect.h.max(prev.rect.h) {
                prev.text.push(' ');
                prev.text.push_str(&w.text);
                prev.rect = prev.rect.union(&w.rect);
                continue;
            }
        }
        last_line = w.line;
        out.push(Item {
            rect: w.rect,
            text: w.text,
        });
    }
    out
}

/// The items as lines of text in reading order.
pub(crate) fn render(mut items: Vec<Item>) -> String {
    items.retain(|i| !i.text.trim().is_empty());
    if items.is_empty() {
        return String::new();
    }
    let mut heights: Vec<f32> = items.iter().map(|i| i.rect.h.max(1.0)).collect();
    heights.sort_by(f32::total_cmp);
    let med = heights[heights.len() / 2];
    items.sort_by(|a, b| {
        a.rect
            .y
            .total_cmp(&b.rect.y)
            .then(a.rect.x.total_cmp(&b.rect.x))
    });

    struct Line {
        top: f32,
        bottom: f32,
        /// A tall item (a text area): it shares its line with nothing.
        solo: bool,
        items: Vec<Item>,
    }
    let mut lines: Vec<Line> = Vec::new();
    for it in items {
        let (top, bottom, h) = (it.rect.y, it.rect.bottom(), it.rect.h.max(1.0));
        let solo = h > 2.5 * med || it.text.contains('\n');
        let best = if solo {
            None
        } else {
            // Lines arrive sorted by top: only the last few can overlap.
            lines
                .iter_mut()
                .rev()
                .take(8)
                .filter(|l| !l.solo)
                .filter_map(|l| {
                    let ov = bottom.min(l.bottom) - top.max(l.top);
                    (ov > 0.0 && ov >= 0.5 * h.min(l.bottom - l.top)).then_some((ov, l))
                })
                .max_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, l)| l)
        };
        match best {
            Some(l) => {
                l.top = l.top.min(top);
                l.bottom = l.bottom.max(bottom);
                l.items.push(it);
            }
            None => lines.push(Line {
                top,
                bottom,
                solo,
                items: vec![it],
            }),
        }
    }
    lines.sort_by(|a, b| a.top.total_cmp(&b.top));

    let mut out = String::new();
    let mut prev_bottom: Option<f32> = None;
    for mut l in lines {
        if prev_bottom.is_some_and(|pb| l.top - pb > 1.2 * med) {
            out.push('\n');
        }
        l.items.sort_by(|a, b| a.rect.x.total_cmp(&b.rect.x));
        let mut row = String::new();
        let mut last_right: Option<f32> = None;
        for it in &l.items {
            if let Some(r) = last_right {
                row.push_str(if it.rect.x - r > 1.5 * med {
                    "   "
                } else {
                    " "
                });
            }
            row.push_str(it.text.trim());
            last_right = Some(it.rect.right());
        }
        out.push_str(row.trim_end());
        out.push('\n');
        prev_bottom = Some(prev_bottom.map_or(l.bottom, |pb| pb.max(l.bottom)));
    }
    out
}

// ---------------------------------------------------------------- OCR fixes

/// Letters OCR reads where a digit was, safe to turn into that digit when a
/// digit or a separator sits right next to them.
fn strong(c: char) -> Option<char> {
    match c {
        'O' | 'o' => Some('0'),
        'l' | 'I' | '|' => Some('1'),
        _ => None,
    }
}

/// Every look-alike, for the stricter contexts (between two digits, or the
/// same column of a table holding digits).
fn look_alike(c: char) -> Option<char> {
    strong(c).or(match c {
        'D' | 'Q' => Some('0'),
        'i' | '!' => Some('1'),
        'S' => Some('5'),
        'B' => Some('8'),
        'Z' => Some('2'),
        _ => None,
    })
}

fn is_sep(c: char) -> bool {
    matches!(c, '.' | '/' | ':' | '-' | ',')
}

/// Look-alikes inside one word, repeated until nothing changes:
/// - between two digits, any look-alike is a digit (`1O2`, `4S5`);
/// - in a mostly numeric word (2+ digits, more digits than letters), a strong
///   one next to a digit at the word's edge or a separator (`172.2O.40.2`);
/// - next to a separator whose other side is a digit (`gponI/2`, `1/O`).
///
/// `I2C`, `2D` and `O2` stay: one digit and letters around it is a name.
fn fix_word(chars: &mut [char]) -> usize {
    let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
    let mut fixed = 0;
    loop {
        let digits = chars.iter().filter(|c| c.is_ascii_digit()).count();
        let letters = chars.iter().filter(|c| c.is_alphabetic()).count();
        let numeric = digits >= 2 && digits > letters;
        let mut changed = false;
        for i in 0..chars.len() {
            let at = |j: Option<usize>| j.and_then(|j| chars.get(j).copied());
            let (prev, next) = (at(i.checked_sub(1)), at(Some(i + 1)));
            let edge = |c: Option<char>| c.is_none_or(is_sep);
            let to = if digit(prev) && digit(next) {
                look_alike(chars[i])
            } else if (numeric && ((digit(prev) && edge(next)) || (edge(prev) && digit(next))))
                || (prev.is_some_and(is_sep)
                    && digit(at(i.checked_sub(2)))
                    && (edge(next) || digit(next)))
                || (next.is_some_and(is_sep)
                    && digit(at(Some(i + 2)))
                    && (edge(prev)
                        || digit(prev)
                        || (next == Some('/')
                            && prev.is_some_and(|p| p.is_lowercase())
                            && chars[i].is_uppercase())))
            {
                strong(chars[i])
            } else {
                None
            };
            if let Some(d) = to {
                chars[i] = d;
                fixed += 1;
                changed = true;
            }
        }
        if !changed {
            return fixed;
        }
    }
}

/// What [`fix_ocr`] did.
#[derive(Debug, Default)]
pub(crate) struct Fixes {
    pub changed: usize,
    /// Words still mixing digits with look-alike letters: worth a check.
    pub unsure: Vec<String>,
}

/// Fixes the look-alike characters of `words` in place: first each word on
/// its own ([`fix_word`]), then each column of a table against its other
/// rows. A word with 2+ aligned rows of the same length (same left or right
/// edge, same height, other lines) takes a digit wherever most of them have
/// one, as long as its plain letters match theirs (`HWTCOOOOO` under
/// `HWTC00002`, `HWTC00003` becomes `HWTC00000`; `Total` above `12345` stays).
pub(crate) fn fix_ocr(words: &mut [Word]) -> Fixes {
    let mut fixes = Fixes::default();
    let mut chars: Vec<Vec<char>> = words.iter().map(|w| w.text.chars().collect()).collect();
    for c in &mut chars {
        fixes.changed += fix_word(c);
    }

    let snapshot = chars.clone();
    for i in 0..words.len() {
        let me = &snapshot[i];
        if !me.iter().any(|c| look_alike(*c).is_some()) {
            continue;
        }
        let w = &words[i];
        let tol = 0.8 * w.rect.h.max(4.0);
        let sibs: Vec<&Vec<char>> = (0..words.len())
            .filter(|&j| {
                let o = &words[j];
                j != i
                    && o.line != w.line
                    && snapshot[j].len() == me.len()
                    && ((o.rect.x - w.rect.x).abs() <= tol
                        || (o.rect.right() - w.rect.right()).abs() <= tol)
                    && (o.rect.h - w.rect.h).abs() <= 0.35 * w.rect.h.max(4.0)
            })
            .map(|j| &snapshot[j])
            .collect();
        if sibs.len() < 2 {
            continue;
        }
        // Same pattern: the plain letters of this word are the column's too.
        let same_shape = me.iter().enumerate().all(|(k, c)| {
            !c.is_alphabetic()
                || look_alike(*c).is_some()
                || 2 * sibs.iter().filter(|s| s[k] == *c).count() >= sibs.len()
        });
        if !same_shape {
            continue;
        }
        for (k, c) in me.iter().enumerate() {
            let Some(d) = look_alike(*c) else { continue };
            let digits = sibs.iter().filter(|s| s[k].is_ascii_digit()).count();
            if digits >= 2 && 2 * digits > sibs.len() {
                chars[i][k] = d;
                fixes.changed += 1;
            }
        }
    }

    for (w, c) in words.iter_mut().zip(chars) {
        let mixed = c.windows(2).any(|p| {
            (p[0].is_ascii_digit() && strong(p[1]).is_some())
                || (strong(p[0]).is_some() && p[1].is_ascii_digit())
        });
        w.text = c.into_iter().collect();
        if mixed && fixes.unsure.len() < 8 && !fixes.unsure.contains(&w.text) {
            fixes.unsure.push(w.text.clone());
        }
    }
    fixes
}

// ------------------------------------------------------- click and type

/// The control type a model names in `control` ("button", "edit"…).
pub(crate) fn control_type(word: &str) -> Option<i32> {
    let w: String = word
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    Some(match w.as_str() {
        "button" | "botao" | "botão" => ct::BUTTON,
        "edit" | "textbox" | "input" | "field" | "campo" => ct::EDIT,
        "checkbox" => ct::CHECK_BOX,
        "radio" | "radiobutton" => ct::RADIO_BUTTON,
        "combobox" | "select" | "dropdown" => ct::COMBO_BOX,
        "link" | "hyperlink" => ct::HYPERLINK,
        "listitem" | "item" => ct::LIST_ITEM,
        "menuitem" => ct::MENU_ITEM,
        "tab" | "tabitem" => ct::TAB_ITEM,
        "treeitem" => ct::TREE_ITEM,
        "dataitem" | "row" => ct::DATA_ITEM,
        "text" => ct::TEXT,
        _ => return None,
    })
}

/// A short word for a control type, for the result line.
pub(crate) fn kind_name(t: i32) -> &'static str {
    match t {
        ct::BUTTON | ct::SPLIT_BUTTON => "button",
        ct::EDIT => "edit",
        ct::CHECK_BOX => "checkbox",
        ct::RADIO_BUTTON => "radio",
        ct::COMBO_BOX => "combobox",
        ct::HYPERLINK => "link",
        ct::LIST_ITEM => "listitem",
        ct::MENU_ITEM => "menuitem",
        ct::TAB_ITEM => "tab",
        ct::TREE_ITEM => "treeitem",
        ct::DATA_ITEM => "row",
        ct::TEXT => "text",
        ct::DOCUMENT => "document",
        _ => "control",
    }
}

/// What a control can be aimed at by: `click` wants something to press,
/// `type` a box that holds text.
pub(crate) fn fits(t: i32, typing: bool) -> bool {
    if typing {
        matches!(t, ct::EDIT | ct::COMBO_BOX | ct::DOCUMENT | ct::SPINNER)
    } else {
        matches!(
            t,
            ct::BUTTON
                | ct::SPLIT_BUTTON
                | ct::HYPERLINK
                | ct::MENU_ITEM
                | ct::LIST_ITEM
                | ct::TAB_ITEM
                | ct::CHECK_BOX
                | ct::RADIO_BUTTON
                | ct::TREE_ITEM
                | ct::DATA_ITEM
                | ct::COMBO_BOX
        )
    }
}

/// A control whose name matched, as `click`/`type` sees it.
#[derive(Clone, Debug)]
pub(crate) struct Candidate {
    pub ctype: i32,
    pub name: String,
    pub enabled: bool,
    pub offscreen: bool,
}

/// The order `click` and `type` try the controls whose name contains
/// `want`: the exact name first, then enabled and on screen, then the kind
/// of control the action is for; document order breaks ties.
pub(crate) fn rank(cands: &[Candidate], want: &str, typing: bool) -> Vec<usize> {
    let w = want.trim().to_lowercase();
    let mut idx: Vec<usize> = (0..cands.len())
        .filter(|&i| cands[i].name.to_lowercase().contains(&w))
        .collect();
    idx.sort_by_key(|&i| {
        let c = &cands[i];
        (
            c.name.trim().to_lowercase() != w,
            !c.enabled,
            c.offscreen,
            !fits(c.ctype, typing),
        )
    });
    idx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(ctype: i32, name: &str) -> Candidate {
        Candidate {
            ctype,
            name: name.into(),
            enabled: true,
            offscreen: false,
        }
    }

    #[test]
    fn click_prefers_the_exact_enabled_button_and_type_the_edit_box() {
        let c = vec![
            cand(ct::TEXT, "Senha de acesso"),
            cand(ct::EDIT, "Senha"),
            Candidate {
                enabled: false,
                ..cand(ct::BUTTON, "Salvar")
            },
            cand(ct::BUTTON, "Salvar dispositivo"),
            cand(ct::BUTTON, "Salvar"),
        ];
        // An exact name beats a longer one, and an enabled control a
        // disabled one with the same name.
        assert_eq!(rank(&c, "salvar", false), vec![4, 2, 3]);
        // Typing lands in the edit box, not the label beside it.
        assert_eq!(rank(&c, "senha", true)[0], 1);
        assert_eq!(rank(&c, "Senha de", true), vec![0]);
        assert!(rank(&c, "excluir", false).is_empty());
    }

    #[test]
    fn control_words_map_to_uia_types() {
        assert_eq!(control_type("Button"), Some(ct::BUTTON));
        assert_eq!(control_type("text_box"), Some(ct::EDIT));
        assert_eq!(control_type("list-item"), Some(ct::LIST_ITEM));
        assert_eq!(control_type("botão"), Some(ct::BUTTON));
        assert_eq!(control_type("widget"), None);
        assert_eq!(kind_name(ct::EDIT), "edit");
    }

    fn word(text: &str, x: f32, y: f32, line: usize) -> Word {
        Word {
            rect: Rect::new(x, y, 8.0 * text.len() as f32, 14.0),
            text: text.into(),
            line,
        }
    }

    fn fixed(s: &str) -> String {
        let mut c: Vec<char> = s.chars().collect();
        fix_word(&mut c);
        c.into_iter().collect()
    }

    #[test]
    fn a_word_fixes_look_alikes_from_digits_and_separators_only() {
        assert_eq!(fixed("172.2O.40.2"), "172.20.40.2");
        assert_eq!(fixed("1O2"), "102");
        assert_eq!(fixed("gponI/2"), "gpon1/2");
        assert_eq!(fixed("1/O"), "1/0");
        assert_eq!(fixed("O/1"), "0/1");
        // Names with one digit, and plain words (even beside a separator + digit), stay as they are.
        for s in [
            "I2C",
            "2D",
            "O2",
            "OLT",
            "Iog:",
            "I/O",
            "e-mail",
            "status",
            "Erro:1",
            "Protocolo-1",
            "Nivel-2",
            "1-Outubro",
            "2.Info",
            "arquivo/1",
            "painel/1",
        ] {
            assert_eq!(fixed(s), s);
        }
    }

    #[test]
    fn a_table_column_fixes_its_rows_from_each_other() {
        // What Windows OCR read in the Tkinter test window at 2x.
        let mut w = vec![
            word("HWTCOOOOO", 22.0, 140.0, 0),
            word("gponl/l", 343.0, 140.0, 0),
            word("HWTCOOOOI", 22.0, 157.0, 1),
            word("gpon1/2", 343.0, 157.0, 1),
            word("HWTC00002", 22.0, 174.0, 2),
            word("gpon1/3", 343.0, 174.0, 2),
            word("HWTC00003", 22.0, 191.0, 3),
            word("gponI/4", 343.0, 191.0, 3),
        ];
        let f = fix_ocr(&mut w);
        let got: Vec<&str> = w.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(
            got,
            [
                "HWTC00000",
                "gpon1/1",
                "HWTC00001",
                "gpon1/2",
                "HWTC00002",
                "gpon1/3",
                "HWTC00003",
                "gpon1/4"
            ]
        );
        assert!(f.changed >= 9, "{f:?}");
        assert!(f.unsure.is_empty(), "{f:?}");
    }

    #[test]
    fn a_column_never_turns_a_word_into_digits() {
        let mut w = vec![
            word("Total", 10.0, 10.0, 0),
            word("12345", 10.0, 30.0, 1),
            word("67890", 10.0, 50.0, 2),
        ];
        fix_ocr(&mut w);
        assert_eq!(w[0].text, "Total");
        // Two rows are not a column.
        let mut w = vec![
            word("HWTCOOOOO", 0.0, 0.0, 0),
            word("HWTC00002", 0.0, 20.0, 1),
        ];
        fix_ocr(&mut w);
        assert_eq!(w[0].text, "HWTCOOOOO");
    }

    #[test]
    fn ocr_text_inside_a_known_control_is_dropped_and_the_rest_joined() {
        let words = vec![
            word("Host", 0.0, 0.0, 0),
            word("da", 36.0, 0.0, 0),
            word("OLT:", 56.0, 0.0, 0),
            word("172.20.40.2", 120.0, 0.0, 0),
            word("pronto", 400.0, 0.0, 0),
        ];
        let edit = Rect::new(115.0, -2.0, 120.0, 20.0);
        let items = fuse(words, &[edit]);
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(texts, ["Host da OLT:", "pronto"]);
    }

    #[test]
    fn render_keeps_rows_columns_and_blocks() {
        let it = |t: &str, x: f32, y: f32| Item {
            rect: Rect::new(x, y, 8.0 * t.len() as f32, 14.0),
            text: t.into(),
        };
        let out = render(vec![
            it("PON", 300.0, 51.0),
            it("Serial", 10.0, 50.0),
            it("HWTC00001", 10.0, 68.0),
            it("gpon1/1", 300.0, 69.0),
            it("status: pronto", 10.0, 140.0),
        ]);
        assert_eq!(out, "Serial   PON\nHWTC00001   gpon1/1\n\nstatus: pronto\n");
    }

    #[test]
    fn controls_read_with_their_state_and_passwords_never_leak() {
        let n = |ctype, name: &str, value: Option<&str>| Node {
            ctype,
            name: name.into(),
            value: value.map(Into::into),
            rect: Rect::new(0.0, 0.0, 80.0, 20.0),
            enabled: true,
            ..Node::default()
        };
        assert_eq!(
            label(&n(ct::EDIT, "Host", Some("10.0.0.1"))).unwrap(),
            "Host: [10.0.0.1]"
        );
        let mut pw = n(ct::EDIT, "Senha", Some("hunter2"));
        pw.password = true;
        assert_eq!(label(&pw).unwrap(), "Senha: [password]");
        let mut cb = n(ct::CHECK_BOX, "Lembrar", None);
        cb.toggle = Some(1);
        assert_eq!(label(&cb).unwrap(), "[x] Lembrar");
        let mut ok = n(ct::BUTTON, "OK", None);
        ok.enabled = false;
        ok.focused = true;
        assert_eq!(label(&ok).unwrap(), "[OK] (disabled) (focused)");
        assert_eq!(
            label(&n(ct::COMBO_BOX, "Modo", Some("bridge"))).unwrap(),
            "Modo: [bridge ▾]"
        );
        assert!(label(&n(ct::BUTTON, "", None)).is_none());
    }

    #[test]
    fn title_bar_and_repeated_child_text_are_left_out() {
        let n = |ctype, name: &str, depth, y: f32| Node {
            ctype,
            name: name.into(),
            rect: Rect::new(0.0, y, 80.0, 20.0),
            enabled: true,
            depth,
            ..Node::default()
        };
        let nodes = vec![
            n(ct::WINDOW, "App", 0, 0.0),
            n(ct::TITLE_BAR, "", 1, 0.0),
            n(ct::BUTTON, "Fechar", 2, 0.0),
            n(ct::LIST_ITEM, "ONT 1", 1, 40.0),
            n(ct::TEXT, "ONT 1", 2, 40.0),
            n(ct::BUTTON, "Ler OLT", 1, 80.0),
        ];
        let (items, covered) = nodes_to_items(&nodes);
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(texts, ["ONT 1", "[Ler OLT]"]);
        assert_eq!(covered.len(), 3);
    }
}
