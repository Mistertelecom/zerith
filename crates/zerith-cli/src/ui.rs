//! Terminal visual layer for `zerith-cli`, modeled on the Antigravity CLI
//! palette (obsidian background, slate hierarchy, surgical blue `#93b4f5`,
//! emerald `#34d399`, amber `#f59e0b`, coral `#f87171`) with clean vertical work
//! rails, rounded thin borders, and automatic `NO_COLOR`/non-TTY plain fallback.

use std::fmt::Write as _;
use zerith_runtime::TurnReport;

pub const PRIMARY: (u8, u8, u8) = (241, 243, 247); // #f1f3f7
pub const SECONDARY: (u8, u8, u8) = (168, 175, 188); // #a8afbc
pub const MUTED: (u8, u8, u8) = (130, 138, 154); // #828a9a (~5.3:1 on #08090c)
pub const BORDER: (u8, u8, u8) = (78, 86, 102); // #4e5666
pub const ACCENT: (u8, u8, u8) = (147, 180, 245); // #93b4f5
pub const OK: (u8, u8, u8) = (52, 211, 153); // #34d399
pub const WARN: (u8, u8, u8) = (245, 158, 11); // #f59e0b
pub const ERR: (u8, u8, u8) = (248, 113, 113); // #f87171
pub const CODE_BG: (u8, u8, u8) = (24, 30, 44); // subtle slate-blue pill

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    TrueColor,
    Plain,
}

