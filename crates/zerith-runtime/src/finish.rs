//! A turn that stops to ask or offer what it was already asked to do.
//!
//! Told "fix the access to the APs", a model read for ten minutes and ended on
//! "I can test HTTP/SSH, which ones do you mean?". Of 177 requests with three
//! or more steps, 71 ended on a question or an offer, with the person's rules
//! saying to do and show. In a mode where nothing is asked, such an answer
//! goes back to the model once: it does what belongs to the request, or
//! answers [`KEEP`] when the question is really for the person. The person
//! never sees that word, and their answer stays as it was.
//!
//! The checklist is the other sign: of 38 turns that kept one, 26 ended with
//! steps still open, most without a question the text check could see. Those
//! go back too ([`plan_note`]), with the open steps by name.

/// The whole reply of a model that stands by its question.
const KEEP: &str = "MANTER";
/// The whole reply of a model whose open steps were done, only not ticked.
const DONE: &str = "PRONTO";

/// Times a turn goes back over open steps, each one only after new work.
pub(crate) const PLAN_PUSHES: u8 = 3;

/// What sends the model back. Shown once per turn.
pub(crate) const NOTE: &str = "[Concluir] A resposta acima termina perguntando ou oferecendo, e neste modo você tem autonomia para fazer. Releia o pedido e decida:\n\
- Faz parte do que foi pedido, ou é uma leitura ou teste que falta para responder, e dá para fazer com as suas ferramentas: faça agora, confira e entregue o resultado. Se há mais de uma interpretação, descubra lendo; se ainda restar, siga a mais provável e diga qual assumiu. Se você já sugeriu uma opção, adote a sugestão e diga que adotou.\n\
- Pediu para você contar antes (\"me fale primeiro o que vai fazer\"): a resposta acima já contou. Isso não é pedir para esperar, a menos que a pessoa tenha dito para aguardar o OK dela. Siga.\n\
- Depende mesmo da pessoa: pode derrubar a gerência ou a redundância, apaga sem volta, precisa de alguém no local ou de um dado que só ela tem, ela pediu só análise ou proposta, ou uma regra dela manda perguntar. Ou é um extra que ela não pediu. Não faça: responda apenas MANTER, e a resposta acima fica como está.\n\
Este aviso não aprova nada que você precisaria perguntar. Se fizer algo, sua próxima resposta substitui a anterior: escreva o relatório completo.\n\
[aviso automático do Zerith, não escrito pelo usuário]";

/// [`NOTE`] for a turn that stops with steps of its checklist open.
pub(crate) fn plan_note(open: &[String]) -> String {
    let steps: Vec<String> = open.iter().map(|t| format!("- {t}")).collect();
    format!(
        "[Concluir] A resposta acima encerraria o turno, mas a sua lista ainda tem etapas abertas:\n{}\n\n\
Releia o pedido e decida:\n\
- Dá para fazer com as suas ferramentas: continue agora, até a última etapa, sem pedir permissão de novo. Se perguntou uma preferência e já sugeriu uma opção, adote a sugestão e diga que adotou. Se a pessoa pediu para você contar antes (\"me fale primeiro o que vai fazer\"), a resposta acima já contou: isso não é pedir para esperar, a menos que ela tenha dito para aguardar o OK dela. Se só uma parte depende dela, faça o resto.\n\
- As etapas já estão feitas e só faltou marcar: responda apenas PRONTO, e a resposta acima fica como está.\n\
- Tudo o que falta depende mesmo da pessoa: pode derrubar a gerência ou a redundância, apaga sem volta, precisa de alguém no local ou de um dado que só ela tem, ela pediu só análise ou proposta, mandou parar, ou uma regra dela manda perguntar. Não faça: responda apenas MANTER, e a resposta acima fica como está.\n\
Este aviso não aprova nada que você precisaria perguntar. Se fizer algo, termine com o relatório completo.\n\
[aviso automático do Zerith, não escrito pelo usuário]",
        steps.join("\n")
    )
}

