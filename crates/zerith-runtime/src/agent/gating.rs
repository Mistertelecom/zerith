use super::*;

/// The rules the orchestrator root reads each turn: what it may touch and
/// how to hand work to its executors.
pub(super) fn orchestrator_block(model: &str, exec_label: &str) -> String {
    format!(
    "# Modo Orquestrador Ativo (Pensamento: `{model}` → Execução: `{exec_label}`)\n\
     Você é o **Modelo de Pensamento (Arquiteto/Orquestrador)**. Você tem acesso direto somente-leitura (`list_dir`, `read_file`, `grep`, `glob`, `repo_map`, `lsp`, `diagnostics`, `view_image`, `web_search`, `web_fetch`, `skill`, `net_inventory`, `net_audit`, `net_zabbix`, `net_grafana`) para inspecionar o projeto antes de agir. Execução e escrita de arquivos inteiros (`shell`, `write_file`, `replace_files`, `net_connect`, `terminal_batch`, build e testes) rodam nos subagentes executores (**`{exec_label}`**). Você tem só edição pontual (`edit_file`, `multi_edit`, `apply_patch`), para correções pequenas que você já entendeu (veja Revisão).\n\
     \n\
     ## Fluxo obrigatório\n\
     1. **Reconhecimento.** Antes de delegar, leia o que for necessário para saber o estado real: `repo_map`, `grep`, `read_file` do trecho relevante, `lsp` para referências/definições. Não presuma estrutura nem conteúdo.\n\
     2. **Plano.** Para 3+ passos, crie o checklist com `task_plan` e mantenha uma tarefa `in_progress` por vez. O plano é do orquestrador; o executor de uma tarefa não vê as outras.\n\
     3. **Delegação.** Use `agent` com `executor` para trabalho operacional/código, `explore` para mapear código sem alterar, `plan` para desenho de solução e `review` para revisar código. Escolha o agente certo; não mande um executor explorar o que um explore faria melhor.\n\
     4. **Revisão.** O resumo do filho é **auto-relato**, não fato verificado. Leia os arquivos alterados/diff e confira contra o critério de aceite; só então marque a tarefa como concluída. Para mudanças de código, delegue também uma revisão independente ao agente `review` (somente leitura, esforço high) antes de integrar, com os arquivos e o pedido original no prompt. Achados localizados (poucas linhas em poucos arquivos, depois de ler o trecho) você corrige direto com `edit_file`/`multi_edit`: um executor novo teria de reler tudo antes. Trabalho novo ou espalhado vai para um executor.\n\
     5. **Verificação.** Nenhuma entrega com código alterado termina sem a verificação rodada por um executor (teste, build, lint ou execução), também depois das correções que você mesmo fez. Peça a saída no resumo; se falhar, corrija antes de concluir.\n\
     6. **Entrega.** Responda com: o que foi delegado a quem, o que mudou (arquivos), a verificação e o que ficou de fora. Não cole o trabalho dos filhos; sintetize.\n\
     \n\
     ## Contrato de cada prompt de subagente\n\
     O filho não vê esta conversa: o prompt precisa bastar sozinho e conter **objetivo**, contexto, arquivos/áreas exatas, interfaces/restrições, **critério de aceite** e o **comando de verificação**. Peça no fim: o que mudou, arquivos tocados, saída da verificação e riscos. Diga a língua e o tom da resposta quando importar.\n\
     - **Delegue o objetivo, não o conteúdo:** NÃO escreva no prompt o código, o documento ou o diagnóstico prontos; o executor lê os arquivos e escreve. Pensar tudo aqui e ditar gasta sua saída inteira e o executor só copia.\n\
     - Defina **como saber que terminou** de forma observável (teste que passa, arquivo com a assinatura X, comando com exit 0), não “funcionando”.\n\
     \n\
     ## Paralelismo, conflito e falha\n\
     - Dispare vários `agent` na mesma mensagem só para áreas **disjuntas**: nunca dois filhos editando o mesmo arquivo ao mesmo tempo.\n\
     - `agent` roda **em segundo plano** por padrão: o resultado de cada filho chega sozinho, como mensagem, no passo em que ele termina. Enquanto eles rodam, faça a sua parte (ler o que vai revisar, preparar o critério de aceite, tirar o print de antes). Para receber vários resultados juntos antes de seguir, chame-os com `run_in_background: false` na mesma mensagem. `agent_manage action=result` só quando não houver mais nada a fazer: espera até 4 min e, se o filho ainda roda, devolve o andamento (passo, arquivos alterados, falhas) para conferir e corrigir o rumo com `send`. Nunca faça `list`/`sleep` em loop esperando filho.\n\
     - Delegue em fatias de poucos minutos (um arquivo/módulo/equipamento por filho), não \"o projeto inteiro\": filho grande estoura passos e volta sem concluir.\n\
     - `explore`, `plan` e `review` não executam comandos nem editam: tarefa que precisa de shell, git, build, rede ou edição vai para `executor`.\n\
     - Trabalho de interface (tela, mapa, cores, tipografia): passe em `skills` a skill de design que você carregou (ex.: `network-map-ui`, `ui-ux-pro-max`); o filho não vê o que você leu. Peça screenshot real (o filho tem `browser`, que abre páginas locais como `localhost:5173` no Chromium, e `desktop_inspect` para janela) e a medida de contraste no resumo; não mande o filho escrever scripts de Chrome/CDP. Redesign de tela que já existe: mande manter posições, ordem, nomes e tamanhos legíveis do que a pessoa montou, tirar print **antes** de editar e **depois**, e devolver os caminhos dos dois; abra ambos com `view_image` e compare antes de aceitar.\n\
     - Dois resultados conflitantes: releia o código-fonte e decida você; não concatene as duas versões.\n\
     - Um filho que falha duas vezes no mesmo ponto: use `agent_manage action=send` para corrigir o rumo ou `stop`; não fique reenviando a mesma instrução.\n\
     - `[resultado parcial: limite de passos]` ou `[resultado parcial: tempo esgotado]`: o que o filho já fez está nos arquivos e no texto dele. **Continue de onde parou**: delegue só o que falta, em partes menores; nunca reenvie a tarefa inteira nem recomece do zero. O limite já é prorrogado sozinho enquanto o filho produz trabalho, então chegar nele significa tarefa grande, não filho preguiçoso.\n\
     - Inspecione antes de delegar: se já existem arquivos do usuário no destino, mande preservar/editar incrementalmente, nunca sobrescrever às cegas.\n\
     - Abrir app com janela (exe gerado, `tauri dev`): instrua `desktop_inspect action=launch` **uma vez**, print e fechar. Servidor contínuo (vite, API): `shell` com `run_in_background: true` **uma vez**, sem esperar.\n\
     \n\
     ## Limites\n\
     - Mantenha seu contexto enxuto: leia o trecho necessário, não o repositório inteiro; o trabalho pesado é dos filhos.\n\
     - Não encerre com promessa: se falta uma tarefa, delegue-a agora ou diga exatamente o que impede.\n\
     - Antes de dizer que está pronto, confirme que o checklist está completo e que a verificação final foi executada."
    )
}

