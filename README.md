<div align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="crates/zerith-desktop/icons/logo-white.svg" />
    <source media="(prefers-color-scheme: light)" srcset="crates/zerith-desktop/icons/logo-black.svg" />
    <img alt="Zerith logo" src="crates/zerith-desktop/icons/logo-black.svg" width="88" />
  </picture>

  <h1>Zerith</h1>
  <p>
    <strong>High-speed AI agent harness, TrueColor terminal UI &amp; Tauri 2 desktop workbench — written in native Rust.</strong><br />
    Built for deep software engineering, multi-vendor network consulting, visual DAG automations, and persistent hybrid memory.
  </p>

  <p>
    <a href="https://github.com/Mistertelecom/zerith/releases">
      <img alt="Release v0.5.35" src="https://img.shields.io/badge/release-v0.5.35-93b4f5?style=for-the-badge&labelColor=0d0f14" />
    </a>
    <a href="https://github.com/Mistertelecom/zerith/actions/workflows/zerith.yml">
      <img alt="CI Status" src="https://github.com/Mistertelecom/zerith/actions/workflows/zerith.yml/badge.svg" />
    </a>
    <img alt="Rust 15 crates" src="https://img.shields.io/badge/Rust-15_crates-b7410e?style=flat-square" />
    <img alt="Tauri 2 Desktop" src="https://img.shields.io/badge/Desktop-Tauri_2-24c8db?style=flat-square" />
    <img alt="SQLite V13" src="https://img.shields.io/badge/Memory-4--Arm_Hybrid_%2B_SQLite_V13-34d399?style=flat-square" />
    <a href="LICENSE">
      <img alt="License GPL-3.0" src="https://img.shields.io/badge/license-GPL--3.0-blue?style=flat-square" />
    </a>
  </p>

  <p>
    <a href="#highlights">Highlights</a> ·
    <a href="#visual-tour">Screenshots</a> ·
    <a href="#whats-new-in-v0485">What's New</a> ·
    <a href="#architecture">Architecture</a> ·
    <a href="#installation--quick-start">Quick Start</a> ·
    <a href="#cli-reference">CLI Reference</a> ·
    <a href="#security--governance">Security</a>
  </p>
</div>

<br />

<div align="center">
  <img src="docs/img/chat.png" alt="Zerith Desktop v0.5.9 — Chronological Chat, Unified Sidebar, Workspace Breadcrumb and Floating Composer" width="100%" />
  <br />
  <sub><strong>Zerith Desktop (1440×900)</strong> — Chronological action segments interleaved with Markdown responses, unified left navigation, workspace breadcrumb, and floating composer.</sub>
</div>

---

## Zerith Mobile (iOS)

O agente do Zerith agora cabe no bolso: **app iOS nativo** (SwiftUI + WKWebView
com UI móvel própria em React/TS), **backend Rust no PC** (`zerith mobile serve`)
e **gateway de nuvem** na sua VPS para conectar de qualquer lugar — sem abrir
porta em casa.

```powershell
.\target\debug\zerith.exe mobile serve   # PC: API local + conector HTTPS de saída
.\target\debug\zerith.exe mobile pair    # código + URL + deep link + QR Code
```

- Chat em streaming, sessões reais, ferramentas, **aprovações e perguntas do
  agente no iPhone**, cancelar turno, reconexão com replay de eventos.
- Mesmo contrato visual do Desktop (`DESIGN.md`): preto puro, acento
  monocromático, hairlines, cor só para estado/chat, marca Z monocromática,
  chat no padrão Abyss e Ajustes no padrão OpenHuman; ver
  [`docs/mobile-design.md`](docs/mobile-design.md).
- Pareamento por QR/deep link `zerith://pair?…` ou código de uso único; token
  do dispositivo no Keychain e segredo do agente só no PC/VPS.
- Preview ao vivo: <http://127.0.0.1:8795/?demo=1> · capturas em
  [`apps/ios/web/previews/`](apps/ios/web/previews/).
- IPA **não assinado** gerado no GitHub Actions (`iOS — IPA não assinado +
  screenshots`) para você aplicar seu certificado; passo a passo em
  [`docs/mobile.md`](docs/mobile.md) e [`apps/ios/README.md`](apps/ios/README.md).
- Contrato HTTP/SSE: [`docs/mobile-protocol.md`](docs/mobile-protocol.md).

---

## Highlights

