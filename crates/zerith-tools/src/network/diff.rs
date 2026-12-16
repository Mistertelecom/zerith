use super::*;

pub(super) fn load_config_input(raw: &str, workspace: &Path) -> String {
    if !raw.contains('\n') && raw.len() < 512 {
        let candidate = if Path::new(raw).is_absolute() {
            std::path::PathBuf::from(raw)
        } else {
            workspace.join(raw)
        };
        if let Ok(text) = std::fs::read_to_string(&candidate) {
            return text;
        }
    }
    raw.to_string()
}

pub(super) fn load_config_input_checked(raw: &str, ctx: &CallCtx<'_>) -> Result<String> {
    if !raw.contains('\n') && raw.len() < 512 {
        let candidate = ctx.resolve(raw);
        match ctx
            .policy
            .check_tool("read_file", &Action::Read(candidate.clone()))
        {
            zerith_security::Verdict::Allow => {}
            zerith_security::Verdict::Deny(r) => return Err(ToolError::Denied(r)),
            zerith_security::Verdict::Ask(r) => {
                return Err(ToolError::Denied(format!("aprovação necessária: {r}")))
            }
        }
        if let Ok(text) = std::fs::read_to_string(&candidate) {
            return Ok(text);
        }
    }
    Ok(raw.to_string())
}

pub(super) fn detect_config_vendor(before: &str, after: &str) -> Vendor {
    let sample = format!("{before}\n{after}");
    let lower = sample.to_ascii_lowercase();
    if lower.contains("smartax")
        || lower.contains("ma5600")
        || lower.contains("ma5800")
        || lower.contains("ont-lineprofile")
        || lower.contains("ont-srvprofile")
        || lower.contains("dba-profile")
        || lower.contains("interface gpon ")
    {
        Vendor::HuaweiOlt
    } else if lower.contains("zxa10")
        || lower.contains("gpon-olt_")
        || lower.contains("gpon-onu_")
        || lower.contains("pon-onu-mng ")
    {
        Vendor::ZteOlt
    } else if lower.contains("an5516")
        || lower.contains("an6000")
        || lower.contains("fiberhome")
        || lower.contains("set whitelist phy_addr")
    {
        Vendor::FiberHomeOlt
    } else if lower.contains("parks") || lower.contains("fiberlink") {
        Vendor::ParksOlt
    } else if lower.contains("dmos")
        || lower.contains("dmswitch")
        || lower.contains("datacom")
        || lower.contains("dot1q vlan ")
    {
        Vendor::Datacom
    } else if lower.contains("radio.1.mode=") || lower.contains("wireless.1.ssid=") {
        Vendor::UbiquitiAirOs
    } else if lower.contains("pve-cluster")
        || lower.contains("pveversion")
        || lower.contains("proxmox")
    {
        Vendor::Proxmox
    } else if lower.contains("vyos")
        || lower.contains("show configuration commands")
        || lower.contains("set interfaces ethernet ")
        || lower.contains("set protocols bgp ")
    {
        Vendor::VyOS
    } else if lower.contains("arista") || lower.contains("transceiver qsfp default-mode") {
        Vendor::AristaEos
    } else if lower.contains("sysname ")
        || lower.contains("display current-configuration")
        || lower.contains("screen-length ")
        || lower.contains("\n undo ")
        || lower.contains("route-policy ")
    {
        Vendor::HuaweiVrp
    } else if lower.contains("/interface ")
        || lower.contains("/ip route")
        || lower.contains("/routing bgp")
        || lower.contains("/ip firewall")
    {
        Vendor::MikrotikRouterOs
    } else if lower.contains("config system ")
        || (lower.contains("config ")
            && (lower.contains("\nnext")
                || lower.contains("\nend")
                || lower.contains("    edit ")
                || lower.contains("  edit ")))
    {
        Vendor::FortinetFortiOs
    } else if ((lower.contains("interfaces {")
        || lower.contains("protocols {")
        || lower.contains("routing-options {")
        || lower.contains("security {")
        || lower.contains("policy-options {")
        || lower.contains("system {"))
        && lower.contains('}'))
        || lower.contains("set interfaces ")
        || lower.contains("set routing-options ")
        || lower.contains("set security ")
    {
        Vendor::JuniperJunos
    } else if lower.contains("platform hardware qfp") || lower.contains("ios-xe") {
        Vendor::CiscoIosXe
    } else {
        Vendor::CiscoIos
    }
}

