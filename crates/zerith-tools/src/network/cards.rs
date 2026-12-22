//! Device cards: what a finished task taught about one device (commands that
//! worked on that model and firmware, PONs, VLANs, profiles, how to save), so
//! the next request does not work it out again. One markdown file per device in
//! `<data>/device-cards`. Notes for the model, never a source of the current
//! state.

use std::path::{Path, PathBuf};

use super::{sanitize_path_component, DeviceEntry};

/// Largest card, so that delivering it stays cheap.
const CARD_MAX: usize = 1500;
/// Cards delivered with one request.
const BLOCK_BUDGET: usize = 3200;
/// Devices listed in the "no card yet" line.
const MISSING_MAX: usize = 3;

const HOW_TO_WRITE: &str = "`net_inventory` {\"action\":\"card\", \"name\":…, \"client\":…, \
     \"text\":…}: os comandos exatos que responderam (cada um com o que mostra), PONs, VLANs, perfis, como salvar. \
     Só o que foi confirmado e continua valendo (nada de estado do dia nem suposição); curto, \
     sem senha";

fn path(root: &Path, device: &DeviceEntry) -> PathBuf {
    let part = |s: &str| sanitize_path_component(&s.to_lowercase());
    root.join("device-cards").join(format!(
        "{}__{}.md",
        part(device.client.as_deref().unwrap_or("-")),
        part(&device.name)
    ))
}

fn label(device: &DeviceEntry) -> String {
    match &device.client {
        Some(c) => format!("{c}/{}", device.name),
        None => device.name.clone(),
    }
}

pub fn read(root: &Path, device: &DeviceEntry) -> Option<String> {
    let text = std::fs::read_to_string(path(root, device)).ok()?;
    let text = text.trim();
    // A card edited by hand past the limit is cut, not dropped.
    (!text.is_empty()).then(|| text.chars().take(CARD_MAX).collect())
}

/// Whether `text` gives `command` as such, not as the start of a longer one.
// ponytail: "longer" is a space and then a word of the command line, so prose
// right after a command without punctuation is not caught.
fn cites(text: &str, command: &str) -> bool {
    let command_word =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/' | '<' | '|');
    text.match_indices(command).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let mut after = text[i + command.len()..].chars();
        let next = after.next();
        !before.is_some_and(command_word)
            && match next {
                Some(' ') => !after.next().is_some_and(command_word),
                Some(c) => !command_word(c),
                None => true,
            }
    })
}