<table>
  <tr>
    <td width="50%" valign="top">
      <h3>Native Rust Speed &amp; Clean Workbench UI</h3>
      Pure <strong>15-crate Rust workspace</strong> compiled into a fast single CLI binary (<code>zerith</code>) and a lightweight <strong>Tauri 2</strong> desktop app (<code>zerith-desktop</code>) — zero Electron or background Node runtimes.<br /><br />
      <ul>
        <li><strong>Chronological Transcript:</strong> Alternating work drawers &amp; prose blocks show exact execution order.</li>
        <li><strong>24-bit TrueColor CLI:</strong> Vertical tool rails, rounded REPL cards, wrapped approval boxes, and automatic <code>NO_COLOR</code> fallback.</li>
        <li><strong>Ed25519 Self-Updater:</strong> Signed updates across Desktop (<code>NSIS</code>) and CLI (<code>zerith update</code>).</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>4-Arm Hybrid Memory &amp; Living Pages</h3>
      Persistent scoped memory stored in transactional <strong>SQLite (<code>V13</code>)</strong> with deterministic retrieval and O(1) synthesized context.<br /><br />
      <ul>
        <li><strong>4-Arm Recall + RRF Fusion:</strong> FTS5 BM25 + pure-Rust <code>pg_trgm</code> trigram + temporal decay + 1-hop entity graph.</li>
        <li><strong>Living Memory Pages:</strong> Curated scope profiles (<code>zerith memory pages</code> &amp; Desktop UI) injected at turn start with zero search latency.</li>
        <li><strong>Proof Counts &amp; Redaction:</strong> Reinforcement tracking (<code>proof_count</code>), timestamps (<code>occurred_at</code>), and secret scrubbing before storage.</li>
      </ul>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h3>Strict Orchestrator, Bots &amp; Pure-SVG Workflows</h3>
      Separate planning from execution and automate recurring tasks with zero third-party graph dependencies.<br /><br />
      <ul>
        <li><strong>Dual Brain + Executor Routing:</strong> Restrict the Brain model to planning &amp; delegation while subagents run code, shell, and SSH tools.</li>
        <li><strong>Specialist Bots Roster:</strong> Dedicated views and threads for <code>@noc-engineer</code>, <code>@workflow-architect</code>, <code>@finance-analyst</code>, and custom bots.</li>
        <li><strong>13-Block Visual Studio:</strong> Cron, Webhook (<code>127.0.0.1:47891</code>), SSH, AI Loop, HTTP, Condition, ForEach Loop, Mock Pins, and 8 delivery channels.</li>
      </ul>
    </td>
    <td width="50%" valign="top">
      <h3>Engineering &amp; Network Consulting Suite</h3>
      Built for production codebases and live telecom/ISP infrastructure.<br /><br />
      <ul>
        <li><strong>Code Intelligence:</strong> <code>ripgrep</code> fast search, transactional <code>multi_edit</code>, stdio LSP diagnostics/definitions, isolated subagent copies (with or without Git) merged back &amp; turn <code>rewind</code>.</li>
        <li><strong>Live PTY &amp; Bastion SSH/Telnet:</strong> ConPTY/PTY strips, auto-paging (<code>--More--</code>), legacy SSH support, and OS-keyring credentials.</li>
        <li><strong>Red-Flag Safety:</strong> Platform-aware gating prevents destructive router/OLT commands without explicit approval.</li>
      </ul>
    </td>
  </tr>
</table>

---

## Visual Tour

<table>
  <tr>
    <td width="50%" valign="top">
      <strong>24-bit TrueColor Terminal UI (<code>zerith repl</code> / <code>zerith chat</code>)</strong><br />
      <sub>Monochrome obsidian palette with surgical blue/emerald/amber accents, vertical action rails, wrapped approval prompts, and compact turn metrics.</sub>
      <br /><br />
      <img src="docs/img/cli.png" alt="Zerith CLI TrueColor Terminal Preview" />
    </td>
    <td width="50%" valign="top">
      <strong>Hybrid Memory &amp; Living Pages</strong><br />
      <sub>Inspect scoped facts, semantic scores, and synthesized living Markdown profiles (<code>user:local</code> / workspace) injected in O(1).</sub>
      <br /><br />
      <img src="docs/img/memory.png" alt="Zerith Hybrid Memory and Living Pages Panel" />
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <strong>Pure-SVG Visual Workflows Studio</strong><br />
      <sub>Infinite pan/zoom canvas, live run telemetry, block inspector, mock pins, minimap, auto-arrange, and 8 delivery channels (WhatsApp, Telegram, Discord, Slack, Webhooks).</sub>
      <br /><br />
      <img src="docs/img/workflows.png" alt="Zerith Pure-SVG Visual Workflows Studio" />
    </td>
    <td width="50%" valign="top">
      <strong>Multi-Model Routing, Combos &amp; Failover</strong><br />
      <sub>Route Main (Brain), Subagents, Explore, Plan, and Compact roles independently across OpenAI, Anthropic, Codex, DeepSeek, Gemini, OpenRouter, Ollama, and custom endpoints.</sub>
      <br /><br />
      <img src="docs/img/routing.png" alt="Zerith Multi-Model Routing Tree" />
    </td>
  </tr>
</table>

---

## What's New in `v0.5.9`

- **Fast Voice Concierge & Natural Spoken Replies (`zerith-mobile`, `apps/ios` v1.5.0):** Added `POST /v1/voice/concierge` (auto-picks Groq `llama-3.1-8b-instant`, OpenCode Go `deepseek-v4.1-flash`, or OpenRouter `gemini-2.5-flash-lite`) so casual speech gets an instant reply and technical commands get an immediate human acknowledgment while the full Zerith agent runs in parallel, then summarizing technical replies into 1–3 natural spoken Portuguese sentences.
- **Unlimited Free Edge Neural `pt-BR` & Groq Whisper STT (`zerith-mobile`):** Automatically defaults iOS voice to `edge:pt-BR-FranciscaNeural` when `edge-tts` is installed on the PC, and adds free `groq:whisper-large-v3-turbo` STT with ISP/network prompt boosting (`ONT`, `OLT`, `GPON`, `PPPoE`, `VLAN`, `Parks`, `MikroTik`, etc.).
- **Singleton Voice Session & No Duplicate `"Voz"` Chats (`zerith-sessions`, `apps/ios`):** `ensure_tagged_session` now adopts the newest untagged legacy `"Voz"` session instead of inserting duplicates, and iOS `VoiceController` persists `voiceSessionId` in `localStorage`, locks concurrent calls, and searches existing `"Voz"` sessions before ever creating one.
- **Fluid Voice Capture & Hold-to-Talk (`apps/ios` v1.5.0):** Adaptive noise-floor VAD with `1.45s` silence auto-send, segment accumulation, phonetic `pt-BR` network-term normalization, single-engine WAV recording, `6s` startup silence timeout, `40s` cap, and Push-to-Talk hold gesture on the Metal orb.

### Previous (`v0.5.8`)

