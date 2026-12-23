//! What each device's CLI is known to take, and the check of commands that
//! code will send to it later.
//!
//! A template written for one family of a vendor looks right to a reader and
//! is refused by the other (`interface gpon_olt-1/1/1` against
//! `gpon-olt_1/1/1`), and the first to find out was the client. So the shape
//! of every command a device took or refused is kept, with every line of its
//! own configuration that went by, and [`check`] compares new commands with
//! them without sending anything.
//!
//! Only shapes are kept: numbers become `#`, names and serials `<v>`, and
//! whatever follows a password or a community is dropped.
//!
//! `new` is not `wrong`: it only means nobody saw this device take it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

use regex::Regex;
use serde::{Deserialize, Serialize};

use super::{cli_help, terminal, Vendor};

const MAX_SHAPES: usize = 4000;

/// A value of this time: a name, a serial, a placeholder of a template.
const ANY: &str = "<v>";
/// Everything to the end of the line, whatever it is.
const REST: &str = "<rest>";

#[derive(Default, Clone, Serialize, Deserialize)]
struct Known {
    vendor: String,
    accepted: BTreeSet<String>,
    #[serde(default)]
    refused: BTreeMap<String, String>,
}

static KNOWN: Mutex<Option<HashMap<String, Known>>> = Mutex::new(None);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Verdict {
    Accepted,
    /// Another device of the vendor took it.
    Elsewhere(String),
    Refused(String),
    /// This device writes the same thing differently.
    Differs(String),
    New,
}

// --- shapes --------------------------------------------------------------------

/// The next word is a name of this network, not the CLI's.
const NAMED: &[&str] = &[
    "name",
    "alias",
    "hostname",
    "sysname",
    "username",
    "user",
    "login",
    "profile",
    "template",
    "type",
    "group",
    "sn",
    "serial",
    "serial-number",
    "mac",
    "vrf",
    "vpn-instance",
    "route-map",
    "policy",
    "route-policy",
    "access-list",
    "acl",
    "prefix-list",
    "pool",
    "domain",
];
/// The rest of the line is text, or a secret.
const OPEN: &[&str] = &[
    "description",
    "remark",
    "comment",
    "banner",
    "password",
    "passwd",
    "secret",
    "community",
    "key",
    "key-string",
    "psk",
    "pre-shared-key",
    "cipher",
    "irreversible-cipher",
    "md5",
    "auth-key",
    "authentication-key",
    "token",
];

/// `{slot}`, `{{.Pon}}`, `${pon}`, `%{pon}`, `$pon`, `%s`, `<pon>`.
static HOLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[$%]?\{\{?[^{}]*\}?\}|\$[A-Za-z_]\w*|%[-0-9.]*[sdvq]|<[A-Za-z_][\w. -]*>").unwrap()
});
/// `1/15/1`, `10.0.0.1/24`, `100,200-210`.
static NUMBERS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[0-9#]+(?:[/.:,-][0-9#]+)*").unwrap());
/// An ONT serial, a MAC, a long hash.
static IDENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?i:[a-z]{4}[0-9a-f]{8}|[0-9a-f]{12,}|(?:[0-9a-f]{2}[:-]){5}[0-9a-f]{2}|(?:[0-9a-f]{4}[.-]){2}[0-9a-f]{4}|[0-9a-f]*:[0-9a-f:]*:[0-9a-f:/]*)$",
    )
    .unwrap()
});

fn word(tok: &str) -> String {
    let t = tok.trim_matches(|c| matches!(c, '"' | '\'' | '`' | ';'));
    let holed = HOLE.replace_all(t, "#");
    if holed == "#" && t != "#" || IDENT.is_match(t) {
        return ANY.into();
    }
    if t.starts_with(|c: char| c.is_ascii_digit()) {
        return "#".into();
    }
    // `GENERICA`, `Cliente`: a value. `GigabitEthernet0/1` is an interface.
    if !holed.contains(|c: char| c.is_ascii_digit() || c == '#')
        && t.contains(|c: char| c.is_ascii_uppercase())
    {
        return ANY.into();
    }
    NUMBERS
        .replace_all(&holed, "#")
        .to_ascii_lowercase()
        .to_string()
}