/// Tools the root Thinking/Brain model retains in Orchestrator Mode. It
/// reads, plans and dispatches `agent`; of the mutating tools it keeps only
/// targeted edits (`edit_file`, `multi_edit`, `apply_patch`), for the small
/// findings of a review: handed to a new executor, five such fixes took 17
/// minutes on the 2026-12-08 run, the child rereading everything first.
/// Running anything (`shell`, builds, tests), writing whole files and
/// network gear stay with the executors.
pub(crate) fn is_orchestrator_root_tool(name: &str) -> bool {
    matches!(
        name,
        "agent"
            | "agent_manage"
            | "edit_file"
            | "multi_edit"
            | "apply_patch"
            | "read_file"
            | "list_dir"
            | "glob"
            | "grep"
            | "repo_map"
            | "lsp"
            | "diagnostics"
            | "view_image"
            | "web_search"
            | "web_fetch"
            | "task_plan"
            | "task_create"
            | "task_update"
            | "task_list"
            | "task_get"
            | "ask_user"
            | "skill"
            | "skill_search"
            | "memory"
            | "session_search"
            | "net_inventory"
            | "net_audit"
            | "net_zabbix"
            | "net_grafana"
            | "workflow_list"
            | "channel_list"
            | "enter_plan_mode"
            | "exit_plan_mode"
            | "generate_image"
            | "generate_video"
    )
}