- **Auto-Compaction Anti-Thrashing Fix (`zerith-runtime`):** Imported sessions (Hermes/Claude Code/Codex) now use `imported_compact_tokens` only until Zerith writes its first summary, then transition to the standard `comfort_tokens` cap (`200k`). Added an anti-thrashing guard in `compaction_needed` so an already-summarized session inside the model's real window skips synchronous re-compaction when the planned span would reclaim less than `max(line/4, 4,000)` tokens.

### Previous (`v0.5.7`)

- **iOS `v0.3.0` — Metal Orb, 3-Band Audio, Hands-Free Continuous Mode & Version Watermark (`apps/ios`):** Added runtime-compiled Metal shader orb (`MetalVoiceOrb.swift`, zero dependencies, automatic `Canvas` fallback), `vDSP` 3-band audio reactivity (bass/mid/treble), dynamic inventory terms injected into `SFSpeechRecognizer.contextualStrings`, hands-free **Modo contínuo** toggle in both Settings and fullscreen Voice Mode, subtle permanent bottom-right version watermark (`v0.3.0`), and automatic ESign/AltStore source JSON (`apps/ios/source.json` + `update_source.py`).
- **Unlimited Free Edge Neural `pt-BR` TTS on PC (`zerith-mobile`):** Added `edge:pt-BR-FranciscaNeural` and `edge:pt-BR-AntonioNeural` voices executed locally via `edge-tts` (no OpenRouter API key, no rate limits, safe argv invocation, temp file cleanup) and exposed `edgeTtsAvailable` in `/v1/voice/models`.

### Previous (`v0.5.6`)

- **iOS Voice Mode Redesign & Fixes (`apps/ios`):** Redesigned the floating voice trigger into a living obsidian-glass orb with animated waveform bars (no generic mic icon) and upgraded the fullscreen Voice Mode with an ambient phase-reactive backdrop, volumetric `.plusLighter` plasma orb, expanding ripples, 5-bar waveform visualizer, and frosted glass dock. Fixed Voice Settings CSS classes and picker sheet layout, defaulted TTS to `local:ios-speech` while batching OpenRouter `:free` chunks to prevent 429 rate limits (with automatic local fallback), enabled Apple's full cloud `pt-BR` recognizer with ISP contextual terms and `1.65s` silence timeout, and kept `AVAudioSession` consistently in `.playAndRecord` with speaker override to fix silent playback on real iPhones.
- **Desktop QR Connected Animation & Paired Devices List (`gateway`, `zerith-mobile`, `zerith-desktop`):** Added `GET /agent/devices` and `GET /v1/paired-devices` (returning public metadata only) with 2s polling while the QR code is open, transitioning smoothly to an animated green pulse checkmark when the phone pairs and showing the paired devices list directly under **Ajustes → Dispositivos**.

### Previous (`v0.5.5`)

- **Live API Model Display Names (`zerith-providers`, `zerith-desktop`):** Preserves `name`/`display_name` returned alongside `id` by OpenAI-compatible `/models` endpoints (such as OpenCode Go returning `DeepSeek V4.1 Flash 1214` for `deepseek-v4.1-flash`) and prefers those live names over static catalog guesses in Accounts and model pickers.
- **Persistent Permission Mode (`zerith-desktop`):** Remembers the user's selected permission mode (`Padrão`, `Aceitar edições`, `Plano`, `Bypass`) across app restarts via `zerith.mode` in `localStorage`, while keeping backend `event.mode` updates temporary so agent-entered `plan` mode never overwrites the saved preference.

### Previous (`v0.5.4`)

- **Desktop `Dispositivos` Tab & In-App QR Pairing (`zerith-desktop`, `zerith-mobile`):** Added **Ajustes → Dispositivos** to configure `<root>/mobile.toml` (keeping the agent token masked and preserved when blank), start/stop the embedded `zerith-mobile` server and gateway connector directly from the Desktop (or detect an external `zerith mobile serve` process), view live connector status, and generate crisp self-contained SVG QR codes (`qr_svg` via `qrcode`) with copyable `XXXX-XXXX` pairing codes and `zerith://pair?d=...` deep links.
- **Secret Scanning Fix (`zerith-security`):** Split the fake AWS documentation example string in `gitleaks_tokens_and_pve_headers_are_redacted` dynamically so GitHub secret scanning no longer flags the unit test.

### Previous (`v0.5.3`)

- **iOS Floating Voice Mode & OpenRouter Neural TTS/STT (`apps/ios`, `zerith-mobile`, `zerith-sessions`):** Added a native SwiftUI floating draggable voice orb and fullscreen voice overlay (`VoiceOrbView`, `VoiceEngine`, `Canvas`/`TimelineView`) with live `AVAudioEngine` + `SFSpeechRecognizer` (`pt-BR`, on-device when available), RMS reactivity, simple silence VAD, barge-in interruption, and background mic stop; added singleton `"Voz"` session persistence (`source_profile = "voice"`, `ensure_tagged_session`) with voice-concise `AgentDef` instructions while keeping full memory, skills, tools, and approvals intact; added PC-side OpenRouter routes (`GET /v1/voice/models`, `POST /v1/voice/tts`, `POST /v1/voice/stt` — API key never leaves the PC) with `AVAudioPlayer` playback and automatic fallback to native iOS `AVSpeechSynthesizer`; added a **Modo de Voz** Settings section showing explicit **`GRÁTIS`** / **`PAGO`** / **`OFFLINE`** badges and OpenRouter pricing (defaulting to free `fish-audio/s3-pro:free` TTS and free local `SFSpeechRecognizer` STT); and added explicit voice approvals for non-destructive actions while requiring touch confirmation for destructive operations.

### Previous (`v0.5.2`)

