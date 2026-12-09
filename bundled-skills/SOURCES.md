# Skills que vêm com o Zerith

Estas skills são conteúdo de terceiros. A maioria foi copiada sem alterações; as
do pacote de pensamento (últimas linhas da tabela) foram adaptadas ao vocabulário
e às ferramentas do Zerith, mantendo o procedimento original. O Zerith não as
escreveu; cada uma mantém a licença do autor.

Elas entram **desativadas e não revisadas**: nada é executado até você ativar
uma skill na tela Skills depois de ver o que ela contém.

| Skill | Origem | Commit | Licença |
|---|---|---|---|
| skill-creator, mcp-builder, webapp-testing, frontend-design, docx, pdf, pptx, xlsx | https://github.com/anthropics/skills (pasta `skills/<nome>`) | e4bb5d9 | Apache-2.0, arquivo `LICENSE.txt` dentro de cada skill |
| cloudflare, cloudflare-one, workers-best-practices, turnstile-spin | https://github.com/cloudflare/skills (pasta `skills/<nome>`) | cbf893b | Apache-2.0, ver `LICENSE.cloudflare` |
| agent-desktop, agent-desktop-windows | https://github.com/vercel-labs/agent-desktop (pasta `skills/<nome>`) | 8ffecc1 | Apache-2.0, ver `LICENSE.vercel-agent-desktop` |
| ui-ux-pro-max | https://github.com/nextlevelbuilder/ui-ux-pro-max-skill (pasta `.claude/skills/ui-ux-pro-max`) | 5b829a2 | MIT, `LICENSE.txt` dentro da skill (copiado da raiz do repositório) |
| native-feel-cross-platform-desktop | https://github.com/yetone/native-feel-skill (`SKILL.md`, `references/`, `checklists/`) | 9bd88c6 | MIT, `LICENSE.txt` dentro da skill |
| apple-design | https://github.com/dickwu/apple-design-skill (`SKILL.md`, `references/`, `scripts/`) | ab027f0 | MIT, `LICENSE.txt` dentro da skill |
| systematic-debugging, verification-before-completion, writing-plans, test-driven-development | https://github.com/obra/superpowers (pasta `skills/<nome>`) | main (06/12/2026) | MIT, ver `LICENSE.superpowers`; texto adaptado ao Zerith |
| thinking-scientific-method, thinking-pre-mortem | https://github.com/tjboudreaux/cc-thinking-skills (pasta `skills/<nome>`) | main (06/12/2026) | MIT, ver `LICENSE.cc-thinking-skills`; texto adaptado ao Zerith |
| engineering-discipline | https://github.com/multica-ai/andrej-karpathy-skills (princípios) | main (06/12/2026) | MIT; texto reescrito e adaptado ao Zerith |
| rust-best-practices, rust-review, rust-port | https://github.com/morganlinton/BeautifulRust (pasta `skills/<nome>`) | main (06/12/2026) | MIT, ver `LICENSE.beautifulrust` |
| brainstorming, requesting-code-review, receiving-code-review, subagent-driven-development | https://github.com/obra/superpowers (pasta `skills/<nome>`) | main (06/12/2026) | MIT, ver `LICENSE.superpowers`; referências a `superpowers:*` adaptadas |
| thinking-five-whys-plus, thinking-kepner-tregoe, thinking-map-territory, thinking-reversibility, thinking-ooda | https://github.com/tjboudreaux/cc-thinking-skills (pasta `skills/<nome>`) | main (06/12/2026) | MIT, ver `LICENSE.cc-thinking-skills` |
| pg-indexing, pg-query-patterns, pg-online-migrations, pg-transactions-and-locking, db-explain | https://github.com/rafapeixer/db-skills (pasta `skills/<nome>`) | main (06/12/2026) | MIT, ver `LICENSE.db-skills` |
| subnet-calculator, fwrule-analyzer, rfc-lookup, bgp-registry-intel, eve-lab-topology-design | https://github.com/supachai-j/netpaw (pasta `skills/<nome>`) | main (06/12/2026) | Apache-2.0, ver `LICENSE.netpaw`; requer os servidores MCP netpaw-* |

As três últimas tratam de interface gráfica: `ui-ux-pro-max` traz regras de
UI/UX e guias por stack (inclusive PySide6, WPF, WinUI e Avalonia) e um
buscador local em Python sem dependências nem rede (`scripts/search.py`);
`native-feel-cross-platform-desktop`, arquitetura de app desktop com WebView
(Tauri, Electron) que pareça nativo; `apple-design`, revisão contra o HIG da
Apple, com regras de desktop (menu, janelas, atalhos). O `scripts/pull-hig.mjs`
do `apple-design` baixa o HIG do site da Apple para regerar as referências: a
skill não precisa dele para revisar.

## Escritas pelo Zerith

| Skill | Base consultada | Licença |
|---|---|---|
| linux-server-admin | Texto próprio. Estrutura inspirada em `host-linux-ops` (https://github.com/toxicoder/evo-t1-coder-stack, inventário só leitura e risco nomeado), `add-server` (https://github.com/netherportal3/nethersec, regras de mudança e de login) e `linux-administration` (https://github.com/BagelHole/DevOps-Security-Agent-Skills, limites de operação), todas MIT. Nenhuma cobria Alpine/OpenRC nem as ferramentas do Zerith. | MIT |

## O que ficou de fora e por quê

- `doc-coauthoring` (anthropics/skills): a skill não traz licença e o repositório
  não declara uma para o conjunto. Sem licença explícita não é permitido
  redistribuir.
- `linux-server-ops` (https://github.com/michael-ltm/linux-server-skill): sem
  licença, e o primeiro uso instala nginx, certbot, fail2ban e firewall e grava
  scripts e cron no servidor sem perguntar.
- `computer use` do Claude Code: não existe como skill publicada, e o código do
  Claude Code é "todos os direitos reservados". Usamos `agent-desktop`, que faz
  a mesma tarefa e tem licença aberta.

## Computer use precisa de um programa à parte

A skill `agent-desktop` ensina o modelo a usar o programa `agent-desktop`
(CLI de acessibilidade, Apache-2.0). O Zerith **não** o inclui: instale com
`npm install -g agent-desktop` ou baixe de
https://github.com/vercel-labs/agent-desktop/releases. Sem ele a skill não faz
nada, e o modelo deve avisar isso.
