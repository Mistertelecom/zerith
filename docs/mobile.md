# Zerith Mobile — app iOS + gateway na nuvem

O Zerith Mobile leva o agente que roda **no seu computador** para o **iPhone**,
sem abrir nenhuma porta em casa e sem expor o PC diretamente na internet:

```text
┌──────────────────────────┐        HTTPS + SSE         ┌──────────────────────────┐
│ iPhone                   │  ───────────────────────▶  │ VPS (gateway na nuvem)   │
│ app Zerith (SwiftUI +    │  ◀───────────────────────  │ https://zerith.179...    │
│ WKWebView + UI React)    │   stream em tempo real     │  · pareamento            │
└──────────────────────────┘                            │  · autenticação          │
                                                        │  · buffer/replay SSE     │
                                                        └────────────▲─────────────┘
                                                                     │
                                                     HTTPS de saída  │  long-poll + respostas + eventos
                                                     (O PC inicia; nenhuma porta aberta)
                                                                     │
                                                        ┌────────────┴─────────────┐
                                                        │ PC (zerith mobile serve) │
                                                        │ API local 127.0.0.1:8787 │
                                                        │ runtime real do Zerith   │
                                                        └──────────────────────────┘
```

O celular conversa com o **gateway**, que encaminha cada chamada ao **PC**. O
PC só faz requisições de saída para o gateway. É o mesmo modelo de apps de
harness que controlam um agente remoto, mas aqui o agente é o Zerith rodando
na sua máquina, com suas contas, ferramentas, memória, permissões e sessões.

## O que já está funcionando

- **App iOS nativo (SwiftUI + WKWebView)** com UI móvel própria em React/TS,
  embutida no bundle (`zerith-app://localhost/index.html`), ícone, splash,
  Keychain, hápticos, compartilhar, abrir links e leitor de QR Code nativo.
- **Mesmo contrato visual do Zerith Desktop** (`crates/zerith-desktop/DESIGN.md`):
  preto puro `#08090c` / branco puro no tema claro, acento monocromático,
  hairlines no lugar de vidro/glow, cor só para estado e para a transcrição do
  chat, marca Z do desktop, listas agrupadas por data, chat no padrão Abyss e
  Ajustes no padrão OpenHuman. O ícone e o splash também são monocromáticos.
  Diagnóstico e checklist de aceite: [`mobile-design.md`](mobile-design.md).
- **Pareamento seguro** por QR Code / deep link `zerith://pair?d=…` ou
  URL + código `XXXX-XXXX` (8 caracteres, uso único, expira em 5 min).
- **Sessões reais do PC**: lista, busca, filtros, nova conversa, escolha de
  workspace e modelo, renomear, excluir, retomar conversas existentes.
- **Chat em streaming** com Markdown seguro, código com realce e copiar,
  raciocínio recolhível, uso/contexto, rota/modelo.
- **Ferramentas e aprovações no celular**: cards de `shell`, arquivos, etc.;
  aprovação com *Permitir uma vez*, *nesta sessão*, *sempre neste projeto*
  (quando o runtime oferece a regra) ou *Negar*.
- **Perguntas do agente (`ask_user`)** em etapas, com opções e multi-seleção.
- **Mais visões do Desktop no bolso (v1.2)**: abas inferiores **Conversas,
  Inventário, Memória, Uso e Ajustes**. O **Inventário** lista os dispositivos
  reais (agrupados por cliente, com status online/offline, vendor, papel,
  host:porta, tags, último contato e detalhe), **sem jamais expor credenciais
  ou nomes de entradas do cofre** — descrições passam por redação. A
  **Memória** mostra fatos e páginas (somente leitura, texto redigido) e o
  **Uso** agrega requisições, tokens, cache e economia por modelo/conta em
  24 h / 7 dias / 30 dias. Contrato: [`mobile-extensions.md`](mobile-extensions.md).
- **Segurança reforçada**: bloqueio do app por **Face ID / Touch ID / senha do
  aparelho** (bridge nativo `authenticate`), capa de privacidade nativa no app
  switcher e durante espelhamento/gravação de tela, Keychain
  `WhenUnlockedThisDeviceOnly`, **gestão e revogação de dispositivos pareados**
  no gateway (inclusive “remover outros”), limite de 32 dispositivos, headers
  de segurança/HSTS e redação de dados sensíveis nas novas rotas.