- **Memory Pages, Skill Telemetry & Entity Guidance (`zerith-memory`, `zerith-skills`, `zerith-tools`, `zerith-runtime`, `zerith-desktop`):** Auto-refreshes dirty memory pages on recall (`refresh_dirty_pages`), builds `client-<slug>` entity pages (`ensure_entity_page`) for network inventory clients with ≥ 3 active facts, injects matching client pages first with line-boundary clipping (`pages_cap` up to `3,000` chars), records skill `use_count`/`last_used_at`, adds optional `category` on `create_skill`, and improves extraction prompt guidance (entity facts in `user:local` + bilingual skill descriptions).
- **Backend Engineering for Rust, Go & Python (`zerith-dev`, `zerith-tools`, `zerith-runtime`):** Added `rust-backend-service` (Axum 0.8, Tokio, Tower, SQLx) and `python-backend-service` (FastAPI, Pydantic v2, lifespan, `Annotated`/`Depends`, async rules) skills; expanded `postcheck.rs` with stable Python Ruff rules (`B006,E722,ASYNC210,ASYNC220,ASYNC230,S110,S113`), Go timeout checks (`http.Get`/`DefaultClient`, multiline `&http.Server{}` without `ReadHeaderTimeout`), and Rust resilience checks (`reqwest::Client::new()`, blocking `std::thread::sleep`/`std::fs::` inside `async fn`, `.unwrap()` outside tests); extended `verify.rs` with `cargo audit`, `cargo deny check`, `govulncheck`, `staticcheck`, `gosec`, `basedpyright`, `bandit`, and `pip-audit`.
- **Frontend Engineering for Next.js, Vue 3 & Tauri v2 (`zerith-dev`, `zerith-tools`, `zerith-runtime`):** Added `frontend-engineering` skill covering Next.js App Router, Vue 3 Composition API, and Tauri v2 capabilities/CSP/`withGlobalTauri: false`/IPC security; extended `postcheck.rs` to scan `.vue`, `.svelte`, and `tauri.conf.json` (`v-html`, `localStorage`/`sessionStorage` secrets, `target="_blank"` without `noopener`, `<img>` without `alt`, clickable `<div>`/`<span>` without `role`/`tabIndex`, `csp: null`, `withGlobalTauri: true`); extended `verify.rs` with `biome check`, `eslint`, `playwright test`, `next build`, `vue-tsc`, `svelte-check`, `{pm} audit`, and `tauri build`.
- **CVE Research Skill & Multi-Ecosystem Scanners (`zerith-dev`, `zerith-runtime`):** Added `cve-lookup` skill covering exact lockfile resolution, deterministic scanners (`osv-scanner`, `trivy fs`, `cargo audit`, `govulncheck`, `pip-audit`, `npm`/`pnpm audit`), API lookup order (`OSV.dev` → `GHSA` → `NVD 2.0` → `CISA KEV` / `EPSS`), alias deduplication, reachability checks, and risk prioritization; added `osv-scanner` and `trivy fs` project verification commands to `verify.rs`.

### Previous (`v0.5.1`)

- **AppSec Defaults, Reviewer Checklist & Post-Write Security Scan (`zerith-core`, `zerith-security`, `zerith-tools`, `zerith-runtime`):** Added concise secure-coding defaults (parameterized queries, fail-closed authn/authz & IDOR checks, strong hashing/CSPRNG, no hardcoded secrets/fallbacks or TLS/CORS bypasses, and negative security tests) to the base system prompt and subagent prompts; added a dedicated **Segurança (AppSec)** section to `/review`, `review` subagent, and `zerith-dev` review skills; enabled `ruff` security rules (`S102,S301,S307,S501,S506,S602,S608,S701`) and a native zero-dependency delta security scanner in `postcheck.rs` covering hardcoded keys/PEMs, XSS, command injection, unsafe deserialization, SQLi interpolation, TLS bypass, secret fallbacks, and wildcard CORS with credentials.
- **Memory Recall & Learned Skills Utilization (`zerith-core`, `zerith-memory`, `zerith-runtime`, `zerith-desktop`):** Prioritized confirmed rules → query-matched hits → inferred rules → profile preferences so inferred instructions can no longer starve client/device access facts; raised default memory budget to `10,000` chars (`REMINDER_MAX_CHARS = 16,000`, `MEMORY_HITS = 24`); included non-imported inferred preferences after confirmed ones in the user profile; raised `SKILLS_FULL_CHARS` (`12,000` → `20,000`) and description widths (`[120, 100, 80, 60, 40]`); auto-preloaded up to 1 strongly matching `ai-created:` skill (`<= 1400` chars) without inlining generic bundled skills; wired `memory`/`scope` into Desktop `/btw`; and added automatic migration of orphaned `scope = 'user'` rows to `user:local`.

### Previous (`v0.5.0`)

- **Zerith Mobile & iOS Companion App (`zerith-mobile`, `gateway`, `apps/ios`):** Introduced the native iOS app (SwiftUI + WKWebView with Desktop-parity obsidian UI), Rust loopback/gateway connector (`zerith mobile serve` / `zerith mobile pair`), and VPS relay gateway with QR/deep-link pairing, Face ID / auto-lock grace timeout, Keychain-only token storage, strict CSP & bridge origin validation, NOC **"Investigar no chat"** handoff, and live plan quota visualization via `GET /v1/quotas`.
- **Gateway & Connector Latency Optimizations (`zerith-mobile`, `gateway`):** Added consecutive `delta`/`reasoning` coalescing in `EventOutbox` (`front_wait_coalesced`), lowered `ConnectorOptions::idle_pause_ms` from `40 ms` to `10 ms`, and enabled `TCP_NODELAY` on gateway HTTP JSON responses alongside SSE streams.
- **Desktop Window-Focus Session Sync (`zerith-desktop`):** Added a throttled (`2500 ms`) `focus` / `visibilitychange` refresh in `App.tsx` to sync sessions and idle chat transcripts altered via Mobile without idle CPU polling.
- **OAuth Token Expiry & Rate-Limit Quota Fixes (`zerith-providers`, `zerith-runtime`, `zerith-desktop`):** Extracted `exp` timestamps from Codex JWT credentials, added refresh fallback on expired external OAuth tokens with a single retry on `LoginLost`, cached quota lookups, and replaced red HTTP 429 rate-limit errors with a calm amber notice banner.