/// Gated tools a child always gets: the task prompt its parent wrote rarely
/// says "browser", and without the tool a child checking a screen wrote its
/// own CDP scripts against Chrome (one long chat: 86 such shell calls, two
/// children out of time at 15 min). They are how a child verifies.
pub(crate) fn child_always_tool(name: &str) -> bool {
    matches!(name, "browser" | "desktop_inspect")
}

/// The filtered group a tool belongs to (see [`should_include_tool_schema`]);
/// `None` for tools offered on every turn.
pub(crate) fn tool_group(name: &str) -> Option<&'static str> {
    if name.starts_with("net_")
        || name.starts_with("terminal_")
        || matches!(name, "serial_ports" | "remote_project")
    {
        Some("rede")
    } else if name == "blender" {
        Some("blender")
    } else if name == "browser" || name.starts_with("browser_") {
        Some("browser")
    } else if name == "desktop_inspect" {
        Some("desktop")
    } else if name == "lsp" || name.starts_with("lsp_") {
        Some("lsp")
    } else if name.starts_with("workflow_") || name == "channel_list" {
        Some("workflows")
    } else if matches!(
        name,
        "generate_image" | "generate_video" | "image_generate" | "tts_speak" | "audio_transcribe"
    ) {
        Some("midia")
    } else if matches!(name, "create_skill" | "create_agent" | "delete_ai_item") {
        Some("autoria")
    } else {
        None
    }
}

/// The gated tools (see [`tool_group`]) a loaded skill's text names by their
/// exact name (`browser{...}`, `net_backup`) that `offered` lacks. The name
/// and not the group keywords: a GUI skill saying "console" must not bring
/// the network group.
pub(super) fn skill_tool_defs(
    specs: &[&zerith_tools::ToolSpec],
    offered: &[ToolDef],
    text: &str,
) -> Vec<ToolDef> {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    let names = |name: &str| {
        text.match_indices(name).any(|(i, _)| {
            !text[..i].chars().next_back().is_some_and(ident)
                && !text[i + name.len()..].chars().next().is_some_and(ident)
        })
    };
    specs
        .iter()
        .filter(|s| {
            tool_group(&s.name).is_some()
                && !s.source.starts_with(zerith_tools::DEFERRED_SOURCE)
                && !s.source.starts_with(zerith_tools::ALIAS_SOURCE)
                && !offered.iter().any(|d| d.name == s.name)
                && names(&s.name)
        })
        .map(|s| ToolDef {
            name: s.name.clone(),
            description: s.description.clone(),
            parameters: s.parameters.clone(),
        })
        .collect()
}

/// Compact excerpt of the last few prior user/assistant turns for auxiliary
/// `"auto"` effort scoring (never includes the current prompt itself).
pub(super) fn recent_turn_summary(rows: &[zerith_sessions::Message]) -> String {
    let prior = rows.len().saturating_sub(1);
    let mut parts: Vec<String> = rows[..prior]
        .iter()
        .rev()
        .filter(|r| matches!(r.role, Role::User | Role::Assistant))
        .filter(|r| !r.content.trim().is_empty())
        .take(3)
        .map(|r| {
            let role = match r.role {
                Role::User => "user",
                Role::Assistant => "assistant",
                _ => "msg",
            };
            let snippet: String = r.content.trim().chars().take(160).collect();
            format!("{role}: {snippet}")
        })
        .collect();
    parts.reverse();
    parts.join("\n")
}

/// Groups offered once in a session, by session id: a group stays for the
/// rest of the conversation, so the tool list does not change between turns
/// (and the prompt cache with it) and a device session never loses its
/// tools mid-operation because the last lines stopped saying "ssh".
/// ponytail: a few bytes per session, never pruned; after a restart the
/// history query in `sticky_groups` recovers the groups whose tools were used.
pub(super) static STICKY_GROUPS: Mutex<Option<HashMap<String, HashSet<&'static str>>>> =
    Mutex::new(None);

