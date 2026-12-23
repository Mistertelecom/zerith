//! A turn that stops to ask or offer what it was already asked to do.
//!
//! Told "fix the access to the APs", a model read for ten minutes and ended on
//! "I can test HTTP/SSH, which ones do you mean?". Of 177 requests with three
//! or more steps, 71 ended on a question or an offer, with the person's rules
//! saying to do and show. In a mode where nothing is asked, such an answer
//! goes back to the model once: it does what belongs to the request, or
//! answers [`KEEP`] when the question is really for the person. The person
//! never sees that word, and their answer stays as it was.

/// The whole reply of a model that stands by its question.
const KEEP: &str = "MANTER";

/// What sends the model back. Shown once per turn.
pub(crate) const NOTE: &str = "[Concluir] A resposta acima termina perguntando ou oferecendo, e neste modo você tem autonomia para fazer. Releia o pedido e decida:\n\
- Faz parte do que foi pedido, ou é uma leitura ou teste que falta para responder, e dá para fazer com as suas ferramentas: faça agora, confira e entregue o resultado. Se há mais de uma interpretação, descubra lendo; se ainda restar, siga a mais provável e diga qual assumiu.\n\
- Depende mesmo da pessoa: pode derrubar a gerência ou a redundância, apaga sem volta, precisa de alguém no local ou de um dado que só ela tem, ela pediu só análise ou proposta, ou uma regra dela manda perguntar. Ou é um extra que ela não pediu. Não faça: responda apenas MANTER, e a resposta acima fica como está.\n\
Este aviso não aprova nada que você precisaria perguntar. Se fizer algo, sua próxima resposta substitui a anterior: escreva o relatório completo.\n\
[aviso automático do Zerith, não escrito pelo usuário]";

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

/// Whether the reply is [`KEEP`] and nothing else.
pub(crate) fn keeps(text: &str) -> bool {
    bare(text).eq_ignore_ascii_case(KEEP)
}

/// Whether a reply still being streamed may turn out to be [`KEEP`]: it is
/// held back until it is known.
pub(crate) fn may_keep(so_far: &str) -> bool {
    let t = bare(so_far);
    t.len() <= KEEP.len() && KEEP.as_bytes()[..t.len()].eq_ignore_ascii_case(t.as_bytes())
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
        for t in ["Mantive a regra", "MANTER a regra 3", "Feito", "É"] {
            assert!(!keeps(t) && !may_keep(t), "{t}");
        }
    }
}
