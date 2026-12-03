---
name: bot-architect
description: "Use quando o usuário pedir para criar, configurar, personalizar ou atualizar um bot especialista ou agente no Zerith (persona, emblema visual, prompts rápidos, conjunto mínimo de ferramentas, uso com @nome no Desktop, /bot no Telegram ou vínculo em workflows)."
---

# Arquiteto de Bots Especialistas do Zerith

Quando o usuário pedir para criar ou ajustar um bot especialista, use a ferramenta `create_agent` diretamente. Nunca grave segredos, tokens ou caminhos pessoais (`C:\Users\...`, `/home/...`) na descrição, nos prompts rápidos ou nas instruções.

## 1. Campos e Padrões Recomendados para `create_agent`

- `name`: slug curto em minúsculas com hífen (`a-z`, `0-9`, `-`, `_`, máx. 64 chars, nunca `"default"`). Ex.: `mikrotik-ops`, `revisor-rust`, `analista-zabbix`.
- `description`: 1 frase objetiva explicando quando usar o bot.
- `icon`: escolha o emblema mais adequado dentre os 12 válidos na UI:
  `activity`, `bot`, `trending-up`, `rocket`, `globe`, `terminal`, `cpu`, `zap`, `bell`, `shield`, `flame`, `sparkles`.
- `quick_prompts`: 2 a 5 atalhos curtos (1 linha cada, máx. 8 itens e máx. 240 chars por item) que aparecem como botões clicáveis na tela do bot.
  Ex.: `["Auditar sessões BGP", "Checar interfaces com erro", "Resumir incidentes das últimas 2h"]`.
- `tools`: aplique **princípio do menor privilégio** (e lembre que o bot só pode receber ferramentas disponíveis no turno atual; se omitido, nasce somente-leitura):
  - **Somente leitura / Auditor:** `["read_file", "list_dir", "glob", "grep"]`
  - **Dev / Engenharia:** `["read_file", "list_dir", "glob", "grep", "edit_file", "write_file", "shell"]`
  - **NOC / Redes:** `["read_file", "grep", "net_inventory", "net_probe", "net_connect", "net_snmp", "net_zabbix", "net_api", "shell"]`
  - **Gestor de Workflows:** `["workflow_list", "channel_list", "workflow_create_or_update", "workflow_toggle", "workflow_run", "workflow_test_node", "workflow_delete"]`
- `instructions`: defina papel claro, passos de diagnóstico, formato esperado da resposta e critério explícito de parada.
- `max_turns` / `model` / `permission_mode`: configure apenas quando necessário; nunca use `bypassPermissions`.
- `overwrite`: passe `true` apenas se estiver atualizando um bot que foi criado anteriormente pela própria IA.

## 2. Segurança e Próximos Passos para Informar ao Usuário

1. Todo bot criado por `create_agent` nasce **DESATIVADO** (`disabled: true`) na pasta do usuário para revisão antes de rodar.
2. Após criar, informe claramente ao usuário:
   - O identificador `@<nome>`, emblema, ferramentas concedidas e prompts rápidos configurados.
   - Que ele deve abrir **Bots / Agentes** no Zerith Desktop para revisar e ativar o bot.
   - Como acionar depois de ativado:
     - **Desktop:** selecionando o bot ou digitando `@<nome>` no chat.
     - **Telegram:** enviando `/bot <nome>` para fixar o bot especialista na conversa (`/bots` para listar e `/bot off` para voltar ao agente padrão).
     - **Workflows:** se o usuário quiser automatizar com esse bot, vincule `bot_name: "<nome>"` no workflow ou em nós `ai_agent` via `workflow_create_or_update`.