/// Whether the end of an answer offers to do something, or says it could.
pub(crate) fn offers(text: &str) -> bool {
    let trimmed = text.trim_end();
    let start = trimmed.char_indices().rev().nth(599).map_or(0, |(i, _)| i);
    let tail = trimmed[start..].to_lowercase();
    const OFFERS: &[&str] = &[
        "quer que eu",
        "quer que já",
        "se quiser",
        "quando quiser",
        "quando você quiser",
        "prefere que eu",
        "want me to",
        "if you want",
        "if you'd like",
        "shall i ",
        "should i ",
    ];
    OFFERS.iter().any(|o| tail.contains(o)) || says_it_could(&tail)
}

/// "posso testar", "posso já removê-lo": first person and a verb. "Não posso
/// afirmar" is a limit, not an offer.
fn says_it_could(lower: &str) -> bool {
    lower.match_indices("posso ").any(|(i, _)| {
        let before = lower[..i].trim_end();
        if before.ends_with("não") || before.ends_with("nao") || before.ends_with("só") {
            return false;
        }
        lower[i + "posso ".len()..]
            .split_whitespace()
            .find(|w| !matches!(*w, "já" | "também" | "agora"))
            .map(|w| w.trim_end_matches(|c: char| !c.is_alphanumeric()))
            .is_some_and(|w| {
                w.chars().count() > 2
                    && (w.ends_with('r') || w.ends_with("-lo") || w.ends_with("-la"))
            })
    })
}

fn bare(text: &str) -> &str {
    text.trim_matches(|c: char| !c.is_alphanumeric())
}

/// Whether the reply is [`KEEP`] or [`DONE`] and nothing else: the answer
/// before the note stands.
pub(crate) fn keeps(text: &str) -> bool {
    bare(text).eq_ignore_ascii_case(KEEP) || ticks(text)
}

/// Whether the reply says the open steps were already done ([`DONE`]).
pub(crate) fn ticks(text: &str) -> bool {
    bare(text).eq_ignore_ascii_case(DONE)
}

/// Whether a reply still being streamed may turn out to be [`KEEP`] or
/// [`DONE`]: it is held back until it is known.
pub(crate) fn may_keep(so_far: &str) -> bool {
    let t = bare(so_far);
    [KEEP, DONE]
        .iter()
        .any(|w| t.len() <= w.len() && w.as_bytes()[..t.len()].eq_ignore_ascii_case(t.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_offer_at_the_end_is_seen_and_a_report_is_not() {
        for t in [
            "Eles respondem ping; posso testar HTTP/SSH e ver se o bloqueio é só gerência.",
            "Se quiser, identifico qual conjunto de VLANs concentra os clientes que caíram.",
            "O IP temporário continua no switch; posso removê-lo agora que o mapeamento está feito.",
            "Nada foi alterado. Quer que eu já aplique o keepalive de 30 s?",
        ] {
            assert!(offers(t), "{t}");
        }
        for t in [
            "Feito: a porta 4 subiu a 1 Gbps e as 48 sessões continuam ativas.",
            "Sem acesso ao rádio não posso afirmar qual dos dois lados caiu.",
            "",
        ] {
            assert!(!offers(t), "{t}");
        }
        let early = format!(
            "Se quiser saber o motivo: MTU. {}",
            "Corrigido e conferido. ".repeat(40)
        );
        assert!(!offers(&early));
    }

    #[test]
    fn only_the_bare_word_keeps_the_answer() {
        for t in ["MANTER", " manter.", "**MANTER**\n"] {
            assert!(keeps(t) && may_keep(t), "{t}");
        }
        assert!(may_keep("") && may_keep("MAN") && !keeps("MAN"));
        assert!(keeps("Pronto.") && ticks("**PRONTO**") && may_keep("PRON"));
        assert!(!ticks("MANTER") && !keeps("Pronto: publiquei"));
        for t in ["Mantive a regra", "MANTER a regra 3", "Feito", "É"] {
            assert!(!keeps(t) && !may_keep(t), "{t}");
        }
    }
}
