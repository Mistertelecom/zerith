# Providers, Gateway Nativo, Delegação e Token Saver

O Zerith fala diretamente com APIs **OpenAI-compatible** (`POST {base}/chat/completions`) e **Anthropic** (`POST {base}/messages`) através de um **Gateway Local Nativo Multi-Conta** embutido (`zerith-providers::Gateway` + `zerith-runtime::resolve_gateway`). Não depende mais de proxy externo como o 9Router.

## Provedores embutidos (`ProviderKind`)

| Nome (`ZERITH_PROVIDER` / `provider`) | Protocolo | URL padrão | Chave |
| --- | --- | --- | --- |
| `openai` (padrão) | OpenAI | `https://api.openai.com/v1` | sim |
| `anthropic` (alias `claude`) | Anthropic | `https://api.anthropic.com/v1` | sim |
| `deepseek` | OpenAI | `https://api.deepseek.com/v1` | sim |
| `gemini` (alias `google`) | OpenAI | `https://generativelanguage.googleapis.com/v1beta/openai` | sim |
| `openrouter` | OpenAI | `https://openrouter.ai/api/v1` | sim |
| `ollama` | OpenAI | `http://localhost:11434/v1` | não |
| `lmstudio` (alias `lm-studio`) | OpenAI | `http://localhost:1234/v1` | não |
| `codex` | Responses | `https://chatgpt.com/backend-api/codex` | OAuth (assinatura) |
| `antigravity` | CLI oficial `agy` (JSON por entrada/saída padrão) | nenhuma: quem fala com o Google é o `agy` | login do próprio `agy` |
| `muse` | muse.ai (Noise sobre WebSocket, **não oficial**) | `https://muse.ai` | login do navegador (sua conta) |
| `custom` | configurável | defina `ZERITH_BASE_URL` ou `base_url` | sim |