pub(super) fn is_volatile_config_line(trimmed: &str) -> bool {
    if trimmed.is_empty() || trimmed == "!" || trimmed == "#" {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.starts_with('!') || trimmed.starts_with('#') {
        return true;
    }
    lower.starts_with("ntp clock-period ")
        || lower.starts_with("building configuration")
        || lower.starts_with("current configuration :")
        || lower.starts_with("version ")
        || lower.starts_with("/*")
        || matches!(lower.as_str(), "end" | "return" | "quit" | "exit")
}

pub(super) fn is_stanza_header(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    const PREFIXES: &[&str] = &[
        "interface ",
        "router ",
        "ip vrf ",
        "vrf definition ",
        "route-map ",
        "route-policy ",
        "ip access-list ",
        "ipv6 access-list ",
        "ip prefix-list ",
        "ipv6 prefix-list ",
        "acl ",
        "line ",
        "bgp ",
        "ospf ",
        "isis ",
        "mpls",
        "vlan ",
        "user-interface ",
        "aaa",
        "address-family ",
        " ipv4-family ",
        "ipv4-family ",
        "policy-based-route ",
        "crypto ",
        "/",
    ];
    PREFIXES.iter().any(|p| lower.starts_with(p))
}

pub(super) fn split_config_tokens_preserving_quotes(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut escape = false;
    for ch in line.chars() {
        if escape {
            cur.push(ch);
            escape = false;
            continue;
        }
        if ch == '\\' && in_quotes {
            cur.push(ch);
            escape = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            cur.push(ch);
            continue;
        }
        if ch.is_whitespace() && !in_quotes {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

pub(super) fn is_secret_key_name(low: &str) -> bool {
    matches!(
        low,
        "password"
            | "passwd"
            | "secret"
            | "cipher"
            | "pre-shared-key"
            | "preshared-key"
            | "psk"
            | "psksecret"
            | "md5"
            | "md5-key"
            | "authentication-key"
            | "encrypted-password"
            | "key-string"
            | "passphrase"
            | "community"
            | "auth-key"
            | "priv-key"
            | "authentication-password"
            | "encryption-password"
            | "private-key"
            | "secret-key"
            | "api-key"
            | "token"
    )
}

/// Optional on-demand secret sanitizer (only runs when the user explicitly sets
/// `sanitize_secrets: true` for sharing reports externally; never enabled by default).
pub fn sanitize_config_line_on_demand(line: &str) -> String {
    let tokens = split_config_tokens_preserving_quotes(line);
    if tokens.is_empty() {
        return line.to_string();
    }
    let mut out = Vec::with_capacity(tokens.len());
    let mut mask_rest = false;
    let mut skip_type_digit = false;
    for tok in &tokens {
        if mask_rest {
            let low = tok.to_ascii_lowercase();
            if skip_type_digit
                && ((tok.len() == 1 && tok.chars().all(|c| c.is_ascii_digit()))
                    || matches!(
                        low.as_str(),
                        "cipher" | "simple" | "encrypted" | "enc" | "ascii-text" | "hexadecimal"
                    ))
            {
                out.push(tok.clone());
                skip_type_digit = false;
                continue;
            }
            out.push("<REDACTED>".to_string());
            break;
        }
        if let Some((k, v)) = tok.split_once('=') {
            let k_low = k.trim_start_matches('-').to_ascii_lowercase();
            if is_secret_key_name(&k_low) && !v.is_empty() {
                if v.starts_with('"') && v.ends_with('"') && v.len() >= 2 {
                    out.push(format!("{k}=\"<REDACTED>\""));
                } else {
                    out.push(format!("{k}=<REDACTED>"));
                }
                continue;
            }
        }
        let low = tok.to_ascii_lowercase();
        if is_secret_key_name(&low) {
            out.push(tok.clone());
            mask_rest = true;
            skip_type_digit = true;
        } else {
            out.push(tok.clone());
        }
    }
    out.join(" ")
}

pub(super) fn is_ordered_stanza(stanza: &str) -> bool {
    let low = stanza.to_ascii_lowercase();
    low.contains("access-list")
        || low.starts_with("acl ")
        || low.contains(" acl ")
        || low.contains("route-map")
        || low.contains("route-policy")
        || low.contains("prefix-list")
        || low.contains("policy-statement")
        || low.contains("/ip firewall")
        || low.contains("/ipv6 firewall")
        || low.contains("config firewall")
        || low.contains("security policies")
        || low.contains("policy-based-route")
}

pub(super) fn ensure_stanza(
    order: &mut Vec<String>,
    map: &mut std::collections::HashMap<String, Vec<String>>,
    stanza: String,
) {
    if let std::collections::hash_map::Entry::Vacant(e) = map.entry(stanza) {
        order.push(e.key().clone());
        e.insert(Vec::new());
    }
}

pub(super) fn push_stanza_line(
    order: &mut Vec<String>,
    map: &mut std::collections::HashMap<String, Vec<String>>,
    stanza: &str,
    line: String,
    preserve_dups: bool,
) {
    if let std::collections::hash_map::Entry::Vacant(e) = map.entry(stanza.to_string()) {
        order.push(e.key().clone());
        e.insert(Vec::new());
    }
    let entry = map.entry(stanza.to_string()).or_default();
    if preserve_dups || !entry.contains(&line) {
        entry.push(line);
    }
}

pub(super) fn parse_junos_stanzas(
    text: &str,
) -> (Vec<String>, std::collections::HashMap<String, Vec<String>>) {
    let mut order = vec!["[global]".to_string()];
    let mut map: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    map.insert("[global]".to_string(), Vec::new());
    let mut stack: Vec<String> = Vec::new();

    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
        {
            continue;
        }
        if let Some(header) = trimmed.strip_suffix('{') {
            let hdr = header.trim();
            if !hdr.is_empty() {
                stack.push(hdr.to_string());
                ensure_stanza(&mut order, &mut map, stack.join(" "));
            }
            continue;
        }
        if trimmed == "}" || trimmed == "};" {
            stack.pop();
            continue;
        }
        let clean = trimmed.trim_end_matches(';').trim().to_string();
        if clean.is_empty() || clean.to_ascii_lowercase().starts_with("version ") {
            continue;
        }
        let stanza = if stack.is_empty() {
            "[global]".to_string()
        } else {
            stack.join(" ")
        };
        let ordered = is_ordered_stanza(&stanza);
        push_stanza_line(&mut order, &mut map, &stanza, clean, ordered);
    }
    (order, map)
}

pub(super) fn parse_fortios_stanzas(
    text: &str,
) -> (Vec<String>, std::collections::HashMap<String, Vec<String>>) {
    let mut order = vec!["[global]".to_string()];
    let mut map: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    map.insert("[global]".to_string(), Vec::new());
    let mut stack: Vec<String> = Vec::new();

    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let low = trimmed.to_ascii_lowercase();
        if low.starts_with("config ") {
            stack.push(trimmed.to_string());
            ensure_stanza(&mut order, &mut map, stack.join(" > "));
            continue;
        }
        if low.starts_with("edit ") {
            if stack
                .last()
                .is_some_and(|s| s.to_ascii_lowercase().starts_with("edit "))
            {
                stack.pop();
            }
            stack.push(trimmed.to_string());
            ensure_stanza(&mut order, &mut map, stack.join(" > "));
            continue;
        }
        if low == "next" {
            if stack
                .last()
                .is_some_and(|s| s.to_ascii_lowercase().starts_with("edit "))
            {
                stack.pop();
            }
            continue;
        }
        if low == "end" {
            while let Some(top) = stack.pop() {
                if top.to_ascii_lowercase().starts_with("config ") {
                    break;
                }
            }
            continue;
        }
        let stanza = if stack.is_empty() {
            "[global]".to_string()
        } else {
            stack.join(" > ")
        };
        let ordered = is_ordered_stanza(&stanza);
        push_stanza_line(&mut order, &mut map, &stanza, trimmed.to_string(), ordered);
    }
    (order, map)
}

pub(super) fn join_mikrotik_continuations(text: &str) -> Vec<String> {
    let mut logical = Vec::new();
    let mut cur = String::new();
    for raw in text.lines() {
        let no_cr = raw.trim_end_matches('\r');
        let trimmed = no_cr.trim();
        if cur.is_empty() && (trimmed.is_empty() || trimmed.starts_with('#')) {
            continue;
        }
        if let Some(prefix) = no_cr.strip_suffix('\\') {
            if cur.is_empty() {
                cur.push_str(prefix.trim());
            } else {
                cur.push(' ');
                cur.push_str(prefix.trim());
            }
        } else if cur.is_empty() {
            logical.push(trimmed.to_string());
        } else {
            cur.push(' ');
            cur.push_str(trimmed);
            logical.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        logical.push(cur);
    }
    logical
}

pub(super) fn parse_mikrotik_stanzas(
    text: &str,
) -> (Vec<String>, std::collections::HashMap<String, Vec<String>>) {
    let mut order = vec!["[global]".to_string()];
    let mut map: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    map.insert("[global]".to_string(), Vec::new());
    let mut current_stanza = "[global]".to_string();

    for line in join_mikrotik_continuations(text) {
        if is_volatile_config_line(&line) {
            continue;
        }
        if line.starts_with('/') {
            current_stanza = line;
            if !map.contains_key(&current_stanza) {
                order.push(current_stanza.clone());
                map.insert(current_stanza.clone(), Vec::new());
            }
        } else {
            let ordered = is_ordered_stanza(&current_stanza);
            push_stanza_line(&mut order, &mut map, &current_stanza, line, ordered);
        }
    }
    (order, map)
}

pub(super) fn parse_config_stanzas(
    text: &str,
) -> (Vec<String>, std::collections::HashMap<String, Vec<String>>) {
    let mut order = Vec::new();
    let mut map: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut current_stanza = "[global]".to_string();
    order.push(current_stanza.clone());
    map.insert(current_stanza.clone(), Vec::new());

    for (idx, &raw) in lines.iter().enumerate() {
        let trimmed = raw.trim();
        if is_volatile_config_line(trimmed) {
            continue;
        }
        let indented = raw.starts_with(' ') || raw.starts_with('\t');
        let next_indented = lines.get(idx + 1).is_some_and(|nxt| {
            (nxt.starts_with(' ') || nxt.starts_with('\t')) && !is_volatile_config_line(nxt.trim())
        });
        let clean = trimmed.to_string();

        if !indented && (is_stanza_header(trimmed) || next_indented) {
            current_stanza = clean;
            if !map.contains_key(&current_stanza) {
                order.push(current_stanza.clone());
                map.insert(current_stanza.clone(), Vec::new());
            }
        } else {
            if !indented {
                current_stanza = "[global]".to_string();
            }
            let ordered = is_ordered_stanza(&current_stanza);
            push_stanza_line(&mut order, &mut map, &current_stanza, clean, ordered);
        }
    }
    (order, map)
}

pub(super) fn parse_config_stanzas_for_vendor(
    vendor: Vendor,
    text: &str,
) -> (Vec<String>, std::collections::HashMap<String, Vec<String>>) {
    match vendor {
        Vendor::JuniperJunos | Vendor::VyOS => parse_junos_stanzas(text),
        Vendor::FortinetFortiOs => parse_fortios_stanzas(text),
        Vendor::MikrotikRouterOs => parse_mikrotik_stanzas(text),
        _ => parse_config_stanzas(text),
    }
}

pub(super) enum LineDiff<'a> {
    Removed(&'a str),
    Added(&'a str),
}

pub(super) fn diff_lines_ordered<'a>(
    before: &'a [String],
    after: &'a [String],
) -> Vec<LineDiff<'a>> {
    let n = before.len();
    let m = after.len();
    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if before[i] == after[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let mut ops = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if before[i] == after[j] {
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            ops.push(LineDiff::Removed(&before[i]));
            i += 1;
        } else {
            ops.push(LineDiff::Added(&after[j]));
            j += 1;
        }
    }
    while i < n {
        ops.push(LineDiff::Removed(&before[i]));
        i += 1;
    }
    while j < m {
        ops.push(LineDiff::Added(&after[j]));
        j += 1;
    }
    ops
}

pub(super) fn negate_cli_command(vendor: Vendor, cmd: &str) -> String {
    if matches!(vendor, Vendor::JuniperJunos | Vendor::VyOS) {
        if let Some(rest) = cmd.strip_prefix("set ") {
            return format!("delete {}", rest.trim());
        }
        return format!("delete {}", cmd.trim());
    }
    if vendor == Vendor::FortinetFortiOs {
        let trimmed = cmd.trim();
        if let Some(rest) = trimmed.strip_prefix("set ") {
            let key = rest.split_whitespace().next().unwrap_or(rest);
            return format!("unset {key}");
        }
        if let Some(rest) = trimmed.strip_prefix("edit ") {
            return format!("delete {rest}");
        }
        return format!("unset {trimmed}");
    }
    let neg = if matches!(vendor, Vendor::HuaweiVrp | Vendor::HuaweiOlt) {
        "undo"
    } else {
        "no"
    };
    let neg_prefix = format!("{neg} ");
    if let Some(stripped) = cmd.strip_prefix(&neg_prefix) {
        return stripped.trim().to_string();
    }
    // For commands with values where Cisco/Huawei expects key-only or full line, full line `no <cmd>` / `undo <cmd>` is valid on modern IOS/VRP
    format!("{neg} {cmd}")
}

pub(super) fn mikrotik_remove_for_add(stanza: &str, add_line: &str) -> String {
    let tokens = split_config_tokens_preserving_quotes(add_line);
    let mut preds = Vec::new();
    for preferred in [
        "name=",
        "comment=",
        "dst-address=",
        "src-address=",
        "address=",
        "interface=",
        "network=",
    ] {
        if let Some(tok) = tokens.iter().find(|t| t.starts_with(preferred)) {
            preds.push(tok.clone());
            if preds.len() >= 2 {
                break;
            }
        }
    }
    if preds.is_empty() {
        for tok in tokens.iter().skip(1) {
            if tok.contains('=') {
                preds.push(tok.clone());
                if preds.len() >= 2 {
                    break;
                }
            }
        }
    }
    let prefix = if stanza == "[global]" { "" } else { stanza };
    if preds.is_empty() {
        format!("{prefix} remove [find] # {add_line}")
            .trim()
            .to_string()
    } else {
        format!("{prefix} remove [find {}]", preds.join(" "))
            .trim()
            .to_string()
    }
}

#[derive(Clone, Copy)]
pub(super) enum RollbackKind {
    WholeAdded,
    WholeRemoved,
    Modified,
}

pub(super) fn append_vendor_rollback(
    vendor: Vendor,
    (stanza, stanza_disp): (&str, &str),
    added: &[String],
    removed: &[String],
    kind: RollbackKind,
    fmt_line: &dyn Fn(&str) -> String,
    out: &mut Vec<String>,
) {
    let whole_added = matches!(kind, RollbackKind::WholeAdded);
    let whole_removed = matches!(kind, RollbackKind::WholeRemoved);
    match vendor {
        Vendor::JuniperJunos | Vendor::VyOS => {
            if whole_added && stanza != "[global]" {
                out.push(format!("delete {stanza_disp}"));
                return;
            }
            for c in added {
                let fc = fmt_line(c);
                if stanza == "[global]" {
                    out.push(negate_cli_command(vendor, &fc));
                } else {
                    out.push(format!("delete {stanza_disp} {fc}"));
                }
            }
            for c in removed {
                let fc = fmt_line(c);
                if stanza == "[global]" {
                    out.push(fc);
                } else {
                    out.push(format!("set {stanza_disp} {fc}"));
                }
            }
        }
        Vendor::FortinetFortiOs => {
            let parts: Vec<&str> = stanza_disp.split(" > ").collect();
            if parts.len() == 2
                && parts[0].to_ascii_lowercase().starts_with("config ")
                && parts[1].to_ascii_lowercase().starts_with("edit ")
            {
                let cfg = parts[0];
                let edit = parts[1];
                out.push(cfg.to_string());
                if whole_added {
                    let entry = edit.trim_start_matches("edit ").trim();
                    out.push(format!("  delete {entry}"));
                } else {
                    out.push(format!("  {edit}"));
                    for c in added {
                        out.push(format!("    {}", negate_cli_command(vendor, &fmt_line(c))));
                    }
                    for c in removed {
                        out.push(format!("    {}", fmt_line(c)));
                    }
                    out.push("  next".to_string());
                }
                out.push("end".to_string());
            } else if stanza != "[global]" {
                out.push(stanza_disp.to_string());
                for c in added {
                    out.push(format!("  {}", negate_cli_command(vendor, &fmt_line(c))));
                }
                for c in removed {
                    out.push(format!("  {}", fmt_line(c)));
                }
                out.push("end".to_string());
            } else {
                for c in added {
                    out.push(negate_cli_command(vendor, &fmt_line(c)));
                }
                for c in removed {
                    out.push(fmt_line(c));
                }
            }
        }
        Vendor::MikrotikRouterOs => {
            for c in added {
                let fc = fmt_line(c);
                if fc.starts_with("add ") {
                    out.push(mikrotik_remove_for_add(stanza_disp, &fc));
                } else {
                    out.push(format!("# reverter em {stanza_disp}: {fc}"));
                }
            }
            for c in removed {
                let fc = fmt_line(c);
                if stanza == "[global]" {
                    out.push(fc);
                } else {
                    out.push(format!("{stanza_disp} {fc}"));
                }
            }
            let _ = (whole_added, whole_removed);
        }
        _ => {
            let exit_cmd = if matches!(vendor, Vendor::HuaweiVrp | Vendor::HuaweiOlt) {
                "quit"
            } else {
                "exit"
            };
            if whole_added {
                if stanza != "[global]" {
                    out.push(negate_cli_command(vendor, stanza_disp));
                } else {
                    for c in added {
                        out.push(negate_cli_command(vendor, &fmt_line(c)));
                    }
                }
            } else if whole_removed {
                if stanza != "[global]" {
                    out.push(stanza_disp.to_string());
                    for c in removed {
                        out.push(format!("  {}", fmt_line(c)));
                    }
                    out.push(exit_cmd.to_string());
                } else {
                    for c in removed {
                        out.push(fmt_line(c));
                    }
                }
            } else if stanza != "[global]" {
                out.push(stanza_disp.to_string());
                for c in added {
                    out.push(format!("  {}", negate_cli_command(vendor, &fmt_line(c))));
                }
                for c in removed {
                    out.push(format!("  {}", fmt_line(c)));
                }
                out.push(exit_cmd.to_string());
            } else {
                for c in added {
                    out.push(negate_cli_command(vendor, &fmt_line(c)));
                }
                for c in removed {
                    out.push(fmt_line(c));
                }
            }
        }
    }
}

pub fn compute_hierarchical_net_diff(
    before: &str,
    after: &str,
    vendor_override: Option<Vendor>,
    sanitize_secrets: bool,
) -> String {
    let vendor = vendor_override.unwrap_or_else(|| detect_config_vendor(before, after));
    let (before_order, before_map) = parse_config_stanzas_for_vendor(vendor, before);
    let (after_order, after_map) = parse_config_stanzas_for_vendor(vendor, after);
    let fmt_line = |s: &str| {
        if sanitize_secrets {
            sanitize_config_line_on_demand(s)
        } else {
            s.to_string()
        }
    };

    let mut all_stanzas = before_order.clone();
    for s in &after_order {
        if !all_stanzas.contains(s) {
            all_stanzas.push(s.clone());
        }
    }

    let mut diff_sections = Vec::new();
    let mut apply_lines = Vec::new();
    let mut rollback_lines = Vec::new();
    let mut changed_blocks = 0usize;
    let mut total_removed = 0usize;
    let mut total_added = 0usize;

    for stanza in &all_stanzas {
        let b_cmds = before_map.get(stanza);
        let a_cmds = after_map.get(stanza);
        let stanza_disp = fmt_line(stanza);
        match (b_cmds, a_cmds) {
            (None, Some(added_cmds)) => {
                changed_blocks += 1;
                total_added += added_cmds.len().max(1);
                let mut block = format!("[+ bloco novo: {stanza_disp}]");
                for c in added_cmds {
                    block.push_str(&format!("\n  + {}", fmt_line(c)));
                }
                diff_sections.push(block);
                append_vendor_rollback(
                    vendor,
                    (stanza, &stanza_disp),
                    &[],
                    added_cmds,
                    RollbackKind::WholeRemoved,
                    &fmt_line,
                    &mut apply_lines,
                );
                append_vendor_rollback(
                    vendor,
                    (stanza, &stanza_disp),
                    added_cmds,
                    &[],
                    RollbackKind::WholeAdded,
                    &fmt_line,
                    &mut rollback_lines,
                );
            }
            (Some(removed_cmds), None) => {
                changed_blocks += 1;
                total_removed += removed_cmds.len().max(1);
                let mut block = format!("[- bloco removido: {stanza_disp}]");
                for c in removed_cmds {
                    block.push_str(&format!("\n  - {}", fmt_line(c)));
                }
                diff_sections.push(block);
                append_vendor_rollback(
                    vendor,
                    (stanza, &stanza_disp),
                    removed_cmds,
                    &[],
                    RollbackKind::WholeAdded,
                    &fmt_line,
                    &mut apply_lines,
                );
                append_vendor_rollback(
                    vendor,
                    (stanza, &stanza_disp),
                    &[],
                    removed_cmds,
                    RollbackKind::WholeRemoved,
                    &fmt_line,
                    &mut rollback_lines,
                );
            }
            (Some(b_list), Some(a_list)) => {
                let ordered = is_ordered_stanza(stanza);
                if ordered {
                    let ops = diff_lines_ordered(b_list, a_list);
                    if ops.is_empty() {
                        continue;
                    }
                    changed_blocks += 1;
                    let mut block = format!("[~ bloco (ordenado): {stanza_disp}]");
                    let mut removed_vec = Vec::new();
                    let mut added_vec = Vec::new();
                    for op in ops {
                        match op {
                            LineDiff::Removed(c) => {
                                total_removed += 1;
                                removed_vec.push(c.to_string());
                                block.push_str(&format!("\n  - {}", fmt_line(c)));
                            }
                            LineDiff::Added(c) => {
                                total_added += 1;
                                added_vec.push(c.to_string());
                                block.push_str(&format!("\n  + {}", fmt_line(c)));
                            }
                        }
                    }
                    diff_sections.push(block);
                    append_vendor_rollback(
                        vendor,
                        (stanza, &stanza_disp),
                        &removed_vec,
                        &added_vec,
                        RollbackKind::Modified,
                        &fmt_line,
                        &mut apply_lines,
                    );
                    append_vendor_rollback(
                        vendor,
                        (stanza, &stanza_disp),
                        &added_vec,
                        &removed_vec,
                        RollbackKind::Modified,
                        &fmt_line,
                        &mut rollback_lines,
                    );
                } else {
                    let removed: Vec<String> = b_list
                        .iter()
                        .filter(|c| !a_list.contains(c))
                        .cloned()
                        .collect();
                    let added: Vec<String> = a_list
                        .iter()
                        .filter(|c| !b_list.contains(c))
                        .cloned()
                        .collect();
                    if removed.is_empty() && added.is_empty() {
                        continue;
                    }
                    changed_blocks += 1;
                    total_removed += removed.len();
                    total_added += added.len();
                    let mut block = format!("[~ bloco: {stanza_disp}]");
                    for c in &removed {
                        block.push_str(&format!("\n  - {}", fmt_line(c)));
                    }
                    for c in &added {
                        block.push_str(&format!("\n  + {}", fmt_line(c)));
                    }
                    diff_sections.push(block);
                    append_vendor_rollback(
                        vendor,
                        (stanza, &stanza_disp),
                        &removed,
                        &added,
                        RollbackKind::Modified,
                        &fmt_line,
                        &mut apply_lines,
                    );
                    append_vendor_rollback(
                        vendor,
                        (stanza, &stanza_disp),
                        &added,
                        &removed,
                        RollbackKind::Modified,
                        &fmt_line,
                        &mut rollback_lines,
                    );
                }
            }
            (None, None) => {}
        }
    }

    if diff_sections.is_empty() {
        return format!(
            "## Net Diff (vendor: {})\nNenhuma diferença semântica encontrada (ruído volátil ignorado).",
            vendor.as_str()
        );
    }

    let mut out = format!(
        "## Net Diff (vendor: {}, blocos alterados: {}, -removidos: {}, +adicionados: {})\n\n{}",
        vendor.as_str(),
        changed_blocks,
        total_removed,
        total_added,
        diff_sections.join("\n\n")
    );
    if !apply_lines.is_empty() {
        out.push_str("\n\n### Remediação Sugerida (aplicar before -> after)\n```text\n");
        out.push_str(&apply_lines.join("\n"));
        out.push_str("\n```");
    }
    if !rollback_lines.is_empty() {
        out.push_str("\n\n### Rollback Sugerido\n```text\n");
        out.push_str(&rollback_lines.join("\n"));
        out.push_str("\n```");
    }
    out
}

pub(super) fn net_diff(args: &Value, ctx: &CallCtx<'_>, _exec: &Exec<'_>) -> Result<String> {
    let before_arg = str_arg(args, "before")?;
    let after_arg = str_arg(args, "after")?;
    let before = load_config_input_checked(before_arg, ctx)?;
    let after = load_config_input_checked(after_arg, ctx)?;
    let vendor_override = opt_str(args, "vendor").and_then(Vendor::parse);
    let sanitize_secrets = args["sanitize_secrets"].as_bool().unwrap_or(false);
    Ok(compute_hierarchical_net_diff(
        &before,
        &after,
        vendor_override,
        sanitize_secrets,
    ))
}
