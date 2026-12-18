# Zerith para iPhone — UI web (`apps/ios/web`)

Interface do app iOS do Zerith: um app React + Vite empacotado no bundle do WKWebView
(`apps/ios/Zerith/Web`, sincronizado por `scripts/sync_web.py`) e também servível como PWA.

> **Reset visual v2 (17/12/2026).** A UI foi reescrita para seguir o contrato visual do
> Zerith Desktop (`crates/zerith-desktop/DESIGN.md` + `src/styles/tokens.css`):
> fundo preto puro `#08090c` / chrome `#111216`, texto `#f1f3f7` / `#a4acb9` / `#798292`,
> **acento monocromático** (branco no dark, preto no light), sem auroras, sem glassmorphism,
> sem gradientes/glow azul. Cor só para estado (`--ok`, `--warn`, `--danger`, `--done`) e para a
> paleta `--chat-*` / `--syn-*` dentro da transcrição. Marca = mesmo mark do desktop
> (quadrado branco com Z preto no dark; quadrado preto com Z branco no light).
> Os estilos antigos (v1) foram removidos por completo; não há camada de overrides.

## Stack e scripts

- React 18 + TypeScript + Vite 6; `lucide-react`; `marked` + `DOMPurify`; `@fontsource-variable/inter`
  e `jetbrains-mono` (fontes empacotadas, sem CDN). `playwright-core` (dev) usa o Edge do sistema
  para capturas/E2E. Sem dependência de serviço externo em runtime.
- `npm run dev` — servidor Vite (`127.0.0.1:5173`).
- `npm run build` — `tsc --noEmit && vite build` → `dist/` (é o que o `sync_web.py` e o preview usam).
- `npm run preview` — serve `dist` em `http://127.0.0.1:8795` (`strictPort`).
- `npm run capture` — `node scripts/capture.mjs`: 34 PNGs em `previews/` (390×844, SE 375×667,
  Pro Max 430×932, tema claro, aprovação/pergunta/ajustes/nova conversa, tab bar, Inventário +
  detalhe, Memória, Uso, Segurança e App Lock) + `capture-manifest.json` (caminhos relativos).
  `--only "04,05"` filtra por prefixo; `--base`/`--out` sobrescrevem URL/saída.
- `npm run e2e` — `node scripts/e2e.mjs`: fluxo de ponta a ponta no modo demonstração (17 passos;
  ver abaixo). Relatório em `previews/e2e-report.json`; screenshots em `previews/e2e/`.
- `npm run icons` — `python scripts/gen_icons.py` (Pillow): regenera os ícones monocromáticos.
- `node scripts/mock-gateway.mjs --port 8796` — mock local do gateway (HTTP+SSE) para exercitar o
  `GatewayClient` real sem o backend Rust. `node scripts/test-real.mjs` roda o E2E do cliente real
  contra esse mock (pair, list/get/create/patch/delete, SSE, reconexão, fallback, cancel, steer,
  offline, 401). **Follow-up:** revalidar esse teste após o reset visual (seletores/asserções de
  texto podem precisar de ajuste; ele não faz parte do gate do preview).

## Rotas e parâmetros

Rotas por hash (`src/lib/router.ts`): `#/onboarding`, `#/home`, `#/inventory`, `#/memory`, `#/usage`,
`#/new`, `#/chat/:sessionId`, `#/settings`. Query string: `?demo=1` entra na demonstração; `?demo=0` força o modo real;
`?onboarding=1` abre o pareamento; `?fresh=1` ignora credenciais salvas; `?nosw=1` não registra SW.
Credenciais ficam no Keychain via bridge (`zerith.deviceToken`, `zerith.gatewayUrl`,
`zerith.device`, `zerith.pendingPair`), com fallback `localStorage` fora do app nativo. Tema em
`zerith.theme` (`dark` | `light` | `auto`); hápticos em `zerith.haptics`; bloqueio em `zerith.appLock`.
No modo demo, tudo é fictício (`src/lib/extensionData.ts`, `demoData.ts`, `demoScripts.ts`):
"Marina", `PC-Marina`, hosts `.example`/RFC 5737 — nada de dados reais do usuário.

