//! `zerith session scrub`: masks, in the stored history, the passwords a
//! person typed in a prompt before the vault kept them (or that went to a
//! device), and any vault item named with `--secret`. Prints counts only:
//! the values themselves are never shown.

use zerith_core::{secrets, Paths};
use zerith_sessions::Store;

use super::Res;

#[derive(Debug, Default, PartialEq)]
pub struct ScrubArgs {
    /// A session id, title or unique prefix; `None` with `all`.
    pub session: Option<String>,
    pub all: bool,
    /// Vault entries whose values are masked too.
    pub secrets: Vec<String>,
    pub dry_run: bool,
}

/// `session scrub <sessão>|--all [--secret <nome>]... [--dry-run]`
pub fn parse_scrub(args: &[String]) -> Result<ScrubArgs, String> {
    let mut out = ScrubArgs::default();
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--all" => out.all = true,
            "--dry-run" | "-n" => out.dry_run = true,
            "--secret" => {
                let v = args
                    .get(i + 1)
                    .ok_or("--secret precisa do nome de um item do cofre")?;
                out.secrets.push(v.clone());
                i += 1;
            }
            a if a.starts_with('-') => return Err(format!("argumento desconhecido: {a}")),
            a => {
                if out.session.is_some() {
                    return Err("informe uma só sessão (ou --all)".into());
                }
                out.session = Some(a.to_string());
            }
        }
        i += 1;
    }
    if out.all == out.session.is_some() {
        return Err(
            "uso: zerith session scrub <sessão>|--all [--secret <nome>]... [--dry-run]".into(),
        );
    }
    Ok(out)
}

/// The values to mask: passwords written in the person's own messages
/// ("a senha do root é ...", `PASS=...`) plus the named vault items.
fn values_to_mask(
    store: &Store,
    session: Option<&str>,
    named: &[String],
) -> Result<Vec<String>, String> {
    let mut values: Vec<String> = Vec::new();
    for text in store.user_texts(session).map_err(|e| e.to_string())? {
        for v in zerith_security::learn_secret_values(&text) {
            if !values.contains(&v) {
                values.push(v);
            }
        }
    }
    for name in named {
        let v = secrets::get_secret(name).map_err(|e| format!("cofre: {name}: {e}"))?;
        let v = v.trim().to_string();
        if !v.is_empty() && !values.contains(&v) {
            values.push(v);
        }
    }
    // The marker itself is never a value to look for.
    values.retain(|v| v != "[redacted]");
    Ok(values)
}

