---
name: workflow-architect
description: "Use quando o usuário pedir para criar, editar, agendar, testar ou automatizar workflows visuais, rotinas diárias/cron, webhooks, alertas com deduplicação no WhatsApp (Evolution API/WAHA), Telegram, Discord, Slack, ou monitoramentos Zabbix/NOC/SSH/HTTP/API no Zerith."
---

# Arquiteto de Workflows Globais do Zerith

Sempre que o usuário pedir uma automação, rotina agendada, webhook, monitoramento ou alerta em canais (WhatsApp, Telegram, Discord, Slack, Webhook ou arquivo), construa o fluxo diretamente usando as ferramentas nativas de workflow — ele aparecerá imediatamente no Canvas Visual do Zerith e poderá ser listado/disparado também pelo Telegram (`/workflows` e `/run <nome|id>`).

## 1. Fluxo Obrigatório de Trabalho

1. **Inspecione canais, fluxos e inventário antes de criar:**
   - Chame `channel_list` para descobrir quais canais globais o usuário já cadastrou (`evolution_api`, `waha`, `whatsapp_cloud`, `telegram`, `discord_webhook`, `slack_webhook`, `generic_webhook`, `desktop_notify`).
   - Chame `workflow_list` se o usuário quiser alterar ou evitar duplicar um workflow existente.
   - Em monitoramentos NOC/rede, consulte `net_inventory` (se disponível) para usar o identificador `device` real (`"cliente/nome"` ou `"nome"`) no nó `ssh_command` em vez de fixar IPs manuais.
2. **Projete um grafo econômico em tokens, resiliente e sem spam:**
   - **Gatilho (`trigger_cron`, `trigger_manual` ou `trigger_webhook`):** ex. `"0 8 * * *"` com `tz_offset_minutes: -180` (Brasília).
   - **Coleta zero-token (`shell`, `ssh_command`, `http_request`, `zabbix`):** faça ping, consultas Zabbix/API, scripts ou SSH antes de chamar IA.
   - **Filtragem e iteração zero-token (`transform`, `condition`, `delay`, `loop`):** use `transform` e `condition` (`branch: "true"` / `"false"`) para evitar chamadas à IA e notificações vazias.
   - **Resiliência (`retry_count` e `branch: "error"`):** qualquer nó pode ter `retry_count` no `config` para tentar novamente antes de falhar, e uma aresta com `branch: "error"` saindo do nó para um caminho de recuperação/alerta (nesse caso a falha do nó é roteada para o ramo `error` sem abortar o workflow).
   - **Antispam (`only_on_change`):** em monitoramentos periódicos (`trigger_cron`), prefira `"only_on_change": true` no `notify_channel` para suprimir mensagens idênticas consecutivas.
   - **Análise opcional (`ai_agent`) e vínculo com bot (`bot_name`):** referencie `{{prev}}` ou `{{node.<id>}}`; se houver um bot especialista cadastrado, defina `bot_name` no workflow e/ou no nó `ai_agent`.
   - **Entrega (`notify_channel` ou `save_file`):** vincule o `channel_id` real retornado por `channel_list` (se ainda não existir canal configurado, deixe `channel_id: ""` e oriente o usuário a cadastrar o canal em **Workflows → Canais**).
3. **Salve e valide com precisão:**
   - Chame `workflow_create_or_update` (`enabled: true` quando pediu agendamento imediato, ou `enabled: false` se depender de credencial/canal).
   - Para testar apenas um passo sem disparar o fluxo inteiro (ex.: validar parsing de `transform`, resposta `zabbix` ou `condition`), chame `workflow_test_node` passando `id`, `node_id` e opcionalmente `prev_input` / `node_outputs`.
   - Quando seguro, valide o fluxo completo com `workflow_run` e informe o resultado real e como acionar no Telegram (`/workflows`, `/run`).

## 2. Esquema Exato dos 14 Nós

- `trigger_cron`: `{ "cron": "0 8 * * *", "tz_offset_minutes": -180 }`
- `trigger_manual`: `{}`
- `trigger_webhook`: `{}` (o payload recebido fica disponível em `{{prev}}`)
- `shell`: `{ "command": "...", "timeout_secs": 30, "cwd": "", "retry_count": 0 }`
- `ssh_command`: `{ "device": "cliente/roteador", "command": "...", "timeout_secs": 30, "retry_count": 1 }` (alternativamente `host`, `user`, `port` explícitos)
- `http_request`: `{ "method": "GET", "url": "https://...", "headers": {}, "body": "", "allow_error_status": true, "retry_count": 1 }`
- `zabbix`: `{ "url": "https://zabbix.exemplo/zabbix", "token_secret": "zabbix_token", "operation": "problems" | "hosts_unavailable" | "raw", "auth_mode": "header" | "auth_field", "severities": [4, 5], "method": "...", "params": {} }`
- `transform`: `{ "mode": "json_path" | "filter_lines" | "template" | "offline_report", "pattern": "...", "template": "{{prev}}" }`
- `condition`: `{ "mode": "not_empty" | "contains" | "not_contains" | "equals", "pattern": "..." }` (ligar saídas com `edges[].branch`: `"true"` / `"false"`)
- `delay`: `{ "seconds": 10 }` (1 a 300 s; repassa `{{prev}}`)
- `loop`: `{ "items": "{{prev}}", "mode": "template" | "shell" | "http", "separator": "\n", "template": "{{idx}}: {{item}}", "command": "...", "url": "...", "method": "GET", "body": "" }`
- `ai_agent`: `{ "bot_name": "", "model": "", "system": "...", "prompt": "... {{prev}}" }`
- `notify_channel`: `{ "channel_id": "<id>", "target": "", "message": "... ({{date}} {{time}})\n{{prev}}", "only_on_change": true }`
- `save_file`: `{ "path": "reports/out-{{date}}.md", "append": false }`

## 3. Arestas (`edges`) e Variáveis de Template

- **Ramos em `edges`:** `branch: null` (fluxo normal), `"true"` / `"false"` (após `condition`), `"error"` (ramo de recuperação acionado quando o nó de origem falha após seus retries).
- **`{{prev}}`:** saída do nó anterior ligado pela aresta ativa (ou mensagem de erro quando o caminho veio por `branch: "error"`).
- **`{{node.<id>}}`:** saída de qualquer nó anterior pelo `id`.
- **`{{item}}` e `{{idx}}`:** disponíveis dentro do nó `loop`.
- **`{{secret:<nome>}}`:** segredo resolvido sem exposição em logs.
- **`{{date}}` (`YYYY-MM-DD`) e `{{time}}` (`HH:MM:SS`).**