## Modo demonstração (`DemoClient`)

`?demo=1` (ou o botão "Explorar demonstração") usa `src/lib/demoClient.ts`: 6 sessões fictícias,
4 modelos, roteiros com streaming token a token (`src/lib/demoScripts.ts`), aprovações, perguntas
(`ask_user`), steer, cancelamento, falha+retry e persistência em memória durante a sessão.
O roteiro é escolhido por palavras-chave na mensagem: padrão = BGP com aprovação; `revis`/`código`
= roteiro de código com aprovação de edição (`always: workspace-write`); `olt`/`provision` = OLT;
`pergunta`/`qual`/`escolher` = pergunta; `erro`/`falha` = falha; `triagem`/`zabbix` = triagem.
`?demo=1` inicia com a triagem já rodando (para exercitar o estado "Respondendo" na Home).

## Cliente real (`GatewayClient`)

`src/lib/gatewayClient.ts` fala com o gateway Rust (`docs/mobile-protocol.md`): `POST /v1/pair`
(sem Bearer), `GET /v1/me`, `/v1/bootstrap`, `/v1/sessions` (list/get/create/patch/delete),
`POST /v1/sessions/:id/turns`, `GET /v1/turns/:id`, `POST .../cancel`, `.../approvals`,
`.../questions`, `.../steer` e o stream SSE `GET /v1/turns/:id/events` via `fetch` +
`ReadableStream` (com `Authorization: Bearer`, `Accept: text/event-stream`; sem header
`Cache-Control` para caber no CORS do gateway). Reconexão com `Last-Event-ID`/`after` e backoff;
404 `stream_not_found` → fallback `GET /v1/turns/:id` com polling; fecha o stream em evento
terminal; erros tipados em `src/lib/errors.ts` com mensagens pt-BR. Tratamento de 401
(`unauthorized` → "Sua sessão expirou" / onboarding), `agent_offline` com sessões em cache.

## Bridge nativo (`src/lib/bridge.ts`)

`window.webkit.messageHandlers.zerith.postMessage({ id, action, ...params })`; resposta via
`window.__zerithBridgeResolve(id, JSON.stringify({ ok, value?, data?, error? }))`.
`window.__ZERITH_NATIVE__ === true` é booleano. Ações usadas: `getSecret`/`setSecret`/`deleteSecret`,
`haptic {style}`, `scanQR` (timeout defensivo de 120 s), `share`, `openUrl`, `getDeviceInfo`,
`appReady` (retorna `ready.demo`/`ready.launchUrl`). Eventos: `window.__zerithDeepLink(url)`,
`window.__zerithNativeLifecycle(state)` e `window.__ZERITH_INITIAL_DEEPLINK__`. Deep links:
`zerith://pair?url=…&code=…` e `zerith://pair?d=<base64url>`; também aceita link https com `d`/`code`.
Chaves do Keychain: `zerith.deviceToken`, `zerith.gatewayUrl`, `zerith.device`, `zerith.pendingPair`.
O shell serve o bundle por `zerithapp://localhost` (WKURLSchemeHandler); nada depende do protocolo.

## Identidade visual v2 — mapa rápido

- `src/styles/tokens.css` — tokens do Desktop (dark + light): superfícies, hairlines, texto, acento
  monocromático, estado, `--chat-*`/`--syn-*`/`--diff-*`, sombras, raios 6/8/12/16/22 e escala
  11/12/13/14/15/18/26. `--tap: 44px`. Provedores sem cor (ponto neutro; sem logos de terceiros).
- `src/styles/base.css` — reset, shell, botões (`.btn--primary` branco/preto, `.btn--ghost`
  layer-1 hairline, `.btn--danger` contorno), `.icon-btn`, marca, skeletons, dots de estado, toast.