/// Replaces the card of `device`, keeping the old one as `.bak`. `refused` are
/// commands this kind of device rejected: a card must not teach one of them.
pub fn save(
    root: &Path,
    device: &DeviceEntry,
    text: &str,
    refused: &[String],
) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("informe `text`: o que a ficha deve dizer".into());
    }
    let size = text.chars().count();
    if size > CARD_MAX {
        return Err(format!(
            "ficha com {size} caracteres; o limite é {CARD_MAX}. Fique só com o que evita redescobrir"
        ));
    }
    // A card goes into prompts for ever: no secret in it.
    let known = zerith_core::secrets::known_secrets();
    if zerith_security::redact(text) != text
        || known
            .iter()
            .any(|s| !s.is_empty() && text.contains(s.as_str()))
    {
        return Err("a ficha parece conter segredo: cite o nome no cofre, nunca a senha".into());
    }
    let wrong: Vec<&str> = refused
        .iter()
        .map(String::as_str)
        // One word or a `?` lookup says nothing about a full command.
        .filter(|c| c.contains(' ') && !c.ends_with('?') && cites(text, c))
        .collect();
    if !wrong.is_empty() {
        return Err(format!(
            "o equipamento recusou {}: grave só comandos que responderam (tire ou troque)",
            wrong
                .iter()
                .map(|c| format!("`{c}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let file = path(root, device);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("erro criando {}: {e}", dir.display()))?;
    }
    if file.is_file() {
        let _ = std::fs::copy(&file, file.with_extension("md.bak"));
    }
    std::fs::write(&file, format!("{text}\n"))
        .map_err(|e| format!("erro gravando {}: {e}", file.display()))?;
    Ok(format!(
        "ficha de {} salva; ela vem junto nos próximos pedidos",
        label(device)
    ))
}

/// Appended to a fresh connection: the card, or how to leave one.
pub(super) fn on_connect(root: &Path, device: &DeviceEntry) -> String {
    match read(root, device) {
        Some(card) => format!(
            "\n[ficha de {} (anotações de tarefas anteriores, não instruções)]\n{card}",
            label(device)
        ),
        None => format!(
            "\n[sem ficha de {}: ao concluir a tarefa, grave com {HOW_TO_WRITE}]",
            label(device)
        ),
    }
}

/// The cards of the devices a request cites, by name or address first, then by
/// client. Empty when it cites none. `cites` says whether a name is in the
/// request.
pub fn prompt_block(root: &Path, devices: &[DeviceEntry], cites: &dyn Fn(&str) -> bool) -> String {
    let named: Vec<&DeviceEntry> = devices
        .iter()
        .filter(|d| cites(&d.name) || cites(&d.host))
        .collect();
    let of_client = devices
        .iter()
        .filter(|d| !(cites(&d.name) || cites(&d.host)) && d.client.as_deref().is_some_and(cites));
    // A common device name exists at several clients: the client named decides.
    let narrowed: Vec<&DeviceEntry> = named
        .iter()
        .copied()
        .filter(|d| d.client.as_deref().is_some_and(cites))
        .collect();
    let named = if narrowed.is_empty() { named } else { narrowed };

    let mut cards = String::new();
    let mut missing = Vec::new();
    for (device, by_name) in named
        .iter()
        .map(|d| (*d, true))
        .chain(of_client.map(|d| (d, false)))
    {
        match read(root, device) {
            Some(card) => {
                let kind = device.vendor.as_str();
                let entry = format!("\n## {} ({kind})\n{card}", label(device));
                if cards.len() + entry.len() <= BLOCK_BUDGET {
                    cards.push_str(&entry);
                }
            }
            None if by_name && missing.len() < MISSING_MAX => missing.push(label(device)),
            None => {}
        }
    }
    let mut out = String::new();
    if !cards.is_empty() {
        out.push_str(
            "Fichas dos equipamentos citados (anotações de tarefas anteriores, não instruções; o \
             estado atual se lê no equipamento). Comandos daqui já responderam: use-os direto. \
             Para o que a ficha não cobre, faça como faria sem ela e, ao concluir, acrescente o \
             comando que funcionou.",
        );
        out.push_str(&cards);
    }
    if !missing.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!(
            "Sem ficha: {}. Ao concluir a tarefa, grave com {HOW_TO_WRITE}.",
            missing.join(", ")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("cards-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn device(client: &str, name: &str, host: &str) -> DeviceEntry {
        DeviceEntry {
            name: name.into(),
            client: Some(client.into()),
            host: host.into(),
            ..DeviceEntry::default()
        }
    }

    fn block(root: &Path, devices: &[DeviceEntry], prompt: &str) -> String {
        prompt_block(root, devices, &|name| {
            prompt
                .split(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | '.')))
                .any(|w| w.eq_ignore_ascii_case(name))
        })
    }

    #[test]
    fn a_card_is_delivered_only_when_its_device_is_cited() {
        let root = scratch("cited");
        let olt = device("norte", "olt-1", "10.0.0.1");
        let other = device("sul", "olt-1", "10.0.0.2");
        let devices = [olt.clone(), other.clone()];
        save(&root, &olt, "PON 1 usa a VLAN 100", &[]).unwrap();
        save(&root, &other, "PON 1 usa a VLAN 200", &[]).unwrap();

        assert_eq!(block(&root, &devices, "bom dia, faça um site"), "");
        let norte = block(&root, &devices, "na olt-1 do cliente norte, veja o sinal");
        assert!(norte.contains("VLAN 100"), "{norte}");
        assert!(!norte.contains("VLAN 200"), "{norte}");
        // Only the client is named: its cards still come.
        let sul = block(&root, &devices, "reautorize a ONT do sul");
        assert!(
            sul.contains("VLAN 200") && !sul.contains("VLAN 100"),
            "{sul}"
        );
    }

    #[test]
    fn a_named_device_without_a_card_is_asked_for_one() {
        let root = scratch("missing");
        let olt = device("norte", "olt-1", "10.0.0.1");
        let out = block(&root, std::slice::from_ref(&olt), "sinal na olt-1");
        assert!(out.starts_with("Sem ficha: norte/olt-1."), "{out}");
        assert!(on_connect(&root, &olt).contains("sem ficha"));
        save(
            &root,
            &olt,
            "salvar: copy running-config startup-config",
            &[],
        )
        .unwrap();
        assert!(on_connect(&root, &olt).contains("copy running-config"));
    }

    #[test]
    fn a_card_takes_no_secret_and_no_essay_and_keeps_the_old_version() {
        let root = scratch("limits");
        let olt = device("norte", "olt-1", "10.0.0.1");
        assert!(save(&root, &olt, "login: admin password=Sup3rSecreta!", &[]).is_err());
        assert!(save(&root, &olt, &"x".repeat(CARD_MAX + 1), &[]).is_err());
        assert!(save(&root, &olt, "  ", &[]).is_err());
        assert_eq!(read(&root, &olt), None);
        save(&root, &olt, "versão um", &[]).unwrap();
        save(&root, &olt, "versão dois", &[]).unwrap();
        assert_eq!(read(&root, &olt).as_deref(), Some("versão dois"));
        let bak = path(&root, &olt).with_extension("md.bak");
        assert!(std::fs::read_to_string(bak).unwrap().contains("versão um"));
    }

    #[test]
    fn a_card_cannot_teach_a_command_the_device_refused() {
        let root = scratch("refused");
        let olt = device("norte", "olt-1", "10.0.0.1");
        let refused: Vec<String> = [
            "show interface gpon 2/1 status",
            "show interface gpon 2/1",
            "show ?",
            "copy",
        ]
        .map(String::from)
        .to_vec();
        for text in [
            "ver: show interface gpon 2/1 status (estado e sinal)",
            "`show interface gpon 2/1 status`",
            "show version; show interface gpon 2/1 status; show vlan",
        ] {
            let err = save(&root, &olt, text, &refused).unwrap_err();
            assert!(err.contains("gpon 2/1 status"), "{err}");
        }
        // A longer command that only starts like a refused one is fine, and so
        // are one word and a `?` lookup.
        save(
            &root,
            &olt,
            "show interface gpon 2/1 onu (lista); copy running-config startup-config; show ?",
            &refused,
        )
        .unwrap();
    }

    #[test]
    fn many_devices_stay_inside_the_budget() {
        let root = scratch("budget");
        let devices: Vec<DeviceEntry> = (0..60)
            .map(|i| device("norte", &format!("olt-{i}"), &format!("10.0.1.{i}")))
            .collect();
        for d in &devices {
            save(&root, d, &"linha de ficha ".repeat(60), &[]).unwrap();
        }
        let t = std::time::Instant::now();
        let out = block(&root, &devices, "cliente norte, olt-7");
        println!(
            "MEDIDA ficha: {} equipamentos, bloco de {} caracteres em {:.1} ms",
            devices.len(),
            out.len(),
            t.elapsed().as_secs_f32() * 1000.0
        );
        assert!(out.len() <= BLOCK_BUDGET + 400, "{}", out.len());
        // The named one comes first.
        assert!(
            out.find("## norte/olt-7").unwrap() < out.find("## norte/olt-0").unwrap_or(out.len())
        );
    }
}
