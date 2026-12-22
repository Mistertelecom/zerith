//! `investigate`: the case board of a network problem. The tool checks the
//! shape and forwards to `Services::investigate`; the runtime keeps the board
//! and runs one read-only child per hypothesis, in parallel. Offered only in
//! the network mode (see `zerith_runtime::network_mode`).

use serde_json::{json, Value};

use crate::fntool::make;
use crate::{Permission, Result, Tool, ToolError};

/// Hypotheses one call may test.
pub const MAX_PER_CALL: usize = 4;

/// Argument checks; `Ok` means the call is well-formed.
pub fn check(args: &Value) -> Result<()> {
    let bad = |m: String| Err(ToolError::BadArguments(m));
    let list = args["hypotheses"].as_array().map_or(&[][..], Vec::as_slice);
    if list.len() > MAX_PER_CALL {
        return bad(format!(
            "no máximo {MAX_PER_CALL} hipóteses por chamada: comece pelas que mais dividem o problema"
        ));
    }
    for (i, h) in list.iter().enumerate() {
        for key in ["claim", "check"] {
            if h[key].as_str().is_none_or(|s| s.trim().is_empty()) {
                return bad(format!("hypotheses[{i}].{key} é obrigatório"));
            }
        }
    }
    let judged = args["judge"].as_array().is_some_and(|a| !a.is_empty());
    let verdict = args["verdict"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty());
    if list.is_empty() && !judged && !verdict {
        return bad("informe hypotheses para testar, judge para corrigir um estado ou verdict para encerrar o caso".into());
    }
    Ok(())
}

pub(crate) fn all() -> Vec<Box<dyn Tool>> {
    vec![make(
        "investigate",
        "Quadro do caso de um problema de rede cuja causa ainda não é conhecida. Cada hipótese é testada ao mesmo tempo por um executor que só lê os equipamentos; você recebe o quadro com o estado e a prova de cada uma, e ele não se perde quando a conversa é resumida. Use com 2 ou mais causas plausíveis; para uma consulta direta, consulte você mesmo. Não repita hipótese já respondida no quadro. Quando a causa estiver provada, chame com `verdict`.",
        json!({"type": "object", "properties": {
            "symptom": {"type": "string", "description": "o problema observado, com cliente, equipamento e horário (na primeira chamada do caso)"},
            "hypotheses": {"type": "array", "maxItems": MAX_PER_CALL, "items": {"type": "object", "properties": {
                "claim": {"type": "string", "description": "a causa possível, em uma frase"},
                "check": {"type": "string", "description": "o que consultar e em qual equipamento (nome do inventário), e qual resultado confirma ou descarta. Inclua serial, login, porta ou IP: o executor não vê esta conversa"}
            }, "required": ["claim", "check"]}},
            "judge": {"type": "array", "description": "corrige o estado de hipóteses do quadro quando a prova diz outra coisa", "items": {"type": "object", "properties": {
                "id": {"type": "integer"},
                "state": {"type": "string", "enum": ["confirmada", "descartada", "inconclusiva"]},
                "why": {"type": "string"}
            }, "required": ["id", "state", "why"]}},
            "verdict": {"type": "string", "description": "a causa provada e o que fazer: encerra o caso"}
        }}),
        "o quadro do caso",
        Permission::Read,
        900,
        false,
        |a, _, exec| {
            check(a)?;
            let (session, svc) = exec.host.bound()?;
            svc.investigate(&session, a, exec.cancel, exec.deadline, exec.host.sink())
                .map_err(ToolError::Failed)
        },
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_must_test_judge_or_close() {
        assert!(check(&json!({})).is_err());
        assert!(check(&json!({"symptom": "caiu"})).is_err());
        assert!(check(&json!({"hypotheses": [{"claim": "fibra"}]})).is_err());
        let h = json!({"claim": "fibra", "check": "sinal da ONT"});
        assert!(check(&json!({"hypotheses": [h]})).is_ok());
        assert!(check(&json!({"hypotheses": [h, h, h, h, h]})).is_err());
        assert!(check(&json!({"verdict": "fibra rompida"})).is_ok());
    }
}