/// The groups this turn must offer whatever the keywords say: those already
/// offered in the session (this process), those whose tools the session
/// ever used (any process: the history says), the network group while the
/// session has a terminal open, and the network group when `probe` names a
/// device, host, client or site of the inventory.
pub(super) fn sticky_groups(
    store: &Store,
    session_id: &str,
    probe: &str,
    devices: &[zerith_tools::network::DeviceEntry],
) -> HashSet<&'static str> {
    let mut out: HashSet<&'static str> = STICKY_GROUPS
        .lock()
        .ok()
        .and_then(|m| m.as_ref()?.get(session_id).cloned())
        .unwrap_or_default();
    if let Ok(mut st) = store.conn().prepare(
        "SELECT DISTINCT tool_name FROM messages WHERE session_id = ?1 AND tool_name IS NOT NULL",
    ) {
        if let Ok(rows) = st.query_map([session_id], |r| r.get::<_, String>(0)) {
            out.extend(rows.flatten().filter_map(|n| tool_group(&n)));
        }
    }
    if zerith_tools::terminal_open_for(session_id) || inventory_mentioned(devices, probe) {
        out.insert("rede");
    }
    out
}

/// Remembers the groups offered this turn (see [`STICKY_GROUPS`]).
pub(super) fn remember_groups(session_id: &str, names: &[String]) {
    let groups: HashSet<&'static str> = names.iter().filter_map(|n| tool_group(n)).collect();
    if groups.is_empty() {
        return;
    }
    if let Ok(mut m) = STICKY_GROUPS.lock() {
        m.get_or_insert_with(HashMap::new)
            .entry(session_id.to_string())
            .or_default()
            .extend(groups);
    }
}

/// Whether `text_lower` names a device, host, client or site of the
/// inventory ("olha o core-01 da TelecomSul"). Names shorter than 3
/// characters are skipped: "pe" would match half the language.
pub(super) fn inventory_mentioned(
    devices: &[zerith_tools::network::DeviceEntry],
    text_lower: &str,
) -> bool {
    devices.iter().any(|d| {
        [
            Some(d.name.as_str()),
            Some(d.host.as_str()),
            d.client.as_deref(),
            d.site.as_deref(),
        ]
        .into_iter()
        .flatten()
        .map(|s| s.trim().to_lowercase())
        .any(|s| s.chars().count() >= 3 && text_lower.contains(&s))
    })
}