impl ColorMode {
    /// Detect whether stderr should emit 24-bit ANSI sequences.
    /// `CLICOLOR_FORCE` / `FORCE_COLOR` (when non-`"0"`) override TTY detection;
    /// `NO_COLOR` forces `Plain`.
    pub fn detect() -> Self {
        let forced = std::env::var_os("CLICOLOR_FORCE")
            .or_else(|| std::env::var_os("FORCE_COLOR"))
            .is_some_and(|v| !v.is_empty() && v != "0");
        if forced {
            return Self::TrueColor;
        }
        if std::env::var_os("NO_COLOR").is_some() {
            return Self::Plain;
        }
        if std::io::IsTerminal::is_terminal(&std::io::stderr()) {
            Self::TrueColor
        } else {
            Self::Plain
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusKind {
    Ok,
    Info,
    Warn,
    Err,
}

impl StatusKind {
    fn rgb(self) -> (u8, u8, u8) {
        match self {
            Self::Ok => OK,
            Self::Info => ACCENT,
            Self::Warn => WARN,
            Self::Err => ERR,
        }
    }
}

fn style(
    mode: ColorMode,
    text: &str,
    fg: Option<(u8, u8, u8)>,
    bg: Option<(u8, u8, u8)>,
    is_bold: bool,
    is_dim: bool,
    is_italic: bool,
) -> String {
    if mode == ColorMode::Plain || text.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + 32);
    if is_bold {
        out.push_str("\x1b[1m");
    }
    if is_dim {
        out.push_str("\x1b[2m");
    }
    if is_italic {
        out.push_str("\x1b[3m");
    }
    if let Some((r, g, b)) = fg {
        let _ = write!(out, "\x1b[38;2;{r};{g};{b}m");
    }
    if let Some((r, g, b)) = bg {
        let _ = write!(out, "\x1b[48;2;{r};{g};{b}m");
    }
    out.push_str(text);
    out.push_str("\x1b[0m");
    out
}

fn fg_rgb(mode: ColorMode, rgb: (u8, u8, u8), text: &str) -> String {
    style(mode, text, Some(rgb), None, false, false, false)
}

fn fg_bold(mode: ColorMode, rgb: (u8, u8, u8), text: &str) -> String {
    style(mode, text, Some(rgb), None, true, false, false)
}

fn fg_dim_italic(mode: ColorMode, rgb: (u8, u8, u8), text: &str) -> String {
    style(mode, text, Some(rgb), None, false, false, true)
}

fn inline_code(mode: ColorMode, text: &str) -> String {
    if mode == ColorMode::Plain {
        return format!("`{text}`");
    }
    style(
        mode,
        &format!(" {text} "),
        Some(ACCENT),
        Some(CODE_BG),
        false,
        false,
        false,
    )
}

/// Safe UTF-8 truncation by Unicode scalar count (never slices mid-codepoint).
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut chars = s.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let keep = max_chars.saturating_sub(1);
        let cut: String = prefix.chars().take(keep).collect();
        format!("{cut}…")
    } else {
        prefix
    }
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Extract concise human-readable arguments for the tool rail (`path`, `command`,
/// `query`, etc. when JSON; collapsed whitespace otherwise).
pub fn compact_tool_args(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return String::new();
    }
    if trimmed.starts_with('{') {
        if let Ok(serde_json::Value::Object(map)) =
            serde_json::from_str::<serde_json::Value>(trimmed)
        {
            const PRIORITY_KEYS: &[&str] = &[
                "path", "file", "command", "cmd", "query", "pattern", "url", "scope", "slug",
                "target", "name",
            ];
            let mut parts: Vec<String> = Vec::new();
            for key in PRIORITY_KEYS {
                if let Some(val) = map.get(*key) {
                    if let Some(formatted) = format_json_scalar(val) {
                        parts.push(formatted);
                    }
                }
            }
            if parts.is_empty() {
                for (k, val) in &map {
                    if let Some(formatted) = format_json_scalar(val) {
                        parts.push(format!("{k}={formatted}"));
                        if parts.len() >= 2 {
                            break;
                        }
                    }
                }
            }
            if !parts.is_empty() {
                return truncate_chars(&parts.join(" · "), 72);
            }
        }
    }
    truncate_chars(&collapse_ws(trimmed), 72)
}

fn format_json_scalar(val: &serde_json::Value) -> Option<String> {
    match val {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(collapse_ws(s)),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Render a rounded box row whose right border aligns by counting plain
/// Unicode scalar characters before applying ANSI color escapes.
struct BoxSpan<'a> {
    text: &'a str,
    rgb: (u8, u8, u8),
    bold: bool,
}

fn box_top(
    mode: ColorMode,
    border_rgb: (u8, u8, u8),
    width: usize,
    title: Option<(&str, (u8, u8, u8))>,
) -> String {
    match title {
        Some((label, label_rgb)) => {
            let label_str = format!(" {label} ");
            let label_len = label_str.chars().count();
            let right_dashes = width.saturating_sub(label_len + 1);
            let left = fg_rgb(mode, border_rgb, "╭─");
            let mid = fg_bold(mode, label_rgb, &label_str);
            let right = fg_rgb(mode, border_rgb, &format!("{}╮", "─".repeat(right_dashes)));
            format!("  {left}{mid}{right}")
        }
        None => {
            let bar = fg_rgb(mode, border_rgb, &format!("╭{}╮", "─".repeat(width)));
            format!("  {bar}")
        }
    }
}

fn box_bottom(mode: ColorMode, border_rgb: (u8, u8, u8), width: usize) -> String {
    let bar = fg_rgb(mode, border_rgb, &format!("╰{}╯", "─".repeat(width)));
    format!("  {bar}")
}

fn box_row(
    mode: ColorMode,
    border_rgb: (u8, u8, u8),
    inner_width: usize,
    spans: &[BoxSpan<'_>],
) -> String {
    // Inner layout: `│ ` + content(inner_width - 2) + ` │`
    let content_cap = inner_width.saturating_sub(2);
    let mut used = 0usize;
    let mut body = String::new();
    for s in spans {
        if used >= content_cap {
            break;
        }
        let avail = content_cap - used;
        let char_len = s.text.chars().count();
        let piece = if char_len > avail {
            truncate_chars(s.text, avail)
        } else {
            s.text.to_string()
        };
        used += piece.chars().count();
        if s.bold {
            body.push_str(&fg_bold(mode, s.rgb, &piece));
        } else {
            body.push_str(&fg_rgb(mode, s.rgb, &piece));
        }
    }
    let pad = " ".repeat(content_cap.saturating_sub(used));
    let bar = fg_rgb(mode, border_rgb, "│");
    format!("  {bar} {body}{pad} {bar}")
}

pub fn render_usage(mode: ColorMode) -> String {
    let mut out = String::new();
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "  {} {} {}",
        fg_bold(mode, ACCENT, "▸"),
        fg_bold(
            mode,
            PRIMARY,
            &format!("{} v{}", zerith_core::NAME, zerith_core::VERSION)
        ),
        fg_rgb(mode, MUTED, &format!("— {}", zerith_core::TAGLINE))
    );
    let _ = writeln!(out);

    let sections: &[(&str, &[(&str, &str)])] = &[
        (
            "Conversa & Headless",
            &[
                (
                    "zerith repl [--resume [id|nome]] [--model M] [--mode M]",
                    "REPL interativo no terminal",
                ),
                (
                    "zerith chat [--resume [id|nome]] [--model M] [<prompt>]",
                    "Turno único com streaming",
                ),
                (
                    "zerith -p <prompt> [--goal <obj>] [--output-format json]",
                    "Execução headless / scriptável",
                ),
            ],
        ),
        (
            "Sessões, Memória & Skills",
            &[
                (
                    "zerith session list|new|show|rename|scrub",
                    "Gerenciar conversas locais",
                ),
                (
                    "zerith memory recall|remember|pages|curate|pause",
                    "Memória híbrida e páginas vivas",
                ),
                (
                    "zerith skills list|installed|catalog|install|validate",
                    "Skills do agente",
                ),
                (
                    "zerith checkpoints <id> | rewind <id> [--turn N]",
                    "Snapshots de arquivos e turnos",
                ),
            ],
        ),
        (
            "Infraestrutura, Modelos & Segurança",
            &[
                (
                    "zerith providers [show|probe|models] | routing [show]",
                    "Provedores, modelos e roteamento",
                ),
                (
                    "zerith accounts | login <provedor> | quota | usage [--hours N]",
                    "Contas, OAuth e consumo",
                ),
                (
                    "zerith mcp list|add|approve|tools | plugin list|install",
                    "Servidores MCP e plugins",
                ),
                (
                    "zerith schedule|daemon|server|gateway|connect|remote",
                    "Agendamento, servidor e redes",
                ),
                (
                    "zerith doctor | config | secret | backup | restore | update",
                    "Diagnóstico, segredos e atualização",
                ),
            ],
        ),
    ];

    for (title, rows) in sections {
        let _ = writeln!(out, "  {}", fg_bold(mode, SECONDARY, title));
        for (cmd, desc) in *rows {
            let padded = format!("{cmd:<62}");
            let _ = writeln!(
                out,
                "    {}  {}",
                fg_rgb(mode, ACCENT, &padded),
                fg_rgb(mode, MUTED, desc)
            );
        }
        let _ = writeln!(out);
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub fn render_repl_banner(
    mode: ColorMode,
    version: &str,
    workspace_name: &str,
    model: &str,
    perm_mode: &str,
    memory_paused: bool,
    effort: Option<&str>,
    remote: Option<&str>,
) -> String {
    const INNER: usize = 76;
    let ver_tag = format!("v{version}");
    let mem_dot = if memory_paused { "o" } else { "*" };
    let mem_label = if memory_paused { "pausada" } else { "ativa" };
    let mem_rgb = if memory_paused { WARN } else { OK };

    let mut lines = Vec::new();
    lines.push(box_top(mode, BORDER, INNER, None));
    lines.push(box_row(
        mode,
        BORDER,
        INNER,
        &[
            BoxSpan {
                text: "▸",
                rgb: ACCENT,
                bold: true,
            },
            BoxSpan {
                text: " Zerith ",
                rgb: PRIMARY,
                bold: true,
            },
            BoxSpan {
                text: &ver_tag,
                rgb: MUTED,
                bold: false,
            },
            BoxSpan {
                text: "  ·  ",
                rgb: BORDER,
                bold: false,
            },
            BoxSpan {
                text: workspace_name,
                rgb: SECONDARY,
                bold: false,
            },
        ],
    ));
    lines.push(box_row(
        mode,
        BORDER,
        INNER,
        &[
            BoxSpan {
                text: "modelo ",
                rgb: MUTED,
                bold: false,
            },
            BoxSpan {
                text: model,
                rgb: PRIMARY,
                bold: false,
            },
            BoxSpan {
                text: "   modo ",
                rgb: MUTED,
                bold: false,
            },
            BoxSpan {
                text: perm_mode,
                rgb: ACCENT,
                bold: false,
            },
            BoxSpan {
                text: "   memória ",
                rgb: MUTED,
                bold: false,
            },
            BoxSpan {
                text: mem_dot,
                rgb: mem_rgb,
                bold: true,
            },
            BoxSpan {
                text: &format!(" {mem_label}"),
                rgb: SECONDARY,
                bold: false,
            },
        ],
    ));
    if effort.is_some() || remote.is_some() {
        let mut extra = Vec::new();
        if let Some(ef) = effort {
            extra.push(BoxSpan {
                text: "effort ",
                rgb: MUTED,
                bold: false,
            });
            extra.push(BoxSpan {
                text: ef,
                rgb: SECONDARY,
                bold: false,
            });
        }
        if let Some(rm) = remote {
            if !extra.is_empty() {
                extra.push(BoxSpan {
                    text: "   ",
                    rgb: MUTED,
                    bold: false,
                });
            }
            extra.push(BoxSpan {
                text: "remoto ",
                rgb: MUTED,
                bold: false,
            });
            extra.push(BoxSpan {
                text: rm,
                rgb: ACCENT,
                bold: false,
            });
        }
        lines.push(box_row(mode, BORDER, INNER, &extra));
    }
    lines.push(box_row(
        mode,
        BORDER,
        INNER,
        &[BoxSpan {
            text: "/help comandos · /model trocar · /mode permissão · /exit sair",
            rgb: MUTED,
            bold: false,
        }],
    ));
    lines.push(box_bottom(mode, BORDER, INNER));
    lines.join("\n")
}

pub fn render_repl_prompt(
    mode: ColorMode,
    workspace_name: &str,
    sid_tag: &str,
    perm_mode: &str,
    model: &str,
) -> String {
    let meta = format!(" {workspace_name} · {sid_tag} · {perm_mode} · {model} ");
    let right_rule = "─".repeat(75usize.saturating_sub(meta.chars().count()).max(6));
    let top_rule = format!(
        "  {}{}{}",
        fg_rgb(mode, BORDER, "───"),
        fg_rgb(mode, MUTED, &meta),
        fg_rgb(mode, BORDER, &right_rule),
    );
    let caret = fg_bold(mode, ACCENT, "›");
    format!("\n{top_rule}\n  {caret} ")
}

pub fn render_repl_help(mode: ColorMode) -> String {
    let cmds: &[(&str, &str)] = &[
        ("/help", "Mostra esta lista de comandos"),
        ("/model [id]", "Exibe ou altera o modelo ativo"),
        ("/mode <modo>", "default · acceptEdits · plan · bypass"),
        ("/effort <nível>", "off · low · medium · high · xhigh · max"),
        ("/compact", "Resume o histórico da conversa atual"),
        (
            "/rewind [turno]",
            "Lista ou restaura um checkpoint anterior",
        ),
        ("/sessions [id]", "Lista sessões recentes ou troca a ativa"),
        ("/goal <objetivo>", "Executa loop autônomo até atingir meta"),
        ("/btw <pergunta>", "Pergunta paralela sem sujar o histórico"),
        ("/review [foco]", "Revisão técnica do turno/mudanças"),
        ("/clear", "Inicia conversa limpa (zera grants)"),
        ("/exit", "Encerra o REPL"),
    ];
    let mut out = String::new();
    let _ = writeln!(out);
    let _ = writeln!(out, "  {}", fg_bold(mode, PRIMARY, "Comandos do REPL"));
    for (cmd, desc) in cmds {
        let padded = format!("{cmd:<18}");
        let _ = writeln!(
            out,
            "    {}  {}",
            fg_rgb(mode, ACCENT, &padded),
            fg_rgb(mode, SECONDARY, desc)
        );
    }
    out
}

pub fn render_reasoning(mode: ColorMode, text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if line.is_empty() {
        return String::new();
    }
    let short = truncate_chars(line, 96);
    format!(
        "  {} {}",
        fg_rgb(mode, MUTED, "·"),
        fg_dim_italic(mode, MUTED, &short)
    )
}

pub fn render_skills_loaded(mode: ColorMode, names: &[String]) -> String {
    if names.is_empty() {
        return String::new();
    }
    format!(
        "  {} {} {}",
        fg_rgb(mode, ACCENT, "+"),
        fg_rgb(mode, MUTED, "skills:"),
        fg_rgb(mode, SECONDARY, &names.join(", "))
    )
}

pub fn render_tool_call(mode: ColorMode, name: &str, args: &str) -> String {
    let compact = compact_tool_args(args);
    let rail = fg_rgb(mode, BORDER, "│");
    let head = fg_bold(mode, ACCENT, &format!("▸ {name}"));
    if compact.is_empty() {
        format!("  {rail} {head}")
    } else {
        format!("  {rail} {head}  {}", fg_rgb(mode, SECONDARY, &compact))
    }
}

pub fn render_tool_result(mode: ColorMode, name: &str, ok: bool, preview: &str) -> String {
    let rail = fg_rgb(mode, BORDER, "│");
    let mark = if ok {
        fg_bold(mode, OK, &format!("✓ {name}"))
    } else {
        fg_bold(mode, ERR, &format!("✗ {name}"))
    };
    let clean = preview
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| truncate_chars(&collapse_ws(l), 88))
        .unwrap_or_default();
    if clean.is_empty() {
        format!("  {rail} {mark}")
    } else {
        let text_rgb = if ok { MUTED } else { ERR };
        format!("  {rail} {mark}  {}", fg_rgb(mode, text_rgb, &clean))
    }
}

pub fn render_notice(mode: ColorMode, text: &str) -> String {
    let rail = fg_rgb(mode, BORDER, "│");
    format!(
        "  {rail} {} {}",
        fg_bold(mode, WARN, "!"),
        fg_rgb(mode, SECONDARY, &truncate_chars(&collapse_ws(text), 96))
    )
}

pub fn render_steered(mode: ColorMode, text: &str) -> String {
    let rail = fg_rgb(mode, BORDER, "│");
    format!(
        "  {rail} {} {}",
        fg_bold(mode, ACCENT, "↳"),
        fg_rgb(mode, PRIMARY, &truncate_chars(&collapse_ws(text), 96))
    )
}

pub fn render_failover(
    mode: ColorMode,
    attempts: usize,
    account_id: &str,
    provider: &str,
    model: &str,
) -> String {
    let rail = fg_rgb(mode, BORDER, "│");
    let msg = format!("failover #{attempts} → {account_id} ({provider}/{model})");
    format!(
        "  {rail} {} {}",
        fg_bold(mode, WARN, "↻"),
        fg_rgb(mode, SECONDARY, &msg)
    )
}

fn wrap_words(text: &str, first_cap: usize, next_cap: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    let mut cap = first_cap.max(1);
    for word in text.split_whitespace() {
        let wlen = word.chars().count();
        if cur.is_empty() {
            cur = truncate_chars(word, cap);
        } else if cur.chars().count() + 1 + wlen <= cap {
            cur.push(' ');
            cur.push_str(word);
        } else {
            lines.push(std::mem::take(&mut cur));
            cap = next_cap.max(1);
            cur = truncate_chars(word, cap);
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

pub fn render_approval_box(
    mode: ColorMode,
    tool: &str,
    summary: &str,
    always: Option<&str>,
) -> String {
    const INNER: usize = 76;
    let content_cap = INNER - 2;
    let prefix_len = 2 + tool.chars().count() + 2; // "▸ " + tool + "  "
    let first_cap = content_cap.saturating_sub(prefix_len).max(16);
    let next_cap = content_cap.saturating_sub(4).max(16);
    let wrapped = wrap_words(&collapse_ws(summary), first_cap, next_cap);

    let mut opts = "[s]im · [n]ão · [t]odos nesta conversa".to_string();
    if let Some(rule) = always {
        let _ = write!(opts, " · [p]rojeto ({})", truncate_chars(rule, 20));
    }

    let mut lines = Vec::new();
    lines.push(box_top(
        mode,
        WARN,
        INNER,
        Some(("Aprovação necessária", WARN)),
    ));
    lines.push(box_row(
        mode,
        WARN,
        INNER,
        &[
            BoxSpan {
                text: "▸ ",
                rgb: WARN,
                bold: true,
            },
            BoxSpan {
                text: tool,
                rgb: PRIMARY,
                bold: true,
            },
            BoxSpan {
                text: "  ",
                rgb: MUTED,
                bold: false,
            },
            BoxSpan {
                text: &wrapped[0],
                rgb: SECONDARY,
                bold: false,
            },
        ],
    ));
    for cont in wrapped.iter().skip(1).take(2) {
        lines.push(box_row(
            mode,
            WARN,
            INNER,
            &[
                BoxSpan {
                    text: "    ",
                    rgb: MUTED,
                    bold: false,
                },
                BoxSpan {
                    text: cont,
                    rgb: SECONDARY,
                    bold: false,
                },
            ],
        ));
    }
    lines.push(box_row(
        mode,
        WARN,
        INNER,
        &[BoxSpan {
            text: &opts,
            rgb: MUTED,
            bold: false,
        }],
    ));
    lines.push(box_bottom(mode, WARN, INNER));
    format!("\n{}\n  {} ", lines.join("\n"), fg_bold(mode, WARN, "›"))
}

pub fn render_turn_footer(
    mode: ColorMode,
    report: &TurnReport,
    fallback_model: &str,
    elapsed_ms: u128,
    tool_count: usize,
) -> String {
    let mdl = report.model_used.as_deref().unwrap_or(fallback_model);
    let short_sid: String = report.session_id.chars().take(8).collect();
    let elapsed = if elapsed_ms >= 100 {
        format!("{:.1}s", elapsed_ms as f64 / 1000.0)
    } else {
        format!("{elapsed_ms}ms")
    };

    let mut segs: Vec<String> = Vec::new();
    if tool_count == 1 {
        segs.push("1 ação".into());
    } else if tool_count > 1 {
        segs.push(format!("{tool_count} ações"));
    }
    segs.push(elapsed);
    segs.push(mdl.to_string());
    segs.push(format!(
        "{}→{} tok",
        report.prompt_tokens, report.completion_tokens
    ));
    if report.saved_rtk_tokens > 0 {
        segs.push(format!("rtk -{}", report.saved_rtk_tokens));
    } else if report.saved_tokens > 0 {
        segs.push(format!("saved {}", report.saved_tokens));
    }
    if !short_sid.is_empty() {
        segs.push(short_sid);
    }

    format!(
        "\n  {} {}",
        fg_rgb(mode, BORDER, "─"),
        fg_rgb(mode, MUTED, &segs.join(" · "))
    )
}

pub fn render_status(mode: ColorMode, symbol: &str, kind: StatusKind, text: &str) -> String {
    format!(
        "  {} {}",
        fg_bold(mode, kind.rgb(), symbol),
        fg_rgb(mode, SECONDARY, text)
    )
}

/// Realistic multi-step CLI session preview rendered through the live UI
/// helpers (used by `zerith ui-preview` and screenshot verification).
pub fn render_demo(mode: ColorMode) -> String {
    let mut out = String::new();
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "{}",
        render_repl_banner(
            mode,
            zerith_core::VERSION,
            "zerith",
            "claude-sonnet-5-5",
            "acceptEdits",
            false,
            Some("high"),
            None,
        )
    );
    let _ = writeln!(out);

    // User turn
    let _ = writeln!(
        out,
        "  {} {}",
        fg_bold(mode, ACCENT, "›"),
        fg_bold(
            mode,
            PRIMARY,
            "Migre o cliente HTTP do provedor OpenAI para pool compartilhado e rode os testes."
        )
    );
    let _ = writeln!(out);

    // Reasoning + skills + chronological tool rail
    let _ = writeln!(
        out,
        "{}",
        render_reasoning(
            mode,
            "Inspecionar `openai.rs` e `http.rs` antes de reaproveitar o pool ureq::Agent."
        )
    );
    let _ = writeln!(
        out,
        "{}",
        render_skills_loaded(mode, &["rust-async-http".into(), "cargo-verify".into()])
    );
    let _ = writeln!(
        out,
        "{}",
        render_tool_call(
            mode,
            "read_file",
            r#"{"path":"crates/zerith-providers/src/openai.rs"}"#
        )
    );
    let _ = writeln!(
        out,
        "{}",
        render_tool_result(
            mode,
            "read_file",
            true,
            "312 linhas · ureq::Agent::new() chamado por turno"
        )
    );
    let _ = writeln!(
        out,
        "{}",
        render_tool_call(
            mode,
            "edit_file",
            r#"{"path":"crates/zerith-providers/src/http.rs"}"#
        )
    );
    let _ = writeln!(
        out,
        "{}",
        render_tool_result(
            mode,
            "edit_file",
            true,
            "+38 -14 · http::client(timeout) com pool"
        )
    );
    let _ = writeln!(
        out,
        "{}",
        render_tool_call(
            mode,
            "shell",
            r#"{"command":"cargo test -p zerith-providers"}"#
        )
    );
    let _ = writeln!(
        out,
        "{}",
        render_tool_result(mode, "shell", true, "24 passed; 0 failed (1.84s)")
    );
    let _ = writeln!(
        out,
        "{}",
        render_approval_box(
            mode,
            "shell",
            "cargo clippy -p zerith-providers --all-targets -- -D warnings",
            Some("cargo clippy")
        )
    );
    let _ = writeln!(out);

    // Assistant prose response
    let _ = writeln!(
        out,
        "  {}",
        fg_bold(mode, PRIMARY, "Cliente HTTP do OpenAI")
    );
    let _ = writeln!(
        out,
        "  {} {} {} {}",
        fg_rgb(
            mode,
            SECONDARY,
            "O provedor agora reutiliza o pool de conexões via"
        ),
        inline_code(mode, "http::client(timeout)"),
        fg_rgb(mode, SECONDARY, "em"),
        inline_code(mode, "openai.rs")
    );
    let _ = writeln!(
        out,
        "  {} {} {}",
        fg_rgb(mode, MUTED, "•"),
        inline_code(mode, "crates/zerith-providers/src/http.rs"),
        fg_rgb(
            mode,
            SECONDARY,
            "— pool compartilhado e backoff de keep-alive"
        )
    );
    let _ = writeln!(
        out,
        "  {} {} {}",
        fg_rgb(mode, OK, "✓"),
        inline_code(mode, "cargo test -p zerith-providers"),
        fg_rgb(mode, SECONDARY, "— 24 testes aprovados sem regressões")
    );

    let sample_report = TurnReport {
        session_id: "9f3c2a1b4e8d".into(),
        message_id: 14,
        text: String::new(),
        reasoning: None,
        prompt_tokens: 1840,
        completion_tokens: 312,
        saved_rtk_tokens: 420,
        saved_tokens: 420,
        account_id: Some("main".into()),
        model_used: Some("claude-sonnet-5-5".into()),
        ..Default::default()
    };
    let _ = writeln!(
        out,
        "{}",
        render_turn_footer(mode, &sample_report, "claude-sonnet-5-5", 2400, 3)
    );
    let _ = write!(
        out,
        "{}",
        render_repl_prompt(
            mode,
            "zerith",
            "9f3c2a1b",
            "acceptEdits",
            "claude-sonnet-5-5"
        )
    );
    let _ = writeln!(out);
    out
}

/// Live lightweight Markdown-to-TrueColor streamer for CLI responses.
/// In `ColorMode::Plain`, chunks pass through untouched; in `ColorMode::TrueColor`,
/// completed lines are styled (headings, fenced code, lists, inline code & bold).
pub struct MarkdownStream {
    mode: ColorMode,
    buf: String,
    in_code_fence: bool,
}

impl MarkdownStream {
    pub fn new(mode: ColorMode) -> Self {
        Self {
            mode,
            buf: String::new(),
            in_code_fence: false,
        }
    }

    pub fn push(&mut self, chunk: &str) -> String {
        if self.mode == ColorMode::Plain {
            return chunk.to_string();
        }
        self.buf.push_str(chunk);
        let mut out = String::new();
        while let Some(nl) = self.buf.find('\n') {
            let line: String = self.buf.drain(..=nl).collect();
            let raw = line.trim_end_matches('\n').trim_end_matches('\r');
            out.push_str(&self.render_line(raw));
            out.push('\n');
        }
        out
    }

    pub fn finish(&mut self) -> String {
        if self.mode == ColorMode::Plain || self.buf.is_empty() {
            self.buf.clear();
            return String::new();
        }
        let rem = std::mem::take(&mut self.buf);
        self.render_line(rem.trim_end_matches('\r'))
    }

    fn render_line(&mut self, line: &str) -> String {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            self.in_code_fence = !self.in_code_fence;
            return fg_rgb(self.mode, MUTED, line);
        }
        if self.in_code_fence {
            return fg_rgb(self.mode, SECONDARY, line);
        }
        if let Some(heading) = strip_heading_prefix(trimmed) {
            return fg_bold(self.mode, PRIMARY, heading);
        }
        let indent_len = line.len() - trimmed.len();
        let indent = &line[..indent_len];
        if let Some(rest) = trimmed.strip_prefix("> ") {
            return format!(
                "{}{} {}",
                indent,
                fg_rgb(self.mode, ACCENT, "│"),
                render_inline_md(self.mode, rest, SECONDARY)
            );
        }
        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            return format!(
                "{}{} {}",
                indent,
                fg_rgb(self.mode, MUTED, "•"),
                render_inline_md(self.mode, rest, PRIMARY)
            );
        }
        if let Some((num, rest)) = split_ordered_list(trimmed) {
            return format!(
                "{}{} {}",
                indent,
                fg_rgb(self.mode, MUTED, num),
                render_inline_md(self.mode, rest, PRIMARY)
            );
        }
        render_inline_md(self.mode, line, PRIMARY)
    }
}

fn strip_heading_prefix(trimmed: &str) -> Option<&str> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=4).contains(&hashes) {
        let rest = &trimmed[hashes..];
        if let Some(title) = rest.strip_prefix(' ') {
            return Some(title.trim_start());
        }
    }
    None
}

fn split_ordered_list(trimmed: &str) -> Option<(&str, &str)> {
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || digits > 3 {
        return None;
    }
    let after = &trimmed[digits..];
    let rest = after.strip_prefix(". ")?;
    Some((&trimmed[..=digits], rest))
}

fn render_inline_md(mode: ColorMode, text: &str, base_rgb: (u8, u8, u8)) -> String {
    if mode == ColorMode::Plain {
        return text.to_string();
    }
    let mut out = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        let next_code = rest.find('`');
        let next_bold = rest.find("**");
        match (next_code, next_bold) {
            (Some(c), Some(b)) if c < b => {
                if c > 0 {
                    out.push_str(&fg_rgb(mode, base_rgb, &rest[..c]));
                }
                let after = &rest[c + 1..];
                if let Some(end) = after.find('`') {
                    out.push_str(&inline_code(mode, &after[..end]));
                    rest = &after[end + 1..];
                } else {
                    out.push_str(&fg_rgb(mode, base_rgb, rest));
                    break;
                }
            }
            (Some(c), None) => {
                if c > 0 {
                    out.push_str(&fg_rgb(mode, base_rgb, &rest[..c]));
                }
                let after = &rest[c + 1..];
                if let Some(end) = after.find('`') {
                    out.push_str(&inline_code(mode, &after[..end]));
                    rest = &after[end + 1..];
                } else {
                    out.push_str(&fg_rgb(mode, base_rgb, rest));
                    break;
                }
            }
            (_, Some(b)) => {
                if b > 0 {
                    out.push_str(&fg_rgb(mode, base_rgb, &rest[..b]));
                }
                let after = &rest[b + 2..];
                if let Some(end) = after.find("**") {
                    out.push_str(&fg_bold(mode, PRIMARY, &after[..end]));
                    rest = &after[end + 2..];
                } else {
                    out.push_str(&fg_rgb(mode, base_rgb, rest));
                    break;
                }
            }
            (None, None) => {
                out.push_str(&fg_rgb(mode, base_rgb, rest));
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_mode_emits_zero_ansi_sequences() {
        let demo = render_demo(ColorMode::Plain);
        assert!(
            !demo.contains("\x1b["),
            "Plain mode must not emit ANSI escapes"
        );
        assert!(!render_usage(ColorMode::Plain).contains("\x1b["));
        assert!(!render_repl_help(ColorMode::Plain).contains("\x1b["));
    }

    #[test]
    fn truecolor_mode_includes_palette_and_aligned_boxes() {
        let banner = render_repl_banner(
            ColorMode::TrueColor,
            "0.4.84",
            "zerith",
            "claude-sonnet-5-5",
            "acceptEdits",
            false,
            Some("high"),
            None,
        );
        assert!(banner.contains("\x1b[38;2;147;180;245m"));
        assert!(banner.contains('╭') && banner.contains('╯'));

        let plain_banner = render_repl_banner(
            ColorMode::Plain,
            "0.4.84",
            "zerith",
            "claude-sonnet-5-5",
            "acceptEdits",
            false,
            Some("high"),
            None,
        );
        let widths: Vec<usize> = plain_banner.lines().map(|l| l.chars().count()).collect();
        assert!(
            widths.windows(2).all(|w| w[0] == w[1]),
            "box borders misaligned: {widths:?}"
        );
    }

    #[test]
    fn compact_tool_args_handles_json_and_utf8_safely() {
        let json = r#"{"path":"crates/zerith-cli/src/main.rs","limit":120}"#;
        assert_eq!(compact_tool_args(json), "crates/zerith-cli/src/main.rs");

        let accented = "ação ".repeat(25);
        let cut = truncate_chars(&accented, 12);
        assert_eq!(cut.chars().count(), 12);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn markdown_stream_styles_chunks_and_respects_plain_mode() {
        let mut plain = MarkdownStream::new(ColorMode::Plain);
        assert_eq!(plain.push("## Titulo\n"), "## Titulo\n");
        assert_eq!(plain.push("`cmd` e **ok**"), "`cmd` e **ok**");
        assert_eq!(plain.finish(), "");

        let mut styled = MarkdownStream::new(ColorMode::TrueColor);
        let mut out = String::new();
        out.push_str(&styled.push("## Cliente "));
        assert!(out.is_empty(), "must buffer until newline");
        out.push_str(&styled.push(
            "HTTP\n- use `http::client()` com **pool**\n```rust\nlet x = 1;\n```\n1. passo final",
        ));
        out.push_str(&styled.finish());
        assert!(out.contains("Cliente HTTP"));
        assert!(!out.contains("## "));
        assert!(out.contains("•"));
        assert!(out.contains("http::client()"));
        assert!(out.contains("let x = 1;"));
        assert!(out.contains("1."));
        assert!(out.contains("\x1b["));
    }
}