- **Interromper turno**, acompanhar tarefas (`todo`), subagentes e
  `tool_progress`; reconexão do SSE com replay (`after`/`Last-Event-ID`) e
  recuperação por `GET /v1/turns/:id`.
- **Gateway de nuvem** em Node.js ESM sem dependências externas, com HTTPS
  atrás do Caddy, estado persistido, rate-limit e testes automatizados.
- **Backend Rust** (`zerith mobile serve`) que reutiliza o runtime real:
  providers/contas, ferramentas, policy/approvals, perguntas, memória, skills,
  MCP, plugins, sessões SQLite. O celular não fala com o provedor de IA; tudo
  acontece no PC.
- **Modo demonstração** no app/preview (`?demo=1`) com dados e streaming
  simulados, útil para conhecer o app sem conectar nada.

Contrato completo entre app, gateway e backend: [mobile-protocol.md](mobile-protocol.md).

## Acesso rápido

### Preview no navegador (mesma UI do app)

- Demonstração: <http://127.0.0.1:8795/?demo=1>
- Onboarding real: <http://127.0.0.1:8795/>
- Capturas em [`apps/ios/web/previews/`](../apps/ios/web/previews/).

O preview é servido localmente pelo Vite (`npm run preview -- --host 127.0.0.1 --port 8795`
dentro de `apps/ios/web`). No app nativo, os mesmos arquivos de `dist/` são
embutidos no IPA. As capturas oficiais da UI redesenhada (v2) estão em
[`apps/ios/web/previews/`](../apps/ios/web/previews/): `01-onboarding.png`,
`02-home.png`, `03-chat.png`, `04-chat-streaming.png`, `05-aprovacao.png`,
`06-pergunta.png`, `07-ajustes.png`, `09-tema-claro.png`, além de variações
SE 375 / Pro Max.

### Iniciar o backend no PC

O servidor móvel usa o mesmo `zerith.db` e as mesmas contas do Zerith Desktop.
Feche-o quando quiser; nada é alterado nas configurações do desktop.

```powershell
# na raiz do repositório (ou aponte para o zerith.exe que você usa)
.\target\debug\zerith.exe mobile serve
```

Sem flags, ele lê `<dados do Zerith>\mobile.toml` (neste PC:
`C:\Users\JOAO\AppData\Roaming\Zerith\mobile.toml`):

```toml
gateway = "https://zerith.exemplo.com"
token = "<token do agente — segredo; não versionar>"
name = "PC da Marina"
bind = "127.0.0.1:8787"
workspace = "C:/NOC/runbooks"
```

Precedência: flags (`--gateway`, `--token`, `--name`, `--bind`, `--workspace`)
> variáveis `ZERITH_MOBILE_*` > `mobile.toml`. A API local **só aceita loopback**
(`127.0.0.1`/`::1`); não a exponha na rede. O connector precisa de `gateway` +
`token`; sem eles o `serve` ainda funciona como API local.

Logs úteis (sem tokens) vão para stderr: API ouvindo, conector online/offline,
turnos iniciados/concluídos.

### Parear o iPhone

1. No PC, com o `serve` rodando:

   ```powershell
   .\target\debug\zerith.exe mobile pair
   ```

   Ele pede um código ao gateway via API local e imprime **código**, **URL**,
   **deep link** e um **QR Code ASCII** no terminal.
2. No app: toque em **Escanear QR** (câmera nativa) ou cole o deep link, ou
   digite a URL do gateway + o código e toque em **Conectar e parear**.
3. O app guarda o token do dispositivo no **Keychain**; o gateway guarda só o
   hash SHA-256. O código é de uso único e expira em 5 minutos.

Diagnóstico:

```powershell
.\target\debug\zerith.exe mobile status
```

Mostra saúde da API local, conector (online/offline), último poll e contadores
de eventos.

## IPA (build, assinatura e instalação)

O binário iOS é compilado no **GitHub Actions** (`macos-15`, Xcode) pelo workflow
[`.github/workflows/ios.yml`](../.github/workflows/ios.yml), pois não há Xcode
neste Windows. O workflow gera:

- **`zerith-ios-ipa`** → `dist/Zerith-unsigned.ipa`: build Release `iphoneos`
  (arm64), **sem assinatura**, com o bundle web embutido. É este arquivo que
  você assina com o seu certificado (Sideloadly, AltStore/AltServer, Feather,
  Xcode etc.).
- **`zerith-ios-screenshots`** (best-effort) → capturas reais no Simulador iOS.
  Em push o workflow roda só o `build-ipa` (e termina verde); para capturar no
  simulador, dispare manualmente com `-f screenshots=true`
  (`gh workflow run ios.yml --ref feat/ios-app -f screenshots=true`).

### Build atual (v2.1 — identidade visual do Desktop)

| Item | Valor |
| --- | --- |
| Arquivo | [`dist/Zerith-unsigned.ipa`](../dist/Zerith-unsigned.ipa) (cópia do artefato `zerith-ios-ipa`) |
| Tamanho / SHA-256 | 786.690 bytes · `43592658b7655609515f7610da9b71c9412084e15e1b846294f5daf35f6b15ef` |
| Commit | `3407600` (código) + `c2388b1` (docs/previews) na branch `feat/ios-app` |
| Run do CI | `50170885684` — job `Build IPA não assinado` **success** (22:16–22:17 UTC) |
| Bundle | `com.zerith.mobile` · display `Zerith` · versão `1.0.0` (build `1`) · iOS 16.0+ · arm64 (`MH_MAGIC_64`, CPU `0x0100000c`) |
| Bundle web embutido | `Web/index.html` → `assets/index-Vb9p6WG0.js` + `assets/style-BKYtHs3x.css` (UI redesenhada v2.1) |
| Assinatura | **Nenhuma** (`_CodeSignature` ausente, sem `embedded.mobileprovision`) — pronto para você re-assinar com seu certificado |
| Ícone / splash | `AppIcon` monocromático (tile branco + Z `#08090C` sobre `#08090C`); `UILaunchScreen` com `LaunchBackground`/`LaunchLogo`; `Assets.car` + ícones |

O workflow roda `build-ipa` **antes** de `screenshots` (`needs: build-ipa`): o
IPA é publicado primeiro; o simulador roda depois como evidência visual
best-effort. O artefato do GitHub expira em 30 dias; a cópia em `dist/` é a
referência local. Para baixar de novo:

```powershell
gh run download 50170885684 -R Mistertelecom/zerith -n zerith-ios-ipa -D dist/mobile
Get-FileHash dist/mobile/Zerith-unsigned.ipa -Algorithm SHA256
```

Disparo manual:

```powershell
gh workflow run ios.yml --ref feat/ios-app
gh run watch
gh run download <run-id> -n zerith-ios-ipa -D dist
```

O CI também roda em push para `feat/ios-app`/`feat/ios-*` que toque em
`apps/ios/**`, no workflow ou no contrato.

### Assinar com o seu certificado

O IPA é intencionalmente **não assinado** (sem `embedded.mobileprovision`, sem
`_CodeSignature`). O usuário aplica o próprio certificado:

- **Sideloadly / AltStore / Feather / Scarlet**: arraste o IPA, selecione seu
  Apple ID/certificado e o provisioning profile; o app é re-assinado e
  instalado no iPhone pareado. Para certificado de desenvolvedor gratuito, o
  app expira em ~7 dias; com conta paga, ~1 ano (reassinatura necessária).
- **macOS + Xcode**: abra `apps/ios/project.yml` via XcodeGen ou o projeto
  gerado, ajuste `DEVELOPMENT_TEAM`/bundle id e faça Archive/Ad Hoc/Development.
- Para distribuição **App Store** ou TestFlight é necessário conta Apple
  Developer, certificado de distribuição, provisioning e revisão da Apple;
  este pipeline entrega o artefato base para desenvolvimento/uso pessoal.

O bundle id padrão é `com.zerith.mobile`; troque em `apps/ios/project.yml` e
regenere o projeto se o seu certificado exigir outro identificador. O
`Info.plist` já descreve o uso da câmera (QR) e permite apenas HTTPS (sem
`NSAllowsArbitraryLoads`). Detalhes de assinatura e troubleshooting em
[`apps/ios/README.md`](../apps/ios/README.md).

## Como o gateway está hospedado

Instalação atual (VPS `203.0.113.10`, Debian 13):