pub fn scrub_cmd(paths: &Paths, args: &[String]) -> Res {
    let a = parse_scrub(args)?;
    let store = Store::open(paths.db())?;
    let session = match &a.session {
        Some(key) => Some(store.resolve_session(key)?.id),
        None => None,
    };
    let values = values_to_mask(&store, session.as_deref(), &a.secrets)?;
    let scope = match &session {
        Some(id) => format!("sessão {id}"),
        None => "todas as sessões".to_string(),
    };
    if values.is_empty() {
        println!("{scope}: nenhuma senha digitada encontrada; nada a mascarar");
        return Ok(());
    }
    let mask = |t: &str| -> Option<String> {
        match zerith_security::mask_values(t, &values) {
            std::borrow::Cow::Owned(s) => Some(s),
            std::borrow::Cow::Borrowed(_) => None,
        }
    };
    let n = store.rewrite_text(session.as_deref(), !a.dry_run, &mask)?;
    let verb = if a.dry_run {
        "a mascarar"
    } else {
        "mascarado(s)"
    };
    println!(
        "{scope}: {} valor(es) {verb} em {} mensagem(ns) e {} evento(s)",
        values.len(),
        n.messages,
        n.events
    );
    if a.dry_run {
        // Per value, without the value: a "password" found in hundreds of
        // messages is ordinary text the detector took for one, and masking
        // it would damage the history.
        for (i, v) in values.iter().enumerate() {
            let one = [v.clone()];
            let m = |t: &str| match zerith_security::mask_values(t, &one) {
                std::borrow::Cow::Owned(s) => Some(s),
                std::borrow::Cow::Borrowed(_) => None,
            };
            let c = store.rewrite_text(session.as_deref(), false, &m)?;
            println!(
                "  valor {}: {} caractere(s), {} mensagem(ns), {} evento(s)",
                i + 1,
                v.chars().count(),
                c.messages,
                c.events
            );
        }
        println!("nada alterado (rode sem --dry-run para aplicar)");
    } else if n.messages + n.events > 0 {
        // Proof that nothing is left: a second pass finds nothing.
        let left = store.rewrite_text(session.as_deref(), false, &mask)?;
        println!(
            "conferido: {} mensagem(ns) e {} evento(s) ainda com o valor",
            left.messages, left.events
        );
        println!("a senha esteve em texto claro: troque-a no equipamento e guarde a nova no cofre");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn scrub_takes_one_session_or_all() {
        let a = parse_scrub(&argv("session scrub abc123 --dry-run")).unwrap();
        assert_eq!(a.session.as_deref(), Some("abc123"));
        assert!(a.dry_run && !a.all);
        let a = parse_scrub(&argv("session scrub --all --secret pve-root --secret olt")).unwrap();
        assert!(a.all && a.session.is_none());
        assert_eq!(a.secrets, vec!["pve-root", "olt"]);
        assert!(parse_scrub(&argv("session scrub")).is_err());
        assert!(parse_scrub(&argv("session scrub abc --all")).is_err());
        assert!(parse_scrub(&argv("session scrub a b")).is_err());
        assert!(parse_scrub(&argv("session scrub --all --secret")).is_err());
    }

    #[test]
    fn a_typed_password_leaves_every_stored_field() {
        use zerith_sessions::{NewMessage, Role, SessionSource};
        let store = Store::open_in_memory().unwrap();
        let s = store.create_session("pve", SessionSource::Native).unwrap();
        let other = store
            .create_session("outra", SessionSource::Native)
            .unwrap();
        let pw = "Pr0x#Root9";
        let user = NewMessage::new(Role::User, format!("a senha do root é {pw}, entre no pve"));
        store.append(&s.id, &user).unwrap();
        let mut tool = NewMessage::new(Role::Assistant, "rodando");
        tool.tool_calls = Some(
            serde_json::json!([{"arguments": {"command": format!("sshpass -p '{pw}' ssh root@pve")}}]),
        );
        store.append(&s.id, &tool).unwrap();
        store
            .append(&other.id, &NewMessage::new(Role::User, format!("eco {pw}")))
            .unwrap();

        let values = values_to_mask(&store, Some(&s.id), &[]).unwrap();
        assert_eq!(values, vec![pw.to_string()]);
        let mask = |t: &str| match zerith_security::mask_values(t, &values) {
            std::borrow::Cow::Owned(s) => Some(s),
            std::borrow::Cow::Borrowed(_) => None,
        };
        let dry = store.rewrite_text(Some(&s.id), false, &mask).unwrap();
        assert_eq!(dry.messages, 2);
        assert!(
            store.user_texts(Some(&s.id)).unwrap()[0].contains(pw),
            "dry run changes nothing"
        );

        store.rewrite_text(Some(&s.id), true, &mask).unwrap();
        for m in store.messages(&s.id, 100, 0).unwrap() {
            assert!(!m.content.contains(pw), "{}", m.content);
            let calls = m.tool_calls.map(|c| c.to_string()).unwrap_or_default();
            assert!(!calls.contains(pw), "{calls}");
        }
        assert_eq!(
            store
                .rewrite_text(Some(&s.id), false, &mask)
                .unwrap()
                .messages,
            0
        );
        // Another session is out of scope.
        assert!(store.user_texts(Some(&other.id)).unwrap()[0].contains(pw));
    }
}
