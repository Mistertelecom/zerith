//! `agent` (subagents) and `agent_manage` (follow, steer, stop or collect them).
//!
//! The tool only parses and forwards to `Services::agent`; running a child
//! session is the runtime's job. Marked concurrency-safe: several `agent`
//! calls in one assistant message run in parallel, bounded by the runtime's
//! process-wide subagent limit. A child that may itself spawn gets the serial
//! variant (`all(false)`): its children run under its own permit, one at a time.

use serde_json::{json, Value};

use crate::fntool::{make, opt_str, str_arg};
use crate::host::AgentRequest;
use crate::{Exec, Permission, Result, Tool, ToolError};

pub(crate) fn all(parallel: bool) -> Vec<Box<dyn Tool>> {
    vec![
        make(
            "agent",
            "Delega uma tarefa a um subagente com contexto próprio; só o texto final dele volta. Roda em segundo plano: você segue com a sua parte e o resultado chega sozinho, como mensagem, no passo em que ele terminar (não fique perguntando). Quando delegar: tarefa autocontida que você já desenhou, trabalhos independentes em paralelo, busca ou leitura extensa que encheria seu contexto. Faça você: mudança pequena (poucas edições), o desenho da solução, o que bloqueia o seu próximo passo e trabalho visual (redesign, layout, cores), com print antes e depois. O prompt é tudo o que o subagente sabe (ele não vê esta conversa) e precisa trazer: 1) o objetivo; 2) os arquivos e áreas exatos; 3) as decisões já tomadas (contrato de API, nomes, formato, o que não mexer), que ele segue sem redesenhar; 4) o critério de aceite observável e o comando de verificação; 5) o que devolver. Uma tarefa de poucos minutos por subagente (um módulo, uma área): pedido grande vira vários ou etapas, e subagentes em paralelo não editam os mesmos arquivos. Os arquivos que você já leu e que o prompt cita pelo caminho vão inteiros para ele. Agentes built-in: general (padrão: todas as ferramentas, verifica antes de entregar), executor (execução operacional completa), explore (somente leitura), plan (somente leitura, devolve um plano), review (somente leitura, revisão independente com esforço high, achados com arquivo e linha) ou agentes dos plugins (engenheiro-infra, workflow-architect). O resumo começa por `Estado: concluído|parcial|bloqueado` e é auto-relato: confira o essencial antes de dar como feito; para efeitos externos (upload, escrita remota, publicação), exija um identificador verificável (URL, id, caminho absoluto) e confirme você mesmo.",
            json!({"type": "object", "properties": {
                "description": {"type": "string", "description": "3 a 5 palavras"},
                "prompt": {"type": "string", "description": "a tarefa completa e o formato esperado da resposta"},
                "agent": {"type": "string", "description": "executor, explore, plan, review, general, engenheiro-infra, workflow-architect ou outro agente definido (padrão: general)"},
                "model": {"type": "string"},
                "effort": {"type": "string", "enum": ["low", "medium", "high", "xhigh", "max"], "description": "só quando o usuário pedir um nível para este subagente; sem ele vale o do agente (review: high) ou o desta conversa"},
                "skills": {"type": "array", "items": {"type": "string"}, "description": "nomes de skills para já virem carregadas no contexto do subagente (quando a tarefa depende de um procedimento específico). Elas entram junto com as skills fixadas no agente, dentro do mesmo orçamento de prompt; não é preciso repetir o procedimento no prompt."},
                "isolation": {"type": "string", "enum": ["shared", "worktree"], "description": "shared (padrão): trabalha na pasta da conversa. worktree: cópia isolada do estado atual dela, com ou sem Git; as mudanças voltam sozinhas no fim e conflito é avisado. Use worktree quando dois ou mais subagentes vão editar ao mesmo tempo a mesma área; a primeira compilação nela é do zero."},
                "run_in_background": {"type": "boolean", "description": "padrão true: devolve um id na hora, você segue com a sua parte e o resultado chega sozinho quando ele terminar. false: espera aqui e devolve o texto final (vários agent false na mesma mensagem rodam em paralelo e voltam juntos), para quando o próximo passo depende do resultado"}
            }, "required": ["description", "prompt"]}),
            "o texto final do subagente",
            Permission::Read,
            // A child gets about an hour; its own watchdog stops it sooner
            // when it goes silent. 900 s cut working children mid-build.
            3700,
            parallel,
            |a, _, exec| {
                let req = AgentRequest {
                    description: str_arg(a, "description")?.to_string(),
                    prompt: str_arg(a, "prompt")?.to_string(),
                    agent: opt_str(a, "agent").map(str::to_string),
                    model: opt_str(a, "model").map(str::to_string),
                    effort: opt_str(a, "effort").map(str::to_string),
                    // In the background unless asked to wait, as Claude Code
                    // and opencode do: a foreground child held the parent
                    // idle (31 minutes over four delegations in one long chat).
                    background: a["run_in_background"].as_bool().unwrap_or(true),
                    isolation: opt_str(a, "isolation").map(str::to_string),
                    skills: a["skills"]
                        .as_array()
                        .map(|list| {
                            list.iter()
                                .filter_map(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                };
                let (session, svc) = exec.host.bound()?;
                svc.agent(&session, req, exec.cancel, exec.deadline, exec.host.sink())
                    .map_err(ToolError::Failed)
            },
        ),
        // Uma ferramenta com `action` no lugar de agent_result/list/send/stop,
        // que seguem aceitos como apelido (zerith_core::tool_alias). Falar com
        // filhos que rodam durante o turno: conceito do Codex multi-agent v2
        // (openai/codex, Apache-2.0).
        make(
            "agent_manage",
            "Acompanha subagentes desta conversa. O resultado de um subagente em segundo plano chega sozinho quando ele termina; não chame result para conferir se acabou. result: só quando não houver mais nada a fazer, espera até 4 min ele terminar e devolve o texto final; se ele ainda roda, devolve o andamento (passo, o que faz agora, arquivos alterados, falhas) para você conferir e corrigir o rumo com send. list: os que ainda rodam (id, descrição, passos, estado); com filhos em segundo plano rodando, espera até 30s por um terminar antes de responder. send: manda `message` a um em execução, que a lê no próximo passo (corrige o rumo sem pará-lo). stop: para ele e os filhos dele e devolve o que já produziu; o custo conta para esta conversa.",
            json!({"type": "object", "properties": {
                "action": {"type": "string", "enum": ["result", "list", "send", "stop"]},
                "id": {"type": "string", "description": "result/send/stop: id do subagente (sub-N)"},
                "message": {"type": "string", "description": "send: o texto"}
            }, "required": ["action"]}),
            "result: o texto final (ou o andamento, se ele ainda roda); list: uma linha por subagente; send: confirmação; stop: o que ele já tinha produzido",
            Permission::Read,
            // result waits for the child: same budget as a foreground `agent`.
            3700,
            true,
            manage,
        ),
    ]
}

fn manage(args: &Value, _: &crate::CallCtx<'_>, exec: &Exec<'_>) -> Result<String> {
    match args["action"].as_str().unwrap_or("") {
        "result" => result(args, exec),
        op @ ("list" | "send" | "stop") => control(op, args, exec),
        other => Err(ToolError::BadArguments(format!(
            "action precisa ser result, list, send ou stop, não {other:?}"
        ))),
    }
}

fn control(op: &str, args: &Value, exec: &Exec<'_>) -> Result<String> {
    let (session, svc) = exec.host.bound()?;
    svc.agent_control(&session, op, args, exec.cancel, exec.deadline)
        .map_err(ToolError::Failed)
}

fn result(args: &Value, exec: &Exec<'_>) -> Result<String> {
    let (session, svc) = exec.host.bound()?;
    svc.agent_result(&session, str_arg(args, "id")?, exec.cancel, exec.deadline)
        .map_err(ToolError::Failed)
}
