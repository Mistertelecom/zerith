---
name: frontend-engineering
description: >
  Use when building, reviewing or fixing frontend apps in Next.js (App Router), Vue 3, TypeScript,
  or Tauri v2 desktop apps: Server vs Client boundaries, eliminating request waterfalls, bundle size,
  Vue Composition API reactivity, Tauri v2 capabilities/CSP/IPC security, safe storage, accessibility,
  and Biome/ESLint/vue-tsc/Playwright verification.
  Use ao criar, revisar ou corrigir frontends em Next.js, Vue 3, TypeScript ou Tauri v2: Server vs
  Client Components, eliminação de waterfalls, bundle, reatividade Vue, segurança IPC/CSP/capabilities
  no Tauri v2, armazenamento seguro e acessibilidade.
  Triggers: nextjs, next.js, react, vue, vue3, nuxt, tauri, tauri v2, tauri.conf.json, capabilities,
  invoke, tsx, typescript, vite, vue-tsc, biome, eslint, playwright, hydration, useState, ref, computed.
category: software-development
---

# Engenharia de Frontend (Next.js, Vue 3 e Tauri v2)

*(Complementa `gui-engineering` e `frontend-design`: elas cuidam de visual e auditoria de layout; esta cuida de arquitetura, performance, estado, acessibilidade e segurança — especialmente Tauri v2.)*

## 1. Next.js (App Router) e React
- **Server Components por padrão**: mantenha páginas, layouts e fetches iniciais no servidor; use `"use client"` apenas em folhas interativas (formulários, menus, gráficos) para não inflar o bundle JS.
- **Sem waterfalls**: dispare buscas independentes em paralelo com `Promise.all` / `Promise.allSettled` em vez de `await` sequencial.
- **Bundle enxuto**: lazy-load (`next/dynamic`) para componentes pesados exclusivos do cliente (editores, mapas, gráficos).
- **Estado e re-renders**: inicialização preguiçosa `useState(() => parseLocal())`, estado próximo de onde é usado (sem jogar tudo em Context global), e `key` estável (ID real, não índice do array em listas dinâmicas).
- **Fronteira servidor/cliente**: nunca importe segredos ou código de banco em Client Components; prefixo `NEXT_PUBLIC_` é público. Em Route Handlers e Server Actions, **valide entrada (ex.: Zod) e sessão/autorização** antes de agir.
- **Fetch resiliente**: verifique `res.ok`, use `AbortController` em buscas canceláveis e trate erro, vazio e loading.

## 2. Vue 3 (Composition API)
- Prefira `<script setup lang="ts">`, props tipadas (`defineProps<Props>()`) e emits tipados (`defineEmits<{ ... }>()`).
- **Reatividade correta**: use `computed` para estado derivado (em vez de `watch` sincronizando cópia de estado); evite desestruturar `props`/`reactive` sem `toRefs` ou getter.
- **Limpeza**: cancele timers, listeners e `AbortController` em `onBeforeUnmount` / `onScopeDispose`.
- **Chaves e templates**: `:key` estável em `v-for`; nunca misture `v-if` e `v-for` no mesmo elemento.
- **Segurança em templates**: evite `v-html` com dado externo/usuário; se indispensável, sanitize antes com `DOMPurify`.

## 3. Tauri v2 (Desktop + Rust IPC)
- **Capabilities mínimas** (`src-tauri/capabilities/*.json`): libere só as permissões exatas por janela (`windows: ["main"]`) — lembre que múltiplas capabilities na mesma janela se **somam**.
- **CSP obrigatória** em `tauri.conf.json`: nunca deixe `"csp": null` em produção; inclua `connect-src ipc: http://ipc.localhost` e restrinja origens remotas.
- **`withGlobalTauri: false`**: importe explicitamente `@tauri-apps/api/core` (`invoke`) em vez de expor `window.__TAURI__` globalmente para qualquer script.
- **IPC é fronteira não confiável**: todo comando `#[tauri::command]` no Rust valida tipos, limites, URLs e caminhos (evite path traversal / `fs` sem escopo); não confie apenas na validação do frontend.
- **Segredos**: nunca grave token/JWT/chave em `localStorage` nem em `src/` do bundle — guarde no lado Rust / keychain do SO (ou cookie `HttpOnly` quando falar com backend web).
- **Comandos longos / I/O no Rust**: não bloqueie a thread de UI nem o runtime async (use `spawn_blocking` ou `tokio::fs` — veja `rust-backend-service`).

## 4. Acessibilidade, segurança e verificação
- Botões reais (`<button type="button">`) para ações (não `<div onClick>`/`@click` sem `role`/`tabIndex`/teclado), `<img alt="...">`, `<label>` em inputs e `rel="noopener noreferrer"` em `target="_blank"`.
- **Web**: nunca salve `token`/`jwt`/`secret` em `localStorage`/`sessionStorage` (exposto a XSS); prefira cookie `HttpOnly; Secure; SameSite`.
- **Sem erros de tipo/lint antes de concluir**:
  - Next.js: `npx tsc --noEmit`, `biome check` / `eslint`, `next build`, `npm audit` (ou `pnpm audit`).
  - Vue: `npx vue-tsc --noEmit`, `biome check` / `eslint`, `vite build`.
  - Tauri v2: além do frontend, `cargo clippy --all-targets -- -D warnings` e `cargo test` em `src-tauri/`.
  - Fluxo crítico: `npx playwright test` quando houver suíte E2E.