**opencode Go:** use `custom` com `base_url = "https://opencode.ai/inference/go/openai/v1"` (protocolo OpenAI) ou `https://opencode.ai/inference/go/anthropic/v1` (protocolo Anthropic). Para qualquer host `opencode.ai` o Zerith envia `x-opencode-session` (o id da sessão do Zerith) e `User-Agent: zerith/<versão>`, como a [doc do Go](https://opencode.ai/v2/docs/console/go/#where-can-i-use-it) exige; sem o cabeçalho o Go responde HTTP 400.

## Muse (muse.ai)

`muse` é o agente pessoal da Meta em [muse.ai](https://muse.ai) (modelo **Muse Spark**), usado
pela **sua própria conta do muse.ai** e pela cota semanal dela, como as assinaturas do Claude e do
Codex. Leia antes de ligar:

- **Protocolo não oficial.** O Zerith fala o mesmo protocolo do app web (cookies → `/api/session`
  → tokens → WebSocket `wss://hatch.metaaivm.com/v1/noise` com Noise XX e requisições HTTP em
  protobuf dentro). A Meta pode mudar tudo isso a qualquer momento sem aviso.
- **Os termos da Meta valem** e a conta **pode ser limitada** pela Meta por uso automatizado.
- **Não é a API de modelos da Meta** (dev.meta.ai, `api.meta.ai/v1`, chaves `LLM|…`) nem a Graph
  API. Nada aqui usa chave de API.
- O Zerith **nunca vê a senha da Meta**: o login acontece numa janela do navegador aberta pelo
  Zerith, e só os cookies da sessão (inclusive os HttpOnly) vão para o cofre do sistema (serviço
  `zerith`, entrada `<conta>.oauth`). Cookies e tokens são mascarados em transcrições, logs e erros.

```bash
zerith login muse                     # janela do navegador; entre com a conta Meta ali
zerith login muse --paste             # sem janela: cole o cabeçalho Cookie (e opcionalmente User-Agent)
zerith quota                          # plano, % semanal, renovação e tokens extras (cache de 15 min)
zerith accounts list                  # mostra a última leitura do plano, sem abrir navegador
```

Modelo: `muse:muse-spark` (ou `muse-spark`). Comportamento:

- **Uma conversa lateral por sessão do Zerith** (`session_id` guardado em `muse-threads.json` na
  pasta de dados); só as mensagens novas vão a cada turno. Resposta em streaming
  (`delta.text_append`), fim em `delta.message_done`, e `/chat/history` como plano B quando o
  stream fica quieto. Cancelar fecha a conexão (o muse.ai pode terminar a resposta do lado dele).
- **Sem ferramentas nativas.** As ferramentas do Zerith vão descritas no prompt e as chamadas voltam
  num bloco `<tool_call>{json}</tool_call>`; um bloco malformado vira texto comum.
- **Sem visão** neste transporte: imagens passam pelo descritor de imagens do Zerith.
- **Uso estimado.** O muse.ai não informa tokens; o Zerith estima (~4 caracteres por token) e marca
  com `~` em `zerith usage`.
- **Cota.** Não há endpoint de cota conhecido: a leitura abre o painel *Settings › Usage* do
  muse.ai num navegador headless (Chrome ou Edge) e lê plano, % da janela semanal, data de
  renovação e tokens extras. Fica em cache por 15 min. Plano esgotado (ou um 429 / aviso de limite
  no chat) põe a conta em cooldown até a renovação, e o gateway passa para a próxima conta.
- **TLS.** As chamadas HTTP vão direto (rustls) com o User-Agent e os client hints do navegador do
  login, porque a sessão é presa a eles. Se o muse.ai recusar (403 por impressão digital TLS), as
  mesmas chamadas rodam como `fetch` dentro de um Chrome/Edge headless, e a conta lembra disso.

## Gateway Multi-Conta, Cotas e Failover Automático

É possível conectar **mais de uma conta por provedor** via `[[accounts]]` em `settings.toml` ou pelo CLI (`zerith accounts`) e tela **Contas / Provedores** em `zerith-desktop`:

```toml
[[accounts]]
id = "claude-principal"
provider = "anthropic"
priority = 1
enabled = true
quota_tokens = 200000
quota_requests = 500
window_hours = 5
api_key_ref = "claude-principal"

[[accounts]]
id = "claude-reserva"
provider = "anthropic"
priority = 2
enabled = true
quota_tokens = 200000
window_hours = 5
api_key_ref = "claude-reserva"

[[accounts]]
id = "deepseek-sub"
provider = "deepseek"
priority = 1
enabled = true
default_model = "deepseek-chat"
quota_tokens = 2000000
window_hours = 24
api_key_ref = "deepseek-sub"
```

- **Failover antes do primeiro token:** erros HTTP `401`, `402`, `403`, `408`, `429`, `5xx`, `RateLimited`, `NoKey` ou falha de transporte colocam a conta em cooldown (`account_cooldowns` no SQLite) e comutam automaticamente para a próxima conta elegível antes que o primeiro delta seja emitido.
- **Quota Tracker e `usage`:** cada tentativa e consumo é registrado em `usage_records` (migração `V7` em `zerith-sessions`). Use `zerith usage [--hours N]` (ou `zerith quota`) e o painel **Quota & Uso (24h)** na UI para ver qual conta/modelo está ativo agora, porcentagem restante de cota e economia por protocolo do Token Saver.

## Delegação Multi-Modelo / Cross-Account (`[routing]`)

Um modelo principal de um provedor/conta (ex.: `anthropic/claude-opus-5-5`) pode orquestrar o turno principal e delegar subagentes, exploração ou planos para outro modelo/conta mais econômico (ex.: `deepseek/deepseek-4.1-flash`):

```toml
[routing]
main_model = "anthropic/claude-opus-5-5"
subagent_model = "deepseek/deepseek-4.1-flash"
explore_model = "deepseek/deepseek-4.1-flash"
plan_model = "anthropic/claude-opus-5-5"

[routing.role_models]
reviewer = "claude-reserva:anthropic/claude-sonnet-4"

[[routing.combos]]
name = "fast"
models = ["claude-principal:anthropic/claude-sonnet-4", "deepseek-sub:deepseek/deepseek-chat"]
```

Formatos de alvo aceitos por `ModelSpec`: `modelo`, `<provider>/<modelo>` ou `<account_id>:<provider>/<modelo>`, além do nome de um combo. Via CLI: `zerith routing main ...`, `zerith routing subagent ...`, `zerith routing explore ...`, `zerith routing plan ...`, `zerith routing role ...`, `zerith routing combo ...`.

## Token Saver (`[token_saver]`)

- **RTK** (`rtk_enabled = true|false`): filtragem determinística em saídas de comandos (`git-log`, `git-status`, `grep`, `tree`, `find`, `dedup-log`, `smart-truncate`) antes de enviar ao modelo. No build e no teste só sai o ruído de progresso (`Compiling`, `Downloading`…); saída com código de erro e diffs (`git diff`, `git show`, `git log -p`) passam inteiros. A economia é medida em `usage_records`.

Os estilos de prompt **Ponytail** ("lazy senior dev") e **Caveman** (respostas telegráficas) foram removidos: deixavam o código e as respostas piores. Um `settings.toml` antigo que ainda os cite carrega normalmente; as chaves são ignoradas.

Via CLI: `zerith tokensaver [show|rtk <on|off>]` e `zerith usage`.

## Chave de API

Ordem: `ZERITH_API_KEY` → cofre do SO (serviço `zerith`, tentando `account.api_key_ref`, `account.id`, `provider.api_key_ref` e nome do provedor).

```bash
zerith secret set claude-principal   # lê o valor do stdin (fora do histórico do shell)
zerith secret get claude-principal   # mostra mascarado: sk-a…wxyz
zerith secret delete claude-principal
```

Sem cofre disponível: erro explícito, nada em texto puro. `zerith providers probe|models` continuam funcionando sem chave quando o servidor local não a exige (ex.: Ollama, LM Studio).

## Ordem de resolução de modelo

`--model` > `ZERITH_MODEL` > `[routing] main_model` > `model` / `default_model` em `settings.toml`.
