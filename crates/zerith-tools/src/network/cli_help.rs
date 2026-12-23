//! What a device's own `?` said, kept so a refused command comes back with
//! what the CLI does take there.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use super::{terminal, Vendor};

/// scope → words typed before the `?` → options listed.
type Known = HashMap<String, BTreeMap<String, Vec<String>>>;

static KNOWN: Mutex<Option<Known>> = Mutex::new(None);

const MAX_PREFIXES: usize = 300;
const MAX_OPTIONS: usize = 40;

fn file() -> std::path::PathBuf {
    super::learned_root().join("cli-help.json")
}

/// `show ip ?` asks the CLI; `echo $?` does not.
pub(super) fn is_help(cmd: &str) -> bool {
    let c = cmd.trim();
    c == "?" || c.ends_with(" ?")
}

/// A shell reads `?` and pipes its own way.
pub(super) fn is_shell(vendor: Vendor) -> bool {
    matches!(vendor, Vendor::Linux | Vendor::Proxmox)
}

/// The vendor's CLI, or the device's own when the vendor is unknown.
fn scope(id: &str) -> Option<String> {
    let (vendor, device, _) = terminal::terminal_meta(id)?;
    match vendor.filter(|v| v != Vendor::Generic.as_str()) {
        Some(v) => Some(format!("vendor:{v}")),
        None => Some(format!("device:{}", device?)),
    }
}

/// A serial, address or port in a command is this time's, not the CLI's.
fn general(word: &str) -> String {
    let w = word.to_ascii_lowercase();
    if w.contains(|c: char| c.is_ascii_digit()) {
        "<x>".into()
    } else {
        w
    }
}

fn prefix(cmd: &str) -> Vec<String> {
    cmd.trim()
        .trim_end_matches('?')
        .split_whitespace()
        .map(general)
        .collect()
}

/// Options in a help screen: an indented word, then its description.
fn options(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in text.lines().filter(|l| l.starts_with(' ')) {
        let body = l.trim();
        let (word, rest) = body.split_once("  ").unwrap_or((body, ""));
        let one = !word.contains(' ') && (!rest.is_empty() || word.starts_with('<'));
        // Names of this device's own objects (ONUs, ports) are not syntax.
        let own = word.contains(|c: char| c.is_ascii_digit()) && !word.starts_with('<');
        if one && !own && word.len() <= 40 && !out.iter().any(|o| o == word) {
            out.push(word.to_string());
        }
        if out.len() == MAX_OPTIONS {
            break;
        }
    }
    out
}

fn with<R>(f: impl FnOnce(&mut Known) -> R) -> Option<R> {
    let mut guard = KNOWN.lock().ok()?;
    let known = guard.get_or_insert_with(|| {
        std::fs::read_to_string(file())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    });
    Some(f(known))
}

/// Keeps what `cmd ?` listed.
pub(super) fn learn(id: &str, cmd: &str, text: &str) {
    let (Some(scope), found) = (scope(id), options(text)) else {
        return;
    };
    if found.is_empty() {
        return;
    }
    let key = prefix(cmd).join(" ");
    with(|known| {
        let slot = known.entry(scope).or_default();
        if slot.get(&key) == Some(&found) || slot.len() >= MAX_PREFIXES && !slot.contains_key(&key)
        {
            return;
        }
        slot.insert(key, found);
        let path = file();
        let tmp = path.with_extension("json.tmp");
        let saved =
            serde_json::to_string_pretty(known).is_ok_and(|t| std::fs::write(&tmp, t).is_ok());
        if saved {
            let _ = std::fs::rename(&tmp, &path);
        }
    });
}

/// The longest start of `cmd` whose `?` is known, with its options.
fn known_after(id: &str, cmd: &str) -> Option<(String, Vec<String>)> {
    let (scope, words) = (scope(id)?, prefix(cmd));
    with(|known| {
        let slot = known.get(&scope)?;
        (1..=words.len()).rev().find_map(|n| {
            let key = words[..n].join(" ");
            slot.get(&key).map(|o| (key.clone(), o.clone()))
        })
    })?
}

const SHELL_FILTERS: &[&str] = &[
    "head", "tail", "grep", "egrep", "awk", "sed", "wc", "sort", "uniq", "cut", "less",
];

/// What to try in place of a refused `cmd`; empty when nothing is known.
pub(super) fn hint(id: &str, vendor: Vendor, cmd: &str) -> String {
    if is_shell(vendor) || is_help(cmd) {
        return String::new();
    }
    let mut out = String::new();
    let shell = cmd.contains("2>")
        || cmd.split('|').skip(1).any(|p| {
            p.split_whitespace()
                .next()
                .is_some_and(|w| SHELL_FILTERS.contains(&w))
        });
    if shell {
        out.push_str(match vendor {
            Vendor::MikrotikRouterOs => {
                "[esta CLI não tem os filtros do Linux: use `where` ou `count-only` no `print`]\n"
            }
            // It takes some of them, in a syntax of its own.
            Vendor::CiscoNxos => {
                "[aqui o filtro tem sintaxe própria: `| include TEXTO`; veja os outros com `| ?`]\n"
            }
            _ => {
                "[esta CLI não tem os filtros do Linux: reenvie sem eles; `| include TEXTO` só \
                 onde o `?` mostrar `|`]\n"
            }
        });
    }
    if let Some((at, opts)) = known_after(id, cmd) {
        out.push_str(&format!(
            "[depois de `{at}` esta CLI aceita: {}]\n",
            opts.join(", ")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: &str = "show gpon\n  blacklist              ONU black list.\n  onu                    Show onu settings\n  profile                Access GPON Profile settings\n  onu-0104               ONU settings\n  <1-128>                ONU index\n  |        Use output filter\n  <cr>\nOLT# show gpon\n% Incomplete command.\n";

    #[test]
    fn a_help_screen_gives_its_words_and_not_the_devices_own_names() {
        assert_eq!(
            options(SCREEN),
            ["blacklist", "onu", "profile", "<1-128>", "|", "<cr>"]
        );
        assert!(is_help("show gpon ?") && is_help("?") && !is_help("echo rc=$?"));
        assert_eq!(
            prefix("show gpon onu abcd12345678 ?").join(" "),
            "show gpon onu <x>"
        );
    }

    #[test]
    fn a_shell_filter_is_named_in_the_vendors_own_terms() {
        let h = |v, c| hint("no-session", v, c);
        let ios = h(Vendor::CiscoIosXe, "show ip route 10.0.0.1 | head -8");
        assert!(ios.contains("reenvie sem eles"), "{ios}");
        let nx = h(Vendor::CiscoNxos, "show ip route | head -40");
        assert!(nx.contains("sintaxe própria"), "{nx}");
        let ros = h(Vendor::MikrotikRouterOs, "/ip address print | grep ether1");
        assert!(ros.contains("where"), "{ros}");
        assert_eq!(h(Vendor::Linux, "foo | head"), "");
        assert_eq!(h(Vendor::CiscoIosXe, "show ip rout | include head"), "");
    }
}