| Peça | Onde | Observação |
| --- | --- | --- |
| Gateway | container Docker `zerith-gateway` (`node:20-alpine`) | escuta `198.19.255.1:8790`, publicado só no bridge Docker; reinício automático |
| Código do gateway | `/opt/zerith-gateway/app/gateway/` | cópia do diretório `gateway/` deste repo |
| Config | `/opt/zerith-gateway/config.container.json` | `bind 0.0.0.0`, `port 8790`, `publicUrl`, `trustProxy: true`, sem TLS próprio |
| Segredo do agente | `/opt/zerith-gateway/secrets/agent-token` | montado em `/run/secrets/agent-token`; modo 600; nunca versionado |
| Estado | `/opt/zerith-gateway/data/state.json` | dispositivos pareados (hash do token + metadados); sobrevive a restart |
| HTTPS | Proxy reverso Caddy na VPS | site dedicado `zerith.exemplo.com` com certificado Let's Encrypt; proxy para `198.19.255.1:8790` com `flush_interval -1` |

O DNS `zerith.exemplo.com` é um exemplo de hostname público que resolve para o IP da VPS (no lugar de um sslip.io, que serve só para obter HTTPS válido sem criar DNS). Para produção, use um
subdomínio próprio (ex.: `zerith.seudominio.com`) apontando para a VPS, com o
mesmo bloco de site no Caddy; troque `publicUrl` no gateway e `gateway` no
`mobile.toml`. O certificado é emitido/renovado automaticamente pelo Caddy.

### ⚠️ Regra de ouro do proxy: não comprimir o SSE

O site do gateway no Caddy **não pode** ter `encode zstd gzip`. Durante o
desenvolvimento, o `encode` do site existente fazia o Caddy segurar os eventos
SSE ao vivo até o fim do turno; o app só via a resposta completa de uma vez.
O bloco atual é:

```caddyfile
zerith.exemplo.com {
    tls {
        issuer acme {
            disable_http_challenge
        }
    }
    reverse_proxy 198.19.255.1:8790 {
        flush_interval -1
    }
}
```

Se trocar o proxy (Nginx/Traefik/Cloudflare), desligue buffer/compressão para
`/v1/turns/*/events` (`X-Accel-Buffering: no`, `proxy_buffering off`). O gateway
já envia `Cache-Control: no-cache`, `X-Accel-Buffering: no` e CORS.

### Reimplantar o gateway

O gateway não tem dependências npm; o container só precisa do Node 20+.
Esboço do procedimento usado (troque host/token onde indicado):

```bash
# 1. copiar gateway/ para /opt/zerith-gateway/app/gateway/ e o config para
#    /opt/zerith-gateway/config.container.json (600)
# 2. recriar o container
docker rm -f zerith-gateway
docker run -d --name zerith-gateway --restart unless-stopped \
  --network bridge -p 198.19.255.1:8790:8790 \
  -v /opt/zerith-gateway/app:/app:ro \
  -v /opt/zerith-gateway/config.container.json:/config.json:ro \
  -v /opt/zerith-gateway/secrets:/run/secrets:ro \
  -v /opt/zerith-gateway/data:/data \
  node:20-alpine node /app/gateway/zerith-gateway.mjs --config /config.json
```

```json
{
  "bind": "0.0.0.0",
  "port": 8790,
  "publicUrl": "https://zerith.exemplo.com",
  "agentId": "pc-marina",
  "agentName": "PC da Marina",
  "agentTokenFile": "/run/secrets/agent-token",
  "stateFile": "/data/state.json",
  "logLevel": "info",
  "trustProxy": true,
  "maxAgentRespondBytes": 6291456
}
```

`trustProxy: true` só é seguro porque o único acesso ao container é pelo Caddy
na bridge Docker; ele faz o rate-limit de pareamento usar o IP real do cliente
(`X-Forwarded-For`). O gateway também roda fora do Docker com
`node gateway/zerith-gateway.mjs --config ...` (TLS próprio opcional,
`systemd --user`, cron/SIGHUP — ver [`gateway/README.md`](../gateway/README.md)).

**Rotação do token do agente:** gere outro segredo (`openssl rand -hex 32`),
atualize `secrets/agent-token` na VPS + `mobile.toml` no PC, reinicie o
container e o `serve`. Dispositivos pareados continuam válidos; para revogar
todos, remova `devices` do `state.json` (ou apague o arquivo) e reinicie o
container; os iPhones precisam parear de novo.