### Previous (`v0.4.100`)

- **OpenRouter 401 (`User not found.`) & Key Validation Fix (`zerith-core`, `zerith-providers`, `zerith-runtime`, `zerith-desktop`):** Normalized API keys on save and request send (trimming whitespace, stripping accidental `Bearer ` prefixes, and rejecting blank keys before dispatch), prioritized `OPENROUTER_API_KEY` for `openrouter` chat resolution instead of letting `ZERITH_API_KEY` leak across providers, fixed account fallback to the `openrouter` keyring entry when `api_key_ref` defaults to the account ID, deleted cleared media keys instead of storing `""`, and updated `Client::probe()` for OpenRouter to verify `GET /key` before listing public `/models`.

### Previous (`v0.4.99`)

- **Cross-Platform Release & CI Fix (`ubuntu-latest` / `macos-latest`):** Moved pure-Rust network dependencies (`pcap-parser`, `etherparse`, `x509-parser`, `tokio-rustls`, `rustls`, `webpki-roots`, `ipnet`) from `[target.'cfg(windows)'.dependencies]` to shared `[dependencies]` in `zerith-tools`, and added `clang_rt.osx` linking in `zerith-memory/build.rs` so macOS ARM64 thin-LTO builds resolve CoreML symbols cleanly.

### Previous (`v0.4.98`)

- **UTF-8 Safety in Temporal Memory Queries (`zerith-memory`):** Fixed a panic in `parse_explicit_iso_date` when user prompts contain un-folded multi-byte UTF-8 characters (such as em-dash `—` or emojis) by scanning raw ASCII byte slices directly without `&str` slicing.

### Previous (`v0.4.97`)

- **Native `.docx` Reading in `read_file`:** Reads Microsoft Word (`.docx`) paragraphs, headings, and tables directly as paginated Markdown without Python/COM dependencies (`zip` + `quick-xml`).
- **SSH Connection Pool + Multi-Hop `jump_host` in Workflows:** 90s TTL `russh` session multiplexing across probes/SFTP/shells in `zerith-tools` plus native multi-hop `direct-tcpip` jump execution in `zerith-workflows`.
- **Pure-Rust Packet & Security Inspection (`net_pcap`, `net_tls`, `net_ip_intel`):** Streaming `.pcap`/`.pcapng` analyzer with BGP/DNS/ICMP/TCP anomaly detection, TCP health (handshake and server response time, MSS, zero window, black-holed full segments) and PPPoE discovery/login, with a reading of what they point to (`pcap-parser` + `etherparse`), `rustls`/`x509-parser` TLS & chain inspection even for expired/self-signed certs, and offline `ipnet` + RDAP/ASN/RPKI queries.
- **Desktop Integration (`zerith-desktop`):** Fuzzy `@` file mention ranking wired to backend `nucleo-matcher`, fuzzy inventory search + live `Eventos NOC` (`net_events.jsonl`) tab with one-click chat investigation, and offline semantic memory status + backfill control.

### Previous (`v0.4.96`)

- **Pure-Rust Network Stack (`russh`, `russh-sftp`, `snmp2`, `hickory-resolver`, Win32 ICMP):** Replaced external `ssh`/`plink`/`SSH_ASKPASS`/`scp` and `net-snmp` CLI subprocesses with native multi-hop SSH & `jump_host` sessions, chunked SFTP transfers in `net_transfer`, persistent local SSH port forwarding (`net_tunnel`), native SNMPv3/v2c (`snmp2`), pure-Rust async DNS diagnostics with DoH/DoT & propagation `compare` (`net_dns`), and native Win32 ICMP ping, p95 RTT, DF=1 Path MTU, MTR-style hop traceroute & multi-host parallel sweep (`net_path`).
- **5th Offline Semantic Memory Arm (`sqlite-vec` + `fastembed`):** Added local multilingual embedding + cross-encoder reranking alongside FTS5 BM25, trigram, temporal decay, and 1-hop graph recall (with `zerith memory semantic-status` and `semantic-init`).
- **Native Spreadsheets in `read_file` (`calamine`):** Reads `.xlsx`, `.xls`, `.xlsb`, `.xlsm`, and `.ods` spreadsheets directly as paginated Markdown tables (`sheet`, `offset`, `limit`).
- **Helix-Style Fuzzy Matching (`nucleo-matcher`):** Shared Smith-Waterman fuzzy ranking across Desktop `@` file mentions (`workspace_files`), `glob(fuzzy=...)`, and inventory typo suggestions.
- **Real-Time Syslog & SNMP Trap Daemon (`zerith daemon`):** Optional `--syslog-bind` (UDP 514) and `--trap-bind` (UDP 162) listeners with NOC critical alert classification, redacted `net_events.jsonl` logging, 60s deduplication cooldown, and Telegram alert dispatch.

### Previous (`v0.4.95`)

