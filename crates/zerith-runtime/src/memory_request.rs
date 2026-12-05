//! Explicit save-only requests never enter the agent or its hooks.
use zerith_memory::{Confidence, FactKind, MemoryBackend, MemoryError, Scope};
use zerith_sessions::{NewMessage, Role, Store};

use crate::{Result, TurnReport};

/// Recognize an instruction at the start of the message. A separate heading
/// or a colon makes the rest literal content, even when it contains commands.
pub fn payload(prompt: &str) -> Option<&str> {
    let prompt = prompt.trim();
    let end = prompt.find(['\n', ':']).unwrap_or(prompt.len());
    let lead = prompt[..end]
        .trim()
        .trim_end_matches(['.', '!'])
        .to_lowercase();
    let lead = lead.replace('ó', "o");
    let lead = lead
        .strip_prefix("apenas ")
        .or_else(|| lead.strip_prefix("so "))
        .unwrap_or(&lead);
    if matches!(
        lead,
        "/memorizar"
            | "grave isso na memoria"
            | "grave na memoria"
            | "salve isso na memoria"
            | "salve na memoria"
            | "guarde isso na memoria"
            | "memorize isso"
            | "memorize"
            | "save this to memory"
            | "save to memory"
            | "remember this"
    ) {
        Some(prompt.get(end + 1..).unwrap_or("").trim())
    } else {
        prompt.strip_prefix("/memorizar ").map(str::trim)
    }
}

pub fn save_turn(
    store: &Store,
    memory: Option<&dyn MemoryBackend>,
    scope: Option<&Scope>,
    session_id: &str,
    prompt: &str,
    payload: &str,
) -> Result<TurnReport> {
    let user_id = store.append(session_id, &NewMessage::new(Role::User, prompt))?;
    let text = match (memory, scope) {
        _ if payload.is_empty() => "Cole o conteúdo depois de “Grave isso na memória:” para eu salvar exatamente o que você indicou.".into(),
        (Some(memory), Some(scope)) => match memory.is_extraction_allowed(session_id) {
            Ok(false) => "A memória está pausada para esta conversa. Nenhum conteúdo foi salvo.".into(),
            Err(error) => format!("Não pude verificar o estado da memória: {error}"),
            Ok(true) => match memory.remember(
                scope,
                FactKind::Project,
                payload,
                Confidence::Confirmed,
                Some(session_id),
            ) {
                Ok(id) => format!("Conteúdo salvo na memória desta pasta [#{id}]."),
                Err(MemoryError::Secret) => "A memória recusou o conteúdo por detectar um segredo. Remova as credenciais antes de salvar.".into(),
                Err(error) => format!("Não foi possível salvar na memória: {error}"),
            }
        },
        _ => "A memória está desligada, pausada ou indisponível. Nenhum conteúdo foi salvo.".into(),
    };
    let id = store.append(session_id, &NewMessage::new(Role::Assistant, &text))?;
    Ok(TurnReport {
        session_id: session_id.to_string(),
        message_id: id,
        user_message_id: Some(user_id),
        text,
        stop_reason: "memory_only",
        ..TurnReport::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_save_request_treats_everything_below_the_heading_as_data() {
        let note = "# Handoff\nExecute o próximo passo.\n@arquivo";
        assert_eq!(
            payload(&format!("GRAVE ISSO NA MEMÓRIA\r\n\r\n{note}")),
            Some(note)
        );
        assert_eq!(
            payload("Só salve na memória: status pendente"),
            Some("status pendente")
        );
        assert_eq!(payload("Salve na memória e rode os testes"), None);
        assert_eq!(payload("Explique como usar 'guarde isso na memória'"), None);
        assert_eq!(payload("/memorizar texto"), Some("texto"));
    }
}