## Segurança e modelo de confiança

- **Nenhuma porta aberta no PC.** O conector inicia conexões HTTPS de saída
  para o gateway (long-poll de 25 s + post de respostas/eventos).
- **HTTPS de ponta a ponta** iPhone → gateway (Caddy/Let's Encrypt) e PC →
  gateway. O trecho final gateway → PC também é HTTPS de saída.
- **Dois segredos distintos:** o token do agente (só PC e VPS conhecem; nunca
  vai ao app) e o token do dispositivo (gerado no pareamento, fica no
  Keychain). O gateway guarda apenas hashes SHA-256 e compara em tempo
  constante.
- **Pareamento:** código de 8 caracteres (alfabeto sem ambíguos), TTL 5 min,
  uso único, até 5 códigos ativos, rate-limit de tentativas por IP (10/min).
- **Superfície local:** a API do PC só escuta em loopback **e não é um endpoint
  CORS**: não emite `Access-Control-*`, exige `Host` de loopback (`127.0.0.1`,
  `localhost`, `[::1]` — bloqueia DNS rebinding) e responde `403` a qualquer
  requisição com `Origin` de navegador ou `Sec-Fetch-Site` fora de
  `none`/`same-origin`. Assim nenhuma página aberta no navegador do usuário
  consegue ler inventário, memória ou aprovar ferramentas pela API local. O
  gateway não encaminha `/v1/pairing` nem `/v1/health` (locais); o app nunca
  chama `/v1/pairing` pelo gateway.
- **Permissões do agente:** o app só pode pedir os modos `default`,
  `acceptEdits` ou `plan`; `bypass`/`dontAsk` são recusados pelo backend. Toda
  ação que a política do Zerith mandaria perguntar vira um card de aprovação
  no celular; negar mantém o bloqueio. Regras `deny` continuam valendo.
- **Tela de bloqueio/Keychain:** o token fica no Keychain com
  `kSecAttrAccessibleWhenUnlockedThisDeviceOnly`; não é sincronizado com
  iCloud e não vai para `localStorage` quando o app nativo está ativo. O
  bloqueio biométrico é opcional (Ajustes → Segurança) e exige Face ID/Touch
  ID/senha do aparelho para abrir o app e antes de aprovar ferramentas.
- **Dispositivos pareados:** cada iPhone pode listar e revogar os dispositivos
  pareados no gateway; “remover outros dispositivos” derruba todos exceto o
  atual. Revogar o atual desconecta o app. O gateway guarda apenas hashes.
- **Privacidade:** o shell nativo cobre o conteúdo com uma tela opaca no app
  switcher e quando a tela está sendo espelhada/gravada (`UIScreen.isCaptured`).
- **Inventário/Memória/Uso:** rotas somente leitura; nenhum segredo, nome de
  entrada do cofre, senha, token ou `lastError` sai do PC. Descrições e textos
  de memória passam por `zerith_security::redact` e redação adicional de
  padrões de credencial.
- **Limites:** corpo 2 MiB no gateway (respostas do PC até ~6 MiB no envelope),
  SSE com buffer limitado por turno e TTL de 30 min, comandos órfãos expiram.

O token do agente atual está somente em `mobile.toml` (PC) e no arquivo de
segredo da VPS; se este repositório for público, ele **não** está no código.
Se você colar logs/screenshots, cuidado com o deep link de pareamento — ele é
equivalente a uma senha temporária.

## Testes e verificação

| Camada | Comando | Resultado |
| --- | --- | --- |
| Gateway | `node --test gateway/test/` | 90 testes, 89 passam, 1 skipped (permissão POSIX 0600 no Windows) |
| Backend Rust | `cargo test -p zerith-mobile` | 75 passam, 0 falham, 0 ignorados (51 unit + 17 API/SSE + 3 conector + 4 outros); `cargo build -p zerith-cli` ok, sem warnings |
| Backend real (API local + connector) | `zerith mobile status` | conector online, eventos entregues sem pendências |
| E2E mock determinístico | `node scripts/mobile-e2e.mjs --url https://zerith.exemplo.com --code <código> --text "Teste de aprovacao movel" --mode default` | aprovou `shell: mkdir zerith-mobile-aprovado` no app/SSE e concluiu |
| E2E pergunta | idem com `--text "Teste de pergunta para o agente"` | `question` respondida (`Laboratório`, `Diagnóstico`), turno concluído |
| E2E modelo real | idem com `--model opencode-go:deepseek-v4.1-flash` | resposta real em 27,8 s, 95 eventos, 2 aprovações de `shell`, mensagem persistida e status `done` |
| UI | `npm run build` + `node scripts/e2e.mjs` (Edge headless) | build verde (`index-C_zaVz7L.js` + `style-CM4F5sLq.css`, com CSP no HTML); E2E demo **17/17**, 0 erros de console; 34/34 capturas oficiais; auditoria de design v2 em [`mobile-design.md`](mobile-design.md) |
| iOS shell | `python apps/ios/scripts/validate.py` | 155 checks (plist, YAML, Swift via tree-sitter, actionlint, PNGs, scripts); job de simulador do CI compilou e executou o app no iPhone Simulator (status bar 9:41, `zerith-app://` funcionando) |

O E2E usa um provedor OpenAI-compatible local determinístico
(`scripts/mobile-mock-provider.mjs`) para exercitar o runtime real sem gastar
créditos: ele emite tool calls de `shell` (que exige aprovação), `ask_user` e
respostas em Markdown. O script `scripts/mobile-e2e.mjs` é o "iPhone de
linha de comando": pareia, cria sessão, envia turno, segue SSE, responde
aprovações/perguntas, verifica persistência e limpa a sessão de teste.

Para reproduzir o E2E mock:

```powershell
# terminal A — provedor falso
node scripts/mobile-mock-provider.mjs --port 9911
# terminal B — backend isolado (ZERITH_HOME temporário; não toca no seu banco)
$env:ZERITH_HOME="$PWD\target\tmp\e2e-home"; $env:ZERITH_PROVIDER="openai"
$env:ZERITH_BASE_URL="http://127.0.0.1:9911/v1"; $env:ZERITH_API_KEY="mock";
$env:ZERITH_MODEL="mock-model"
.\target\debug\zerith.exe mobile serve --bind 127.0.0.1:8787 --workspace "$PWD"
# terminal C — gera código e roda o E2E pelo gateway público
$pr = Invoke-RestMethod -Method Post http://127.0.0.1:8787/v1/pairing -ContentType application/json -Body '{}'
node scripts/mobile-e2e.mjs --url https://zerith.exemplo.com --code $pr.code --text "Teste de aprovacao movel" --mode default
```

## Estrutura no repositório

| Caminho | Conteúdo |
| --- | --- |
| `apps/ios/web/` | UI móvel React 18 + TypeScript + Vite, `GatewayClient`, `DemoClient`, testes e previews |
| `apps/ios/Zerith/` | app SwiftUI: `AppShellView`/`BundleSchemeHandler`, `AppModel`, `KeychainStore`, `QRScannerView`, `Info.plist`, assets |
| `apps/ios/project.yml` | projeto XcodeGen (bundle id, targets, recursos, versão iOS 16+) |
| `apps/ios/scripts/` | ícone, sync do bundle web, validação, empacotamento do IPA, screenshots |
| `.github/workflows/ios.yml` | CI macOS: IPA não assinado + screenshots no simulador |
| `crates/zerith-mobile/` | backend: API local, hub de turnos/SSE, runtime real, conector do gateway, pareamento |
| `crates/zerith-cli/src/mobile.rs` | comandos `zerith mobile serve|pair|status` |
| `gateway/` | gateway Node sem dependências, testes, config de exemplo, deploy (Docker/systemd/Caddy) |
| `scripts/mobile-e2e.mjs` | smoke ponta a ponta (pareamento → turno → SSE → aprovação/pergunta → persistência) |
| `scripts/mobile-mock-provider.mjs` | provedor fake para o E2E determinístico |
| `docs/mobile-protocol.md` | contrato HTTP/SSE/pareamento (fonte única) |
| `docs/mobile-extensions.md` | contrato v1.2: inventário, memória, uso, dispositivos/revogação e bloqueio do app |
| `docs/mobile-design.md` | auditoria de design v1 → v2 contra o `DESIGN.md` do desktop, checklist por tela e follow-ups |
| `apps/ios/web/previews/` | capturas oficiais da UI (dark/light, SE/Pro Max, aprovação/perguntas/ajustes, fluxo E2E) |

## Limitações conhecidas e próximos passos

- **IPA não assinado**: requer o seu certificado/provisioning para instalar;
  não é um app publicado na App Store. O shell é híbrido (SwiftUI + WKWebView):
  dá acesso nativo a Keychain, câmera, hápticos e compartilhamento, mas o
  conteúdo é web — o que permitiu a mesma UI no preview e no app, com iteração
  visual rápida. Uma versão 100% SwiftUI é possível no futuro sem mudar a API.
- **Domínio do gateway**: `zerith.exemplo.com` é um hostname de exemplo; a
  instalação real usa um DNS público (sslip.io ou subdomínio próprio) para
  obter HTTPS válido sem criar zona DNS; para uso contínuo, aponte um
  subdomínio próprio à VPS.
- **Sem notificações push (APNs)** nesta versão: aprovações aparecem enquanto o
  app está aberto/conectado. Push exige certificado e conta Apple Developer;
  o app já mantém o stream e reconecta. Se o app for para segundo plano, o
  turno continua no PC e o histórico é recuperado ao voltar.
- **Anexos/áudio** não estão habilitados (`capabilities.attachments=false`);
  o contrato já reserva o campo. Voz nativa do iOS (Speech) pode ser adicionada
  como bridge futura.
- **O `serve` precisa estar rodando no PC**; ele não é instalado como serviço
  do Windows por este trabalho. Para uso diário, crie uma tarefa de inicialização
  ou execute o comando em um terminal. O PC precisa estar ligado e com internet;
  se dormir/desligar, o app mostra “Computador offline” e reconecta sozinho
  quando o `serve` voltar.
- **Integração visual com o Zerith Desktop (Tauri)** não foi feita: o backend
  móvel é um processo separado, que usa o mesmo banco/configurações. Um painel
  “Mobile” no desktop com QR Code é um próximo passo natural.
- **Gateway de instância única**: o `state.json`/long-poll atendem um agente
  (`pc-marina`). Múltiplos PCs exigiriam um mapa de agentes por token; o
  contrato já tem `agentId`, e o gateway atual é adequado para o cenário
  pessoal (um PC + vários iPhones).
- **Caddy de produção compartilhado**: o site do gateway é um bloco novo num
  Caddy que já atende outros serviços — preserve os blocos existentes e faça
  backup do Caddyfile antes de alterar. Alterações futuras
  nesse proxy devem preservar o bloco do gateway sem `encode`.
- **Segurança do PC**: o app respeita a política do Zerith, mas aprovar um
  comando `shell` no celular é tão poderoso quanto aprovar no desktop. Revise o
  resumo antes de permitir; use `Negar` quando estiver na dúvida.

## Solução de problemas

| Sintoma | Causa provável / correção |
| --- | --- |
| App diz “Computador offline” | `zerith mobile serve` não está rodando, perdeu internet ou o conector está reconectando. Rode `zerith mobile status`; confira `gateway`/`token` no `mobile.toml`. |
| Pareamento inválido/expirado | Código expirou (5 min) ou já foi usado. Gere outro com `zerith mobile pair`. Muitas tentativas → aguarde 1 min. |
| Resposta só aparece de uma vez, sem streaming | O proxy está comprimindo/bufferizando SSE. Remova `encode` do site e mantenha `flush_interval -1`; ver “Regra de ouro do proxy”. |
| `Falta a chave de API` | A conta/modelo escolhido não tem chave no cofre do Windows. Configure em Zerith Desktop → Provedores, ou escolha outro modelo no app (ex.: conta `opencode-go`, que tem chave neste PC). |
| App instalado fecha ao abrir | IPA não assinado ou assinatura/provisioning inválido; re-assine para o UDID do iPhone. Veja `apps/ios/README.md`. |
| Tela branca no app nativo | O bundle `Zerith/Web` não foi copiado no build; o app usa `WKURLSchemeHandler` (`zerith-app://`), não `file://`. Rode `apps/ios/scripts/sync_web.py` ou o CI. |
| `cargo` não encontrado | Neste Windows o toolchain está em `%USERPROFILE%\.rustup\toolchains\1.99.1-x86_64-pc-windows-msvc\bin\cargo.exe`; adicione ao PATH ou use o caminho completo. |