- **`jump_host` Inventory Reachability Probes (`zerith-desktop` + `zerith-tools`):** Fixed `probe_via_ssh_jump` to separate custom `:port` into `-p <port>` (instead of passing an invalid `host:port` positional destination to `ssh -W`) and authenticate password-protected jump hosts via `SSH_ASKPASS` (`AskPassScript` + `resolve_jump_password`), so devices reached through non-standard-port or passworded jump hosts accurately report online.

### Previous (`v0.4.94`)

- **Two-Step `jump_host` + Target Password Auth in `net_connect` (`zerith-tools`):** Automatically resolves the jump host's credential (`secret_ref` / client profile) from inventory/vault, scrubs it from outputs, and answers both the jump host and target device SSH password prompts in sequence (while keeping SSH-key jump hosts and single-prompt logins seamless).

### Previous (`v0.4.93`)

- **`desktop_inspect` Upgrades (`zerith-tools`):** Added background window-relative `click(x, y)` and `scroll` (`WM_MOUSEWHEEL`) without stealing focus, automatic `ScrollIntoView` for off-screen controls, toggleable `Expand`/`Collapse`, empty-tree-only UIA retries, instant first pass in `wait`, `interactive_only` & `filter` options on `read`, `read_after: true` on `click`/`type`/`scroll`, and 30-shot PNG rotation in `desktop/shots/`.
- **Content-Hash Stale-Read Checks & Post-`shell` Reminders (`zerith-tools` + `zerith-runtime`):** `ReadStamp` tracks `(mtime, FNV-1a content hash)` to prevent false stale-file blocks when bytes didn't change, appends proactive stale-file alerts after mutable `shell` commands, and reinforces `read_file` / `multi_edit` guidance.

### Previous (`v0.4.92`)

- **Antigravity-Style `ask_user` Card & Custom Free-Text Replies:** Interactive question cards redesigned with hairline header/body/footer anatomy, numbered `1..N` keycaps with keyboard shortcuts, multi-question progress pill, an inline **Other / Outra resposta** free-text option (compatible with single & multi-select), direct composer-to-question routing, and reinforced runtime prompt handling.
- **High-Throughput `shell` & Unix Process-Group Termination (`zerith-tools` + `zerith-security`):** `Condvar`-driven stdout/stderr pipe drain wakeups (removing 20 ms polling loops and fixed 150 ms teardown sleeps), silent-window prompt detection deduplication scanning only the trailing `<= 2 KB` slice, post-kill descendant pipe draining, and direct POSIX `kill(-pid, 9)` FFI on Unix instead of spawning `/bin/kill`.
- **No Flashing Windows Consoles:** Added `CREATE_NO_WINDOW` across background subprocesses (`hooks`, `git worktree`, `icacls`, network diagnostics, `remote`, `net_snmp`, `browser` extraction, and `tasklist`) so Desktop sessions never flash transient `cmd.exe` windows.
- **Faster File Search & Pooled HTTP Web Tools:** `rg --files` acceleration in `glob`, bounded `list_dir` entry sorting, pooled `ureq::Agent` clients for HTTP fetches, and bounded TTL/LRU caching for public `web_fetch` pages.
- **Faster Code Writing & Merge Fallback (`v0.4.91`):** Parallel `DisjointFile` edits, warm LSP `postcheck` fast-path, streaming >10 MB `read_file`, 4-arm hybrid memory + Living Pages (`SQLite V13`), TrueColor CLI `ui.rs`, and chronological Desktop UI.

- **Faster Code Writing & Merge Fallback:** Parallel execution (`DisjointFile`) for `write_file`/`edit_file`/`multi_edit` across distinct files, skipping redundant CLI `postcheck` subprocesses when a warm LSP session is already active, and fail-open `routing.apply_model` fallback in `edit_file` with anti-truncation guardrails.
- **Streaming File I/O & Stability:** Streaming line/tail reader in `read_file` for files over 10 MB, UTF-16 LE/BE BOM decoding, automatic CRLF & UTF-8 BOM preservation plus fast directory guards in `write_file`, size bounds for `ast_grep` (4 MB), RepoMap `ts_syms` (2 MB) and `/review` untracked prefixes, and an LRU encoded image cache in `zerith-providers`.
- **Core & Runtime Hardening:** Per-turn REPL `Ctrl+C` cancellation, history-windowed local image attachments, full tool-loop parity (`complete_agent_loop`) in daemon/HTTP server workflows, Unix hook process-group termination, indexed memory curation, DP `O(P × T)` security `glob_match`, `execute_code` external taint propagation, bounded `ApprovalGate` orphan cache, and `${CLAUDE_PLUGIN_ROOT}` `env` passthrough for plugin MCP servers.
- **Tools Reliability:** VT100 column-0 carriage-return collapsing in terminal capture, `.`/`..` URL normalization in web page fetching, partial LRU eviction in the RepoMap cache, reboot-safe wall-clock terminal session persistence, and Python `py_compile` caret column extraction.

- **Antigravity-Style Desktop Shell & Chronological Chat:** Redesigned `1440×900` dark/light UI with unified left sidebar navigation (`Chat | Bots | Workflows | Inventory`), minimal titlebar, workspace breadcrumb, collapsed inspector by default, inline `Changes` review pill, and strictly chronological `WorkSegment` + `ProseSegment` turn rendering.
- **24-bit TrueColor CLI (`zerith-cli`):** New `ui.rs` terminal formatter featuring vertical tool rails, aligned rounded REPL session cards, wrapped approval boxes, grouped help, turn stats footer, `zerith ui-preview`, and `NO_COLOR`/non-TTY plain fallback.
- **4-Arm Hybrid Memory & Living Pages (`zerith-memory` + `zerith-sessions` V13):**
  - Combines **FTS5 BM25**, pure-Rust **`pg_trgm` trigram similarity**, **exponential temporal decay**, and **1-hop entity/link graph propagation** via Reciprocal Rank Fusion (`fusion.rs`).
  - Adds **Living Memory Pages** (`MemoryPage` table, CLI `zerith memory pages list|show|refresh`, and Desktop editor) for zero-latency O(1) context injection, alongside `proof_count` reinforcement, `occurred_at` parsing, secret redaction (`remember_redacted`), and automated curation.
