//! Which language a text is written in, as far as the reply language goes:
//! Portuguese or English, from their most common short words.
//!
//! The system prompt already asks for the person's language in the short
//! lines between tool calls, and long tool runs still drifted: in one network
//! chat every line between tools was English for an hour ("The cause is in
//! the log…"), and another had "The teste pega o plano antigo". English tool
//! output and notes pull the model along; a note right after the drift pulls
//! it back.

/// Words that only one of the two languages uses this often. Words both use
/// ("a", "do", "no", "as", "se") are left out.
const PT: &[&str] = &[
    "o", "os", "de", "da", "das", "dos", "que", "não", "é", "para", "com", "um", "uma", "na", "em",
    "por", "mais", "agora", "já", "está", "isso", "esse", "essa", "eu", "ele", "vou", "ou", "mas",
    "também", "sem", "ao", "pelo", "pela", "foi", "são", "ficou", "antes", "depois", "confiro",
    "leio", "rodo", "vejo", "e", "veja", "diga", "rode", "coloque", "resolva", "abra", "faça",
    "quero", "porque", "quando", "onde", "como",
];
const EN: &[&str] = &[
    "the", "is", "are", "and", "of", "to", "i'll", "i'm", "it's", "this", "that", "now", "with",
    "for", "it", "was", "will", "before", "then", "so", "i", "my", "what", "which", "there",
    "checking", "let's", "here", "doesn't", "can't", "isn't", "into", "from", "after",
];

/// `Some(true)`: Portuguese; `Some(false)`: English; `None`: too short or
/// mixed to tell.
pub(crate) fn is_portuguese(text: &str) -> Option<bool> {
    let (mut pt, mut en) = (0usize, 0usize);
    // Code, paths and quoted output say nothing about the prose around them.
    let prose = strip_code(text);
    for word in prose
        .split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .filter(|w| !w.is_empty())
    {
        let w = word.to_lowercase();
        if PT.contains(&w.as_str())
            || w.contains(['ã', 'õ', 'ç', 'ê', 'ô', 'â', 'á', 'é', 'í', 'ó', 'ú'])
        {
            pt += 1;
        } else if EN.contains(&w.as_str()) {
            en += 1;
        }
    }
    if pt + en < 3 {
        return None;
    }
    if pt >= 2 * en.max(1) {
        Some(true)
    } else if en >= 2 * pt.max(1) {
        Some(false)
    } else {
        None
    }
}

fn strip_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut fenced = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        let mut inline = false;
        for c in line.chars() {
            if c == '`' {
                inline = !inline;
            } else if !inline {
                out.push(c);
            }
        }
        out.push('\n');
    }
    out
}

/// The note for a step whose visible text left the person's language, if it
/// did: the person writes Portuguese and the step's words are English.
pub(crate) fn drift_note<'a>(
    step_text: &str,
    person: impl IntoIterator<Item = &'a str>,
) -> Option<String> {
    if is_portuguese(step_text)? {
        return None;
    }
    // The newest message of the person that says which language it is ("sim"
    // or "continue" do not).
    let writes_pt = person.into_iter().find_map(is_portuguese)?;
    writes_pt.then(|| {
        "[Idioma] A sua última mensagem saiu em inglês, mas o usuário escreve em português. Escreva em português (pt-BR) a partir de agora, também as frases curtas entre ferramentas; inglês em saídas de ferramentas e notas não muda isso."
            .to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_the_two_languages_apart() {
        assert_eq!(
            is_portuguese("The cause is in the log: systemd discarded the job to break it."),
            Some(false)
        );
        assert_eq!(
            is_portuguese(
                "Achei a causa da demora e corrigi no código. A correção ainda não está na VM."
            ),
            Some(true)
        );
        assert_eq!(is_portuguese("sim"), None);
        assert_eq!(is_portuguese("continue"), None);
        // Commands and paths in backticks do not count.
        assert_eq!(
            is_portuguese("Rodo `go test ./... and the build for it` agora e confiro."),
            Some(true)
        );
    }

    #[test]
    fn an_english_line_in_a_portuguese_chat_gets_the_note() {
        let person =
            ["cliquei em globenet demorou muito para carregar o mapa, como melhoramos isso"];
        let note = drift_note(
            "The local server and Vite are shut down (nothing listening on 18443/5173). Waiting for the app build.",
            person,
        );
        assert!(note.is_some_and(|n| n.contains("português")));
        assert!(drift_note(
            "O servidor local e o Vite foram encerrados; espero o build.",
            person
        )
        .is_none());
        // An English chat stays English.
        assert!(drift_note(
            "The build is ready and the tests pass now.",
            ["please fix the build and run the tests"]
        )
        .is_none());
        // A short reply ("sim") says nothing: the message before it decides.
        assert!(drift_note(
            "Now I'm checking the log for the error.",
            ["sim", "veja o log do servidor e me diga o erro"]
        )
        .is_some());
    }
}