fn shape(cmd: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut named = false;
    for tok in cmd.split_whitespace() {
        if named {
            out.push(ANY.into());
            named = false;
            continue;
        }
        let w = word(tok);
        named = NAMED.contains(&w.as_str());
        let open = OPEN.contains(&w.as_str());
        out.push(w);
        if open {
            out.push(REST.into());
            break;
        }
    }
    out
}

fn same_word(a: &str, b: &str) -> bool {
    a == b || a == ANY || b == ANY
}

/// Whether `cmd` is the command `known`; `start`: or the beginning of it
/// (`no onu 16` undoes `onu 16 type X sn Y`).
fn same(cmd: &[String], known: &[&str], start: bool) -> bool {
    for (i, w) in cmd.iter().enumerate() {
        match known.get(i) {
            Some(&REST) => return true,
            Some(k) if w == REST || same_word(w, k) => {
                if w == REST {
                    return true;
                }
            }
            _ => return false,
        }
    }
    start || known.len() == cmd.len() || known.get(cmd.len()) == Some(&REST)
}

/// The letters alone: `gpon_olt-#` and `gpon-olt_#` are the same words.
fn letters(shape: &str) -> String {
    shape
        .replace(ANY, "")
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

// --- RouterOS: a path, a verb and parameters in any order -----------------------

const ROS_VERBS: &[&str] = &[
    "add",
    "set",
    "print",
    "remove",
    "enable",
    "disable",
    "export",
    "monitor",
    "monitor-traffic",
    "move",
    "unset",
    "reset",
    "reset-counters",
    "get",
    "find",
    "edit",
    "comment",
    "run",
    "save",
    "load",
    "release",
    "renew",
    "check-for-updates",
    "install",
    "ping",
];

/// `path verb|key key`; `path` is where the lines of an export are.
fn ros_shape(line: &str, path: &mut String) -> Option<String> {
    let line = line.trim();
    if line.is_empty() || line.starts_with(['#', ':', '}', '{']) {
        return None;
    }
    let words = ros_words(line);
    let (mut head, mut verb) = (Vec::new(), None);
    let mut keys: BTreeSet<String> = BTreeSet::new();
    for w in words {
        if verb.is_none() {
            let parts: Vec<&str> = w.split('/').filter(|p| !p.is_empty()).collect();
            for p in parts {
                if verb.is_none() && ROS_VERBS.contains(&p) {
                    verb = Some(p.to_string());
                } else {
                    head.push(p.to_ascii_lowercase());
                }
            }
            continue;
        }
        if w == "where" {
            break;
        }
        if let Some((k, _)) = w.split_once('=') {
            keys.insert(k.to_ascii_lowercase());
        }
    }
    if line.starts_with('/') {
        *path = head.join(" ");
    } else if path.is_empty() {
        return None;
    } else if !head.is_empty() {
        // `servers add ...` typed inside a path: not worth guessing.
        return None;
    }
    let keys: Vec<String> = keys.into_iter().collect();
    Some(format!("{path} {}|{}", verb?, keys.join(" ")))
}

/// Words of a RouterOS line: quotes and `[find ...]` hold together.
fn ros_words(line: &str) -> Vec<String> {
    let (mut out, mut cur) = (Vec::new(), String::new());
    let (mut quoted, mut depth) = (false, 0usize);
    for c in line.chars() {
        match c {
            '"' => quoted = !quoted,
            '[' if !quoted => depth += 1,
            ']' if !quoted => depth = depth.saturating_sub(1),
            _ => {}
        }
        if c.is_whitespace() && !quoted && depth == 0 {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn is_ros(vendor: Vendor) -> bool {
    vendor == Vendor::MikrotikRouterOs
}

// --- what is kept --------------------------------------------------------------

fn dir() -> PathBuf {
    super::learned_root().join("cli-known")
}

fn file(device: &str) -> PathBuf {
    dir().join(format!(
        "{}.json",
        super::probe::sanitize_path_component(&device.replace(['/', '\\'], "__"))
    ))
}

fn with<R>(f: impl FnOnce(&mut HashMap<String, Known>) -> R) -> Option<R> {
    let mut guard = KNOWN.lock().ok()?;
    let all = guard.get_or_insert_with(|| {
        let mut all = HashMap::new();
        for e in std::fs::read_dir(dir()).into_iter().flatten().flatten() {
            let read = std::fs::read_to_string(e.path())
                .ok()
                .and_then(|t| serde_json::from_str::<(String, Known)>(&t).ok());
            if let Some((device, k)) = read {
                all.insert(device, k);
            }
        }
        all
    });
    Some(f(all))
}

/// Best effort: a failed write only costs what this run learned.
fn save(device: &str, k: &Known) {
    let path = file(device);
    let tmp = path.with_extension("json.tmp");
    let _ = std::fs::create_dir_all(dir());
    let saved = serde_json::to_string(&(device, k)).is_ok_and(|t| std::fs::write(&tmp, t).is_ok());
    if saved {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// `show running-config`, `display current-configuration`, `/export`: every
/// line of the answer is one the device writes itself.
fn prints_config(cmd: &str) -> bool {
    let c = cmd.trim().to_ascii_lowercase();
    let mut w = c.split_whitespace();
    let (first, second) = (w.next().unwrap_or(""), w.next().unwrap_or(""));
    match first {
        "show" | "sh" => second.len() >= 3 && "running-config startup-config".contains(second),
        "display" | "dis" => {
            second.starts_with("cur") || second.starts_with("saved") || second == "this"
        }
        _ => first.starts_with('/') && c.contains("export") || first == "export",
    }
}

fn config_shapes(vendor: Vendor, text: &str) -> BTreeSet<String> {
    if is_ros(vendor) {
        let joined = text.replace("\r", "").replace("\\\n", "");
        let mut path = String::new();
        return joined
            .lines()
            .filter_map(|l| ros_shape(l, &mut path))
            .collect();
    }
    text.lines()
        .map(str::trim)
        .filter(|l| {
            l.starts_with(|c: char| c.is_ascii_lowercase()) && l.contains(' ') && l.len() < 300
        })
        .map(|l| shape(l).join(" "))
        .collect()
}

/// One word is a mode change, or a password typed at a prompt.
fn command_shape(vendor: Vendor, cmd: &str) -> Option<String> {
    let cmd = cmd.trim();
    if cmd.contains('\n') || zerith_security::redact_exact(cmd) != cmd {
        return None;
    }
    if is_ros(vendor) {
        return ros_shape(cmd, &mut String::new());
    }
    (cmd.starts_with(|c: char| c.is_ascii_lowercase()) && cmd.contains(' '))
        .then(|| shape(cmd).join(" "))
}

fn device_of(id: &str) -> Option<String> {
    terminal::terminal_meta(id)?.1
}

fn skips(vendor: Vendor) -> bool {
    cli_help::is_shell(vendor) || vendor == Vendor::Generic
}

/// A terminal's device took `cmd` and answered `out`.
pub(super) fn accepted(id: &str, vendor: Vendor, cmd: &str, out: &str) {
    if skips(vendor) {
        return;
    }
    let Some(device) = device_of(id) else { return };
    let own = command_shape(vendor, cmd);
    let config = if prints_config(cmd) {
        config_shapes(vendor, &zerith_security::redact_exact(out))
    } else {
        BTreeSet::new()
    };
    keep(&device, vendor, own, config);
}

fn keep(device: &str, vendor: Vendor, own: Option<String>, config: BTreeSet<String>) {
    if own.is_none() && config.is_empty() {
        return;
    }
    with(|all| {
        let k = all.entry(device.to_string()).or_default();
        k.vendor = vendor.as_str().into();
        let mut changed = own.as_ref().is_some_and(|s| k.refused.remove(s).is_some());
        for s in own.into_iter().chain(config) {
            changed |= k.accepted.len() < MAX_SHAPES && k.accepted.insert(s);
        }
        if changed {
            save(device, k);
        }
    });
}

/// A terminal's device refused `cmd`. Only what the syntax got wrong: a
/// missing item or a missing right says nothing about the command.
pub(super) fn refused(id: &str, vendor: Vendor, cmd: &str, why: &str) {
    let syntax = ["comando", "sintaxe", "parâmetro", "(ZTE)"]
        .iter()
        .any(|w| why.contains(w));
    if !syntax || skips(vendor) {
        return;
    }
    let (Some(device), Some(s)) = (device_of(id), command_shape(vendor, cmd)) else {
        return;
    };
    with(|all| {
        let k = all.entry(device.clone()).or_default();
        k.vendor = vendor.as_str().into();
        // Taken before: refused now for its mode, not for how it is written.
        if !k.accepted.contains(&s) && k.refused.insert(s, why.into()).is_none() {
            save(&device, k);
        }
    });
}

// --- the check -----------------------------------------------------------------

/// Mode changes, confirmations and script lines: nothing to compare.
fn plain(cmd: &str) -> bool {
    let c = cmd.trim().to_ascii_lowercase();
    !c.contains(' ')
        || matches!(
            c.as_str(),
            "configure terminal" | "conf t" | "commit confirmed"
        )
}

/// The verb that undoes a line, and what is left of it.
fn undone(words: &[String]) -> Option<&[String]> {
    matches!(words.first().map(String::as_str), Some("no" | "undo")).then(|| &words[1..])
}

fn takes(k: &Known, vendor: Vendor, s: &str) -> bool {
    if is_ros(vendor) {
        let (head, keys) = s.split_once('|').unwrap_or((s, ""));
        let mut known = k
            .accepted
            .iter()
            .filter_map(|a| a.split_once('|'))
            .filter(|(h, _)| *h == head)
            .peekable();
        if known.peek().is_none() {
            return false;
        }
        let all: BTreeSet<&str> = known.flat_map(|(_, k)| k.split(' ')).collect();
        return keys
            .split(' ')
            .all(|k| k == "numbers" || k.is_empty() || all.contains(k));
    }
    let words: Vec<String> = s.split(' ').map(str::to_string).collect();
    k.accepted.iter().any(|a| {
        let a: Vec<&str> = a.split(' ').collect();
        same(&words, &a, false)
            || undone(&words).is_some_and(|w| !w.is_empty() && same(w, &a, true))
    })
}

fn judge(all: &HashMap<String, Known>, device: &str, vendor: Vendor, cmd: &str) -> Verdict {
    let mut path = String::new();
    let s = if is_ros(vendor) {
        match ros_shape(cmd, &mut path) {
            Some(s) => s,
            None => return Verdict::New,
        }
    } else {
        shape(cmd).join(" ")
    };
    if let Some(k) = all.get(device) {
        if takes(k, vendor, &s) {
            return Verdict::Accepted;
        }
        if let Some(why) = k.refused.get(&s) {
            return Verdict::Refused(why.clone());
        }
        if !is_ros(vendor) {
            let words: Vec<String> = s.split(' ').map(str::to_string).collect();
            let bare = undone(&words).map_or_else(|| s.clone(), |w| w.join(" "));
            let mine = letters(&bare);
            let twin = k
                .accepted
                .iter()
                .find(|a| letters(a) == mine && **a != bare);
            if let Some(a) = twin.filter(|_| mine.len() > 6) {
                return Verdict::Differs(a.clone());
            }
        }
    }
    let mut others: Vec<&String> = all
        .iter()
        .filter(|(d, k)| *d != device && k.vendor == vendor.as_str() && takes(k, vendor, &s))
        .map(|(d, _)| d)
        .collect();
    others.sort();
    others
        .first()
        .map_or(Verdict::New, |d| Verdict::Elsewhere((*d).clone()))
}

/// Compares `cmds` with what `device` is known to take. `backup` is its last
/// saved configuration, if there is one. Sends nothing.
pub(super) fn check(
    device: &str,
    vendor: Vendor,
    cmds: &[String],
    backup: Option<&str>,
) -> serde_json::Value {
    if skips(vendor) {
        return serde_json::json!({
            "device": device,
            "note": "sem conferência: o fabricante não foi identificado ou é um shell Linux",
        });
    }
    if let Some(text) = backup {
        keep(
            device,
            vendor,
            None,
            config_shapes(vendor, &zerith_security::redact_exact(text)),
        );
    }
    let (mut ok, mut rows, mut known) = (0usize, Vec::new(), 0usize);
    let mut bad = 0usize;
    with(|all| {
        known = all.get(device).map_or(0, |k| k.accepted.len());
        for cmd in cmds {
            let told = match plain(cmd) {
                true => None,
                false => match judge(all, device, vendor, cmd) {
                    Verdict::Accepted => None,
                    Verdict::Elsewhere(d) => Some(format!(
                        "nunca visto neste equipamento; aceito em {d}, do mesmo fabricante"
                    )),
                    Verdict::Refused(why) => {
                        bad += 1;
                        Some(format!("RECUSADO antes por este equipamento ({why})"))
                    }
                    Verdict::Differs(a) => {
                        bad += 1;
                        Some(format!("ESCRITA DIFERENTE: este equipamento usa `{a}`"))
                    }
                    Verdict::New => Some("nunca visto".into()),
                },
            };
            match told {
                None => ok += 1,
                Some(t) => rows.push(serde_json::json!({"command": cmd, "result": t})),
            }
        }
    });
    let mut out = serde_json::json!({
        "device": device,
        "accepted_before": format!("{ok} de {}", cmds.len()),
        "problems": bad,
        "to_look_at": rows,
    });
    if ok < cmds.len() {
        out["note"] = if known < 20 {
            format!(
                "o Zerith ainda conhece pouco este equipamento ({known} formas): leia a configuração \
                 dele uma vez no terminal (`{}`, só leitura) e repita a conferência",
                super::probe::default_backup_command_for_vendor(Some(vendor.as_str()))
            )
        } else {
            "`nunca visto` não quer dizer errado: confirme com o `?` do equipamento ou com a \
             configuração atual"
                .to_string()
        }
        .into();
    }
    out
}

// --- commands inside code --------------------------------------------------------

/// Text that types into a device, inside a string or on its own line.
static IN_CODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r#"(?im)(?:^|["'`]|\\n)\s*(?:"#,
        r"(?:no |undo )?interface (?:x?gpon|epon|pon|x?gei|gigabit|tengig|ethernet|vlan|smartgroup)\S*",
        r"|(?:no|undo) onu\b|onu \S+ type |ont (?:add|delete|modify) |pon-onu-mng |service-port ",
        r"|gemport \S+ |tcont \S+ |configure terminal\b|system-view\b",
        r"|(?:show|display) (?:gpon|epon|pon|onu|ont|interface|running|current|ip|mac|optical)\b",
        r"|/(?:interface|ip|ppp|queue|routing|system|tool)(?:[ /][\w-]+)* (?:add|set|remove|print|disable|enable)\b",
        r")"
    ))
    .unwrap()
});
/// A shell line that changes a file on a server.
static REMOTE_WRITE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(?:cat|tee)\s*>|>\s*\S+\.(?:py|go|ts|js|sh|sql|php|rb)\b|sed -i|write_text|open\([^)]*['"][wa]b?['"]|insert into|update \w+ set|\bscp\b"#)
        .unwrap()
});

/// Whether this call wrote code (here or on a server) that sends commands to
/// network equipment. A device script run once and thrown away is not it.
pub fn writes_device_commands(tool: &str, args: &serde_json::Value) -> bool {
    let text = match tool {
        "write_file" | "edit_file" | "multi_edit" | "apply_patch" => {
            let path = args["path"].as_str().unwrap_or("").to_ascii_lowercase();
            let prose = [".md", ".txt", ".cfg", ".rsc", ".conf", ".log"];
            if prose.iter().any(|e| path.ends_with(e)) {
                return false;
            }
            let mut text = String::new();
            for key in ["content", "new_string", "patch"] {
                text.push_str(args[key].as_str().unwrap_or(""));
                text.push('\n');
            }
            for e in args["edits"].as_array().into_iter().flatten() {
                text.push_str(e["new_string"].as_str().unwrap_or(""));
                text.push('\n');
            }
            text
        }
        "shell" | "execute_code" => {
            let key = if tool == "shell" { "command" } else { "code" };
            let t = args[key].as_str().unwrap_or("");
            if !(t.contains("ssh ") || t.contains("docker ")) || !REMOTE_WRITE.is_match(t) {
                return false;
            }
            t.to_string()
        }
        _ => return false,
    };
    IN_CODE.is_match(&text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const C300: &str = "interface gpon-olt_1/15/1\n  onu 16 type GENERICA sn ABCD12345678\n!\ninterface gpon-onu_1/15/1:16\n  name CLIENTE UM\n  tcont 1 profile 1G\n  gemport 1 name internet tcont 1\n  service-port 1 vport 1 user-vlan 100 vlan 100\n!\nsnmp-server community segredo123 ro\n";

    fn verdicts(device: &str, vendor: Vendor, cmds: &[&str]) -> Vec<Verdict> {
        with(|all| {
            cmds.iter()
                .map(|c| judge(all, device, vendor, c))
                .collect::<Vec<_>>()
        })
        .unwrap()
    }

    fn teach(device: &str, vendor: Vendor, config: &str) {
        keep(device, vendor, None, config_shapes(vendor, config));
    }

    /// The case that reached a client: the removal of one ZTE family offered
    /// to the other.
    #[test]
    fn a_template_of_the_other_family_is_caught_before_it_is_sent() {
        teach("t1/c300", Vendor::ZteOlt, C300);
        teach(
            "t1/c600",
            Vendor::ZteOlt,
            "interface gpon_olt-1/3/1\n  onu 2 type X sn ABCD00000001\n",
        );
        let v = verdicts(
            "t1/c300",
            Vendor::ZteOlt,
            &[
                "interface gpon_olt-1/{slot}/{pon}",
                "interface gpon-olt_1/{{.Slot}}/%d",
                "no onu ${id}",
                "onu $ID type BRIDGE sn %s",
                "onu 3 vendor X",
            ],
        );
        assert_eq!(v[0], Verdict::Differs("interface gpon-olt_#".into()));
        assert_eq!(
            v[1..4],
            [Verdict::Accepted, Verdict::Accepted, Verdict::Accepted]
        );
        assert_eq!(v[4], Verdict::New);
        // And each family keeps its own.
        let v = verdicts("t1/c600", Vendor::ZteOlt, &["interface gpon_olt-1/1/1"]);
        assert_eq!(v, [Verdict::Accepted]);
    }

    #[test]
    fn nothing_secret_or_personal_is_kept() {
        let kept = config_shapes(Vendor::ZteOlt, C300);
        let all = kept.iter().cloned().collect::<Vec<_>>().join("\n");
        for word in [
            "segredo", "abcd", "12345678", "cliente", "generica", "internet",
        ] {
            assert!(!all.to_lowercase().contains(word), "{word} in:\n{all}");
        }
        assert!(kept.contains("snmp-server community <rest>"), "{all}");
        assert_eq!(command_shape(Vendor::ZteOlt, "umaSenhaSozinha"), None);
    }

    #[test]
    fn routeros_parameters_match_in_any_order_and_a_wrong_one_does_not() {
        teach(
            "t2/ccr",
            Vendor::MikrotikRouterOs,
            "# 2026\n/ip address\nadd address=10.0.0.1/24 interface=ether1 \\\n    network=10.0.0.0\n/interface vlan\nadd interface=sfp1 name=\"v 10\" vlan-id=10\nset [ find default=yes ] mtu=1500\n",
        );
        let v = verdicts(
            "t2/ccr",
            Vendor::MikrotikRouterOs,
            &[
                "/ip address add interface={if} address=$ip",
                "/ip/address/add address=1.1.1.1/32 interface=lo",
                "/interface vlan add vlan-id=20 name=x interface=sfp1",
                "/interface vlan add vlanid=20 interface=sfp1",
                "/ip adress add address=1.1.1.1",
            ],
        );
        assert_eq!(
            v[..3],
            [Verdict::Accepted, Verdict::Accepted, Verdict::Accepted]
        );
        assert_eq!(v[3..], [Verdict::New, Verdict::New]);
    }

    #[test]
    fn the_report_names_the_problem_and_says_how_to_know_more() {
        teach("t3/olt", Vendor::ZteOlt, C300);
        let cmds = ["configure terminal", "interface gpon_olt-1/1/1", "end"].map(String::from);
        let r = check("t3/olt", Vendor::ZteOlt, &cmds, None);
        assert_eq!(r["problems"], 1, "{r}");
        assert_eq!(r["accepted_before"], "2 de 3");
        assert!(
            r["note"].as_str().unwrap().contains("show running-config"),
            "{r}"
        );
        let r = check("t3/linux", Vendor::Linux, &cmds, None);
        assert!(r["note"].as_str().unwrap().contains("sem conferência"));
    }

    /// Real configuration, read only: `ZERITH_CONFIG=<arquivo> ZERITH_VENDOR=...`.
    #[test]
    #[ignore]
    fn measure_a_real_config() {
        let text = std::fs::read_to_string(std::env::var("ZERITH_CONFIG").unwrap()).unwrap();
        let vendor = Vendor::parse(&std::env::var("ZERITH_VENDOR").unwrap()).unwrap();
        let t = std::time::Instant::now();
        let shapes = config_shapes(vendor, &text);
        println!(
            "MEDIDA config: {} linhas viram {} formas em {:.1} ms",
            text.lines().count(),
            shapes.len(),
            t.elapsed().as_secs_f32() * 1e3
        );
        for s in &shapes {
            println!("FORMA {s}");
        }
        let cmds: Vec<String> = text.lines().take(400).map(str::to_string).collect();
        let t = std::time::Instant::now();
        let r = check("real/x", vendor, &cmds, Some(&text));
        println!(
            "MEDIDA conferir {}: {:.1} ms",
            cmds.len(),
            t.elapsed().as_secs_f32() * 1e3
        );
        println!(
            "aceitos {}, problemas {}",
            r["accepted_before"], r["problems"]
        );
    }

    #[test]
    fn code_that_sends_commands_is_told_from_everything_else() {
        let w = |tool: &str, args: serde_json::Value| writes_device_commands(tool, &args);
        assert!(w(
            "edit_file",
            json!({"path": "a/zte.go", "new_string": "cmd := \"show gpon onu by sn \" + sn"})
        ));
        assert!(w(
            "multi_edit",
            json!({"path": "t.ts", "edits": [{"new_string": "`interface gpon-olt_1/${slot}`"}]})
        ));
        assert!(w(
            "shell",
            json!({"command": "ssh root@h 'cat > /opt/x/p.py <<EOF\nrun(\"no onu 16\")\nEOF'"})
        ));
        // A reading, a one-off script, a note and plain code.
        assert!(!w(
            "shell",
            json!({"command": "ssh root@h 'grep -rn \"show gpon\" /opt/x'"})
        ));
        assert!(!w(
            "shell",
            json!({"command": "python - <<E\nsend('configure terminal')\nE"})
        ));
        assert!(!w(
            "write_file",
            json!({"path": "n.md", "content": "`show ip route`"})
        ));
        assert!(!w(
            "write_file",
            json!({"path": "n.go", "content": "func show() {}"})
        ));
    }
}