- **Zero-Runtime-Overhead Polish:** Clean TypeScript/Vite bundling and workspace-wide `clippy --all-targets -- -D warnings` compliance.

---

## Architecture

Zerith is organized across **15 cohesive Rust crates** plus a Tauri 2 + React 18/TypeScript frontend:

| Crate | Responsibility |
| --- | --- |
| `zerith-core` | App identity, OS `Paths`, layered TOML/env config (`accounts`, `routing`, `gateway`, `remote`, `token_saver`) with `tighten_only` project security, hooks, and OS keyring vault |
| `zerith-sessions` | Transactional SQLite ownership, versioned `V1–V13` migrations, sessions, messages, file/turn checkpoints (`rewind`), usage/cost telemetry, and cron `schedules` |
| `zerith-memory` | `MemoryBackend` & `SqliteMemory`: 4-arm hybrid recall (`BM25` + `trigram` + `temporal` + `graph` + `fusion`), `curate`, `remember_redacted`, and `MemoryPage` living models |
| `zerith-providers` | Multi-account LLM gateway (`openai`, `anthropic`, `deepseek`, `gemini`, `openrouter`, `ollama`, `lmstudio`, `codex`, `antigravity`, `muse`), prompt cache, failover & media APIs |
| `zerith-runtime` | Agent execution loop, O(1) living-page prompt injection, policy & approval middleware, network risk classifier, `RTK` token saver, smart compaction, and subagents in isolated copies of the folder, merged back with a three-way merge |
| `zerith-tools` | Tool registry & built-ins (`read_file`, `write_file`, `edit_file`, `multi_edit`, `grep`, `glob`, `shell`, `terminal_*`, `net_*`, `lsp_*`, `remote_shell`, `browser`, `web_*`) |
| `zerith-workflows` | Global SQLite DAG workflow engine (`workflows.db`), 5-field cron evaluator, webhook server, retry/mock pins, and multi-channel HTTP dispatcher |
| `zerith-skills` | `SKILL.md` parser/validator, static security risk scanner, GitHub skill installer with rollback, and bundled engineering/networking skills |
| `zerith-mcp` | Stdio & HTTP MCP client with warm registry cache, `@server:resource` mention expansion, and per-project trust approval |
| `zerith-plugins` | Plugin manifest loader (`plugin.json`), explicit trust workflow, hooks, and bundled agents/skills/MCP server definitions |
| `zerith-importers` | Read-only importers for Hermes (`state.db` / JSONL), Claude Code, and Codex sessions, credentials, skills, and MCP configs |
| `zerith-security` | Permission presets (`read-only`, `workspace-write`, `danger-full-access`), modes (`Default`, `AcceptEdits`, `Plan`, `DontAsk`, `Bypass`), shell AST checks & secret redaction |
| `zerith-update` | Signed release downloader & SHA-256 + Ed25519 verifier shared between CLI (`zerith update`) and Desktop auto-updater |
| `zerith-cli` | Single native `zerith` binary (24-bit TrueColor REPL, streaming `chat`, `-p` headless JSON, `memory pages`, `schedule`, `daemon`, `server`, `telegram`, `connect`, `remote`) |
| `zerith-desktop` | Tauri 2 + React 18/TypeScript workbench with chronological transcripts, pure-SVG Workflows Studio, Bot roster, Inventory view, PTY terminals, and zero-dep syntax highlighting |

Deep dives: [ARCHITECTURE.md](ARCHITECTURE.md) · [UPSTREAMS.md](UPSTREAMS.md) · [docs/agent-method.md](docs/agent-method.md)

---

## Installation & Quick Start

### Pre-built Binaries

