# Build e execução

Tudo abaixo roda da raiz do repositório, que é o workspace Cargo.

## Requisitos

| Item | Versão |
| --- | --- |
| Rust | 1.99.1 (`rust-toolchain.toml`) |
| Toolchain | MSVC no Windows; no Linux requer `libwebkit2gtk-4.1-dev`, `libgtk-3-dev`, `libayatana-appindicator3-dev`, `librsvg2-dev` |
| Node.js | 22+ (frontend React/Vite de `zerith-desktop` e script `scripts/sign-update.mjs`) |
| SQLite | embutido (`rusqlite` com `bundled`) — nada a instalar |

## Comandos

```bash
cd zerith
cargo build -j 1                       # núcleo, CLI e desktop Tauri 2
cargo test --workspace
cargo clippy --workspace --all-targets -j 1 -- -D warnings
cargo fmt --all --check
```

## Frontend e janela desktop (`zerith-desktop`)

```bash
cd crates/zerith-desktop/frontend
npm install
npm run build                          # tsc --noEmit && vite build
cd ..
npx @tauri-apps/cli@2 dev              # janela em desenvolvimento com hot reload
```

## Configuração

| Variável | Efeito |
| --- | --- |
| `ZERITH_HOME` | Sobrescreve a raiz de dados (testes, instalação portátil) |
| `ZERITH_PROVIDER` | `openai` (padrão), `anthropic`, `deepseek`, `gemini`, `openrouter`, `ollama`, `lmstudio`, `custom` |
| `ZERITH_BASE_URL` | URL do endpoint |
| `ZERITH_API_KEY` | Chave do provider |
| `ZERITH_MODEL` | Modelo padrão do chat |
| `ZERITH_ACCOUNT_ID` | ID explícito da conta para atribuir uso/roteamento |
| `ZERITH_SUBAGENT_MODEL` | Sobrescreve `[routing] subagent_model` |
| `ZERITH_SUBAGENT_EFFORT` | Sobrescreve `[routing] subagent_effort` (esforço de todo subagente; sem ele vale o `effort:` do agente, senão o do pai; no modo orquestrador o `executor` embutido herda no máximo `medium`, exceto em tarefa de rede ou infraestrutura) |
| `ZERITH_EFFORT` | Sobrescreve `[routing] effort` (esforço do turno que não pede nenhum; `[routing.model_effort]` define por modelo, como o `modelSettings` do Claude Code) |
| `ZERITH_USER` | Identidade do escopo de memória (`user:<id>`) |
| `ZERITH_SANDBOX` | `read-only`, `workspace-write` (padrão) ou `danger-full-access` |

No Windows, `ZERITH_HOME` precisa ser caminho Windows (`C:\...`), não MSYS
(`/c/...`): o SQLite devolve `Acesso negado (os error 5)` no caminho MSYS.

## Uso

```bash
zerith doctor                     # banco, schema, integrity_check, contagens
zerith accounts list              # contas do gateway local e prioridades
zerith routing show               # orquestrador, subagentes e combos
zerith tokensaver show            # RTK ligado ou não, e a economia
zerith usage [--hours 24]         # conta/modelo ativo, cota restante e economia
zerith quota [--hours 24]         # alias de `usage`
zerith chat "pergunta"            # turno com streaming, memória e persistência
zerith session list               # conversas
zerith memory list user:joao      # fatos confirmados e inferidos
zerith memory edit <id> "novo texto"
zerith memory export user:joao    # JSON de tudo no escopo
zerith skills list                # SKILL.md encontradas, nada executado
zerith skills catalog [--refresh] # estrelas, licenças e datas do GitHub
zerith tools                      # catálogo com permissões e timeouts
zerith tools call read_file '{"path":"docs/build.md"}'
zerith plugin list               # metadados; nada é executado
zerith mcp list                   # servidores configurados
zerith mcp tools <servidor>       # handshake MCP e lista de ferramentas
zerith checkpoints <sessão>       # pontos de rewind
zerith rewind <sessão> --both     # desfaz arquivos e conversa de um turno
zerith doctor --offline           # diagnóstico sem tocar a rede
zerith plan run plano.txt --agents 2
zerith policy check <caminho>     # veredito do preset ativo
zerith bench                      # números em banco descartável
zerith backup                     # cópia consistente via API do SQLite
zerith restore <arquivo>
zerith import hermes              # read-only, idempotente
```

## Artefatos

| Saída | Caminho |
| --- | --- |
| CLI | `target/debug/zerith.exe` |
| Janela (Tauri 2) | `target/debug/zerith-desktop.exe` |
| Banco | `%APPDATA%\Zerith\zerith.db` |

O banco é criado no primeiro comando. `zerith doctor` abre, roda
`integrity_check` e imprime a versão do schema.

## Release

Uma tag `zerith-v*` dispara `.github/workflows/zerith-release.yml`, que
compila o CLI portátil em Windows, Linux e macOS (`zip` no Windows, `tar.gz`
nos outros, com `.sha256`) e, no Windows, gera o instalador NSIS do
`zerith-desktop` assinado com Ed25519 (`.sha256` + `.sig`). Ver `docs/release.md`.

## Segmentos que dependem do SO

- Ctrl+C/SIGTERM: `zerith -p` instala um tratador sem dependência
  (`SetConsoleCtrlHandler` no Windows, `signal` no Unix) e sai com 130 ou 143.
  Compilado e testado só no Windows; o ramo Unix **não foi compilado aqui**.
- Testes de MCP por stdio usam PowerShell e só rodam no Windows; os de HTTP e
  os do adaptador rodam em qualquer SO.