- `src/styles/onboarding.css` + `Onboarding.tsx` — finito e direto: marca + "Conexão protegida",
  título 26/600 "Conectar ao seu computador", cartão hairline layer-1, inputs 46 px com foco
  branco/preto + anel, CTA primário, QR/Colar em ghost, "Explorar demonstração" como linha ghost.
- `src/styles/home.css` + `Home.tsx` — a sidebar do Desktop em uma coluna: marca + Ajustes;
  saudação 26/600; linha do PC (dot de estado verde/âmbar + latência); único botão "Nova conversa"
  (layer-1 hairline); "Conversas" + contagem; busca 44 px; chips segmentados monocromáticos;
  linhas agrupadas por data (Hoje / Ontem / 7 dias / Mais antigas) com título 14/600 (até 2 linhas),
  hora ou "Respondendo" (dot pulsante), rodapé workspace + modelo. Arquivadas esmaecidas por token
  (sem opacity). "Todas" usa o total do PC e o rodapé mostra "Mostrando N de TOTAL conversas".
- `src/styles/chat.css` + `Chat.tsx` / `ChatParts.tsx` — topo hairline com voltar, título 15/600,
  pílula de rota hairline, status "Respondendo" com dot; transcrição sem caixas: bolha do usuário
  layer-2 à direita (raio 16/6), assistente em largura total 15/1.7; headings 15–16/600 primary;
  inline code `--chat-code`, blocos `--code-bg`/`--code-banner` com realce `--syn-*`, tabelas
  hairline; raciocínio em dobra hairline; ferramenta como linha hairline expansível (ícone
  pequeno, nome 12.5/500, argumento mono, estado semântico; blocos mono ao abrir); tarefas/
  subagentes hairline; composer flutuante layer-1 raio 22 `--shadow-composer`, foco borda
  `--accent` + `--accent-soft`, enviar círculo 32 branco/preto, parar neutro hairline.
- `src/styles/sheets.css` — sheets sólidos layer-1 topo raio 22 hairline strong; scrim `--scrim`
  com blur moderado (único blur); aprovação no padrão `.ask`: header ShieldAlert 32 warn-soft +
  título 18/600, badge mono da ferramenta, `pre.ask-body` mono 12.5 em `--code-bg`, callout warn,
  ações em botões (Permitir uma vez branco/preto; Permitir nesta sessão e Permitir sempre… ghost
  hairline; Negar ghost com texto danger; Interromper ghost), resultado flat; pergunta com barra
  de progresso, opções hairline com marcador 18 px, CTA branco/preto; pickers, menu, renomear e
  confirmações no mesmo idioma.
- `src/styles/settings.css` + `Settings.tsx` — mesma estrutura das abas raiz (marca + título
  "Ajustes", sem seta de voltar); grupos em caixa-alta 11/600; cartões layer-1 hairline raio 16; Conexão com status, dispositivo,
  PC, workspace (label + path mono), fatos, gateway copiável, ações ghost/danger contidas;
  Aparência com segmented e switch monocromáticos; Sobre; Segurança (App Lock + dispositivos
  pareados, revogação).
- `src/styles/extensions.css` + `Inventory.tsx` / `Memory.tsx` / `Usage.tsx` / `TabBar.tsx` /
  `AppLock.tsx` — v1.2: tab bar inferior (Home, Inventário, Memória, Uso, Ajustes), telas raiz
  com cabeçalho marca + título como a Home; resumo do Inventário em 4 colunas + linha de Clientes;
  sheet de detalhe; Memória somente leitura (fatos/páginas); Uso por janela; overlay de bloqueio
  (Face ID/Touch ID no app nativo, liberação local no navegador).
- `index.html`, `public/manifest.webmanifest`, `public/favicon.svg`, `public/icons/*` — primeiro
  paint `#08090c`, tema claro `#ffffff`, título "Zerith — seu agente no computador", ícones
  monocromáticos gerados por `scripts/gen_icons.py`.

### Safe areas, teclado e acessibilidade