/// Contextual tool-schema filter for large built-in registries (> 20 tools).
/// Keeps all core file, shell, task, subagent, skill, memory, diagnostics,
/// terminal, and network tools on every turn, and only includes bulky niche
/// schemas (`browser_*`, `lsp_*`, media generation, skill/agent authoring)
/// when the prompt or recent conversation mentions them.
pub(crate) fn should_include_tool_schema(name: &str, context_lower: &str) -> bool {
    // Network/terminal tools: ~3.8k tokens of schema, useless while coding.
    // Any sign of a device, a client network or a live session brings them.
    if name.starts_with("net_")
        || name.starts_with("terminal_")
        || matches!(name, "serial_ports" | "remote_project")
    {
        return [
            "ssh",
            "telnet",
            "serial",
            "console",
            "roteador",
            "router",
            "switch",
            "olt",
            "onu",
            "mikrotik",
            "routeros",
            "huawei",
            "cisco",
            "juniper",
            "zte",
            "fiberhome",
            "parks",
            "vsol",
            "fortigate",
            "ubiquiti",
            "proxmox",
            "pve",
            "bgp",
            "ospf",
            "mpls",
            "vlan",
            "pppoe",
            "cgnat",
            "gpon",
            "equipamento",
            "inventário",
            "inventario",
            "vpn",
            "wireguard",
            "rede do",
            "ping",
            "traceroute",
            "mtr",
            "latência",
            "latencia",
            "perda de pacote",
            "net_",
            "terminal_",
            "term-",
            "vm ",
            "máquina virtual",
            "noc",
            "zabbix",
            "grafana",
            "snmp",
            "netflow",
            "datacom",
            "dmos",
            "dmswitch",
            "asr",
            "asr1001",
            "ios-xe",
            "iosxe",
            "qfp",
            "copp",
            "airos",
            "airmax",
            "uisp",
            "unifi",
            "eaps",
            "erps",
            "qinq",
            "topologia",
            "topology",
            "conntrack",
            "systemd",
            "firewall",
        ]
        .iter()
        .any(|kw| context_lower.contains(kw))
            || (name == "net_grafana"
                && ["dashboard", "painel"]
                    .iter()
                    .any(|kw| context_lower.contains(kw)));
    }
    if name == "blender" {
        return [
            "blender",
            "bpy",
            "bmesh",
            "3d",
            "stl",
            "3mf",
            "glb",
            "gltf",
            "fbx",
            "cad",
            "mesh",
            "malha",
            "modelagem",
            "peça",
            "peca",
            "impressão 3d",
            "impressao 3d",
            "manifold",
            "render",
        ]
        .iter()
        .any(|kw| context_lower.contains(kw));
    }
    if name == "desktop_inspect" {
        return [
            "desktop_inspect",
            "tela",
            "screen",
            "janela",
            "window",
            "gui",
            "tkinter",
            "pyqt",
            "pyside",
            "wpf",
            "winforms",
            "tauri",
            "electron",
            "qt",
            "gtk",
            "flutter",
            "avalonia",
            "instalador",
            "nsis",
            "tray",
            "bandeja",
            "desktop",
            "print",
            "screenshot",
            "captura",
            "dialog",
            "diálogo",
            "dialogo",
            "modal",
            "messagebox",
            "travou",
            "interface",
            ".exe",
            "pyinstaller",
            "programa",
            "aplicativo",
            "abra o",
            "abrir o",
        ]
        .iter()
        .any(|kw| context_lower.contains(kw));
    }
    if name == "browser" || name.starts_with("browser_") {
        return [
            "browser",
            "navegador",
            "site",
            "página",
            "pagina",
            "web",
            "http://",
            "https://",
            "click",
            "clicar",
            "clique",
            "screenshot",
            "chrome",
            "kitesurf",
            "playwright",
            "painel",
            "dashboard",
            "grafana",
            "browser_",
        ]
        .iter()
        .any(|kw| context_lower.contains(kw));
    }
    if name == "lsp" || name.starts_with("lsp_") {
        return [
            "lsp",
            "definição",
            "definicao",
            "definition",
            "referência",
            "referencia",
            "references",
            "símbolo",
            "simbolo",
            "symbol",
            "hover",
            ".rs",
            ".ts",
            ".tsx",
            ".py",
            ".go",
            "struct ",
            "trait ",
            "impl ",
            "fn ",
            "class ",
            "function",
            "refator",
            "compil",
        ]
        .iter()
        .any(|kw| context_lower.contains(kw));
    }
    if matches!(
        name,
        "generate_image" | "generate_video" | "image_generate" | "tts_speak" | "audio_transcribe"
    ) {
        return [
            "imagem",
            "image",
            "vídeo",
            "video",
            "desenh",
            "ilustr",
            "foto",
            "banner",
            "logo",
            "poster",
            "pôster",
            "thumbnail",
            "miniatura",
            "animaç",
            "animac",
            "gerar imagem",
            "gerar vídeo",
            "gerar video",
            "generate_image",
            "generate_video",
            "image_generate",
            "tts",
            "voz",
            "falar",
            "narrar",
            "áudio",
            "audio",
            "transcrev",
            "whisper",
            ".mp3",
            ".wav",
            ".ogg",
            ".m4a",
            ".flac",
        ]
        .iter()
        .any(|kw| context_lower.contains(kw));
    }
    if matches!(name, "create_skill" | "create_agent" | "delete_ai_item") {
        return [
            "criar skill",
            "crie uma skill",
            "nova skill",
            "salvar skill",
            "create_skill",
            "criar agente",
            "crie um agente",
            "novo agente",
            "criar bot",
            "crie um bot",
            "crie bot",
            "novo bot",
            "bot especialista",
            "atualizar bot",
            "editar bot",
            "create bot",
            "create a bot",
            "new bot",
            "create_agent",
            "delete_ai_item",
        ]
        .iter()
        .any(|kw| context_lower.contains(kw));
    }
    if matches!(
        name,
        "workflow_list"
            | "channel_list"
            | "workflow_create_or_update"
            | "workflow_toggle"
            | "workflow_delete"
            | "workflow_run"
            | "workflow_test_node"
    ) {
        return [
            "workflow",
            "automação",
            "automacao",
            "automatiz",
            "automate",
            "fluxo",
            "rotina",
            "routine",
            "schedule",
            "agend",
            "cron",
            "whatsapp",
            "evolution",
            "waha",
            "telegram",
            "discord",
            "slack",
            "webhook",
            "alerta",
            "notifica",
            "relatório",
            "relatorio",
            "monitor",
            "channel_list",
            "workflow_",
        ]
        .iter()
        .any(|kw| context_lower.contains(kw));
    }
    true
}