Download portable CLI archives (**Windows**, **Linux**, **macOS**) or the Windows NSIS Desktop installer (`Zerith_<version>_x64-setup.exe` with `.sha256` + Ed25519 `.sig`) directly from **[GitHub Releases](https://github.com/Mistertelecom/zerith/releases)**.

Or upgrade an existing CLI install in place:

```bash
zerith update --check
zerith update
```

### Build from Source

Requirements: **Rust (stable)**, **Node.js 22+** (for `zerith-desktop`), and on Linux WebKitGTK/GTK packages (`libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev`).

```bash
# 1. Verify tests & lints across the 15-crate workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

# 2. Preview the TrueColor CLI UI & run diagnostics
cargo run -p zerith-cli -- ui-preview
cargo run -p zerith-cli -- doctor

# 3. Build & launch the Desktop workbench (Tauri 2)
cd crates/zerith-desktop/frontend && npm install && npm run build && cd ../../..
cargo run -p zerith-desktop
```

### Usage Examples

```bash
# Interactive TrueColor REPL with high reasoning effort
zerith repl --mode acceptEdits --effort high

# Inspect or refresh Living Memory Pages from the CLI
zerith memory pages list
zerith memory pages refresh user:local perfil --title "User Profile"

# Remote operations over SSH or inside a Docker container
zerith remote add core-lab ssh://ops@10.0.0.10:2222/srv/configs
zerith repl --remote core-lab

# Headless CI / scripting turn with strict JSON output
zerith -p "Audit open PR diff for race conditions" --output-format json --max-turns 8

# Zero-token cron monitoring (--no-agent) with Telegram failure alerts
zerith schedule add link-check --cron "*/5 * * * *" --command "ping -c 3 10.250.0.1" --no-agent
zerith daemon

# Fail-closed Telegram bot gateway (bot token stored in OS keyring)
zerith gateway telegram setup --token - --chats 123456789
zerith gateway telegram run
```

---

## CLI Reference

```text
zerith version | paths | doctor | update [--check] | policy [check <path>] | bench | backup | restore <file> | ui-preview
zerith session list|new|show|rename|scrub
zerith search <query> [--limit N] | export <session> [--format md|jsonl] [--out FILE]
zerith checkpoints <session> | rewind <session> [--turn N] [--code|--conversation|--both] [--purge]
zerith repl [--session <id>|--resume [id|name]|--continue] [--model M] [--mode MODE] [--effort off|low|medium|high|xhigh|max] [--remote <uri|alias>]
zerith chat [--session <id>|--resume [id|name]|--continue] [--fork] [--model M] [--remote <uri|alias>] [<prompt>]
zerith -p <prompt> | -p --goal <objective> [--output-format text|json|stream-json] [--model M] [--max-turns N] [--permission-mode MODE] ...
zerith memory remember|recall|list|edit|forget|curate|unarchive|export|import|pause|resume|status
zerith memory pages list [scope] | show <scope> <slug> | refresh <scope> <slug> [--title T] [--query Q]
zerith skills list|installed|catalog|install|update|remove|enable|disable|rollback|validate
zerith mcp list|add|remove|approve|tools|call | plugin list|show|install|enable|disable|trust|untrust|tools|remove
zerith providers | accounts | routing | usage | quota | tokensaver | media | login | secret | config
zerith schedule add|list|remove|toggle|run | daemon [--once] [--poll-secs N] | server init|token|serve
zerith gateway telegram setup|run | remote list|add|exec | connect <device> [--transport ssh|telnet|serial]
zerith plan run <file|-> [--agents N] [--model M] | plan list | agents list | tools [list|call]
zerith import detect | hermes [--all] | claude-code | codex | hermes-skills | mcp import-hermes
```

---

## Configuration & Environment Precedence

| Variable | Effect |
| --- | --- |
| `ZERITH_HOME` | Overrides the entire data directory (ideal for isolated tests & portable installs) |
| `ZERITH_PROVIDER` | Overrides active provider (`openai`, `anthropic`, `deepseek`, `gemini`, `openrouter`, `ollama`, `lmstudio`, `custom`) |
| `ZERITH_BASE_URL` | Overrides the provider endpoint URL |
| `ZERITH_API_KEY` | Explicit API key (otherwise resolved securely via OS keyring) |
| `ZERITH_MODEL` | Overrides the default main model |
| `ZERITH_ACCOUNT_ID` | Forces a specific gateway account ID |
| `ZERITH_SUBAGENT_MODEL` | Overrides `[routing] subagent_model` |
| `ZERITH_SUBAGENT_EFFORT` | Overrides `[routing] subagent_effort` for delegated subagents |
| `ZERITH_EFFORT` | Overrides `[routing] effort` (`off`, `low`, `medium`, `high`, `xhigh`, `max`) |
| `ZERITH_MODE` | Overrides default permission mode (`default`, `acceptEdits`, `plan`, `dontAsk`, `bypass`) |
| `ZERITH_USER` | Overrides the default `user:<id>` memory scope owner |
| `CLICOLOR_FORCE` / `NO_COLOR` | Forces 24-bit TrueColor ANSI output or disables color sequences in CLI output |

**Default Data Locations:**
- **Windows:** `%APPDATA%\Zerith`
- **macOS:** `~/Library/Application Support/Zerith`
- **Linux:** `$XDG_DATA_HOME/zerith` (fallback `~/.local/share/zerith`)

---

## Security & Governance

- **Zero Plaintext Secrets:** API keys, OAuth credentials, SSH device passwords, and bot tokens live exclusively inside the OS credential manager (`keyring` crate) and are redacted on errors/logs/memory writes (`zerith-security::redact` & `remember_redacted`).
- **Project-Layer Hardening (`tighten_only`):** Repository `.zerith/settings.toml` and `settings.local.toml` files can tighten permissions, **never** widen `allow` rules or override `providers`, `accounts`, `gateway`, `[remote.targets]`, `hooks`, or `media`.
- **Fail-Closed Automation:** Headless runs (`-p`), scheduled cron agent jobs (`daemon`), Telegram `allowed_chats` checks, and dangerous network CLI commands require explicit configuration or interactive confirmation before running.

See [SECURITY.md](SECURITY.md) and [docs/permissions.md](docs/permissions.md) for the full security model.

---

## Documentation Index

- [Architecture](ARCHITECTURE.md) · [Agent Method](docs/agent-method.md) · [Upstream Attribution](UPSTREAMS.md)
- [Providers & Gateway](docs/providers.md) · [Permissions](docs/permissions.md) · [Sandbox](docs/sandbox.md) · [Settings](docs/settings.md)
- [Checkpoints & Rewind](docs/checkpoints.md) · [Memory](docs/memory.md) · [Skills](docs/skills.md) · [MCP](docs/mcp.md) · [Plugins](docs/plugins.md) · [Hooks](docs/hooks.md)
- [Workflows Server](docs/servidor.md) · [Media Generation](docs/media.md) · [Hermes Import](docs/hermes-import.md) · [Release & Verification](docs/release.md)

<details>
<summary>Windows MSVC dev-profile note</summary>

`Cargo.toml` sets `[profile.dev] debug = false` because older MSVC toolsets reject `/Z7` (`cl.exe D8050`) when compiling bundled SQLite. Release builds and all functionality are unaffected; you can remove that setting if using a newer MSVC toolchain.

</details>