`.screen` aplica `env(safe-area-inset-*)`; headers somam `--safe-t`; composer/rodapés/sheets somam
`--safe-b`. `window.visualViewport` atualiza `--app-height` (teclado do WKWebView). Foco visível
com `:focus-visible` (anel `--ring`; campos usam borda+anel do contêiner). Sheets têm focus trap,
Esc quando dispensáveis e retorno de foco. Alvos principais ≥44 px (ícones 38–40 com área de toque
estendida; chips 40 em trilho 46). Contraste: texto essencial em `--label-tertiary`/`secondary`;
`--label-caption` igualado ao tertiary no dark. Movimento respeita `prefers-reduced-motion`.
Pendência cosmética: `.eyebrow` e `.live-strip-step` ainda usam 10.5px (subir para 11px na próxima
passada, junto com `[data-motion="reduced"]` além de `prefers-reduced-motion`).

## O que foi validado (v1.2 — 18/12/2026)

- `npm run build` verde (tsc + vite) com a CSP `<meta http-equiv="Content-Security-Policy">` no
  `dist/index.html` (`script-src 'self'`, `object-src 'none'`, `base-uri 'self'`, `form-action 'none'`).
- `node scripts/capture.mjs`: 34/34 PNGs gerados, sem erros de console (`previews/capture-manifest.json`,
  caminhos relativos à pasta `previews/`).
- `node scripts/e2e.mjs`: **17/17 passos OK, 0 falhas**, 0 erros de console/pageerror (só o
  `ERR_CONNECTION_REFUSED` esperado do teste deliberado de gateway inalcançável; ver
  `previews/e2e-report.json`). Cobre: Home demo (saudação, PC online, busca, chips, agrupamento),
  abrir sessão histórica (markdown, tabela, código, realce, cópia, raciocínio), turno ao vivo
  (streaming → aprovação "Permitir nesta sessão" → ferramentas/tarefas/subagente/meta → done),
  negar aprovação ("Negada", ferramenta erro, tarefas canceladas), cancelar, steer + interromper
  pelo sheet, ask_user em 3 etapas com múltipla escolha e resposta livre, nova conversa
  (workspace/modelo/título → roteiro de código com "Permitir sempre neste projeto · escrita no
  workspace"), renomear, alterar modelo, excluir (cancelar/confirmar), ajustes (tema claro/escuro
  persistido, theme-color, hápticos), sair da demo → onboarding, deep link (só código e url+code),
  validação de formulário (URL inválida, código incompleto/alfabeto) e erro de rede amigável.
- `scripts/test-real.mjs` (cliente real contra mock local): em desenvolvimento; o mock já validou
  pareamento, SSE com Bearer, aprovação/negação, pergunta, reconexão com `Last-Event-ID`, fallback
  GET e cancelamento. **Follow-up:** reexecutar/ajustar após o reset v2 e registrar o resultado.

## Limitações e follow-ups conhecidos

- Sem logos oficiais dos provedores no bundle móvel: usa-se ponto neutro + nome do modelo (sem
  cores de provedor). Se quiser paridade total com o desktop, copiar `<Logo>`/assets do 9router.
- Revogação de dispositivos: feita no gateway pelo próprio app (Ajustes → Segurança → dispositivos
  pareados: revogar este ou remover outros). O PC só lista quem está pareado.
- "Trabalhou por X · N ações" / "fim do turno · hora · duração" (resumo de trabalho do desktop)
  não foram implementados nesta rodada; o rodapé da resposta mostra modelo + uso + Copiar.
- Texturas/diffs ricos do chat desktop não têm roteiro próprio no demo; o CSS já cobre
  `--diff-*`/`--tok-diff-*` para o histórico real que os use.
- Modo real contra o gateway público foi validado por smoke manual (pair, home, sessão real);
  o teste automatizado contra o mock local precisa de uma passada final após a v2.
- `README` das raízes/CI e `previews/` podem ser regenerados a qualquer momento com os scripts acima.
