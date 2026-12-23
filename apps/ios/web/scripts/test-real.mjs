#!/usr/bin/env node
/**
 * Teste de integração do GatewayClient REAL contra o mock HTTP/SSE local
 * (`scripts/mock-gateway.mjs`), sem backend Rust. Valida:
 *  - pareamento (pair_invalid → sucesso), armazenamento do token, Bearer;
 *  - home/lista/sessões reais, chat com histórico;
 *  - SSE via fetch+ReadableStream com Authorization → aprovação → continuação → done;
 *  - negação de aprovação; ask_user; cancelamento; steer; falha + retry;
 *  - reconexão com after/Last-Event-ID sem duplicar texto;
 *  - fallback GET /v1/turns/:id quando o stream responde 404 stream_not_found;
 *  - nova conversa (create + turn), PATCH (título/modelo), DELETE;
 *  - PC offline (cache + banner / estado de erro + retry), 401 unauthorized → onboarding.
 *
 * Uso: node scripts/test-real.mjs [--base http://127.0.0.1:8795] [--headed]
 */
import path from 'node:path';
import fs from 'node:fs';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright-core';
import { createMockGateway, MOCK_PAIR_CODE, MOCK_TOKEN, MOCK_PORT } from './mock-gateway.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(__dirname, '..');
const args = process.argv.slice(2);
const arg = (n, d) => {
  const i = args.indexOf(`--${n}`);
  return i !== -1 && args[i + 1] ? args[i + 1] : d;
};
const BASE = arg('base', 'http://127.0.0.1:8795').replace(/\/+$/, '');
const EDGE = process.env.EDGE_PATH || 'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe';
const SCREEN_DIR = path.join(ROOT, 'previews', 'real');
fs.mkdirSync(SCREEN_DIR, { recursive: true });

const passed = [];
const failed = [];
const consoleErrors = [];
const pageErrors = [];
let stepIndex = 0;

function assert(cond, msg) {
  if (!cond) throw new Error(msg || 'assertion failed');
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const mock = await createMockGateway({ port: MOCK_PORT });
console.log(`\nZerith REAL-client E2E — mock em ${mock.url} · app em ${BASE}\n`);

const browser = await chromium.launch({
  executablePath: EDGE,
  headless: args.includes('--headed') ? false : true,
  args: ['--disable-gpu', '--hide-scrollbars', '--force-color-profile=srgb'],
});
const ctx = await browser.newContext({
  viewport: { width: 390, height: 844 },
  deviceScaleFactor: 2,
  isMobile: true,
  hasTouch: true,
  locale: 'pt-BR',
  timezoneId: 'America/Bahia',
  reducedMotion: 'reduce',
  colorScheme: 'dark',
});
const page = await ctx.newPage();
page.on('console', (m) => {
  // Refused requests are judged below by their address: this text has none.
  if (m.type() === 'error' && !m.text().startsWith('Failed to load resource')) consoleErrors.push(`[console] ${m.text()}`);
});
// What the steps provoke on purpose: a wrong code, a turn already gone, the
// PC offline (503) and an expired token (401).
const refused = [];
page.on('response', (r) => {
  if (r.status() < 400) return;
  const { pathname } = new URL(r.url());
  const provoked =
    r.status() === 503 ||
    (r.status() === 401 && (pathname === '/v1/pair' || mock.state.invalidToken)) ||
    // The fake gateway is an older one, without these optional routes.
    (r.status() === 404 && /^\/v1\/(inventory|voice\/models|sessions\/[^/]+\/insights)$/.test(pathname)) ||
    (r.status() === 404 && /^\/v1\/turns\/[^/]+\/(events|stream)$/.test(pathname));
  if (!provoked) refused.push(`${r.status()} ${pathname}`);
});
page.on('pageerror', (e) => pageErrors.push(`[pageerror] ${e.message}`));

let current = '';
async function step(name, fn) {
  current = name;
  const t0 = Date.now();
  try {
    await fn();
    passed.push(name);
    console.log(`  ✓ ${String(++stepIndex).padStart(2, '0')} ${name} (${Date.now() - t0}ms)`);
  } catch (err) {
    failed.push({ name, error: err instanceof Error ? err.message : String(err) });
    console.log(`  ✗ ${name}: ${err instanceof Error ? err.message : String(err)}`);
    try {
      await page.screenshot({ path: path.join(SCREEN_DIR, `FAIL-${stepIndex + 1}.png`) });
    } catch {}
    throw err;
  }
}
const txt = async (sel) => (await page.locator(sel).first().textContent()) || '';
const count = (sel) => page.locator(sel).count();
async function toast() {
  await page.waitForSelector('.toast-text', { timeout: 5000 });
  return (await page.locator('.toast-text').last().textContent()) || '';
}
async function send(text) {
  const ta = page.locator('.composer-input');
  await ta.click();
  await ta.fill(text);
  await page.waitForSelector('.composer-send:not(:disabled)', { timeout: 3000 });
  await page.locator('.composer-send').click();
}
async function waitLiveDone() {
  await page.waitForSelector('.assistant-msg--live .assistant-foot', { timeout: 30000 });
  await page.waitForFunction(() => !document.querySelector('.assistant-msg--live.is-streaming'), null, { timeout: 8000 });
}
async function waitSseClosed() {
  for (let i = 0; i < 40; i += 1) {
    if (mock.state.openSse === 0) return;
    await sleep(50);
  }
  throw new Error(`SSE ainda aberto no mock (openSse=${mock.state.openSse})`);
}
const lastTurn = () => mock.state.turnLog[mock.state.turnLog.length - 1];

// ── 1. Onboarding real + pareamento ────────────────────────────────────────
await step('Onboarding real: código inválido mostra erro amigável; código válido pareia e guarda o token', async () => {
  // The context is new; `fresh=1` would wipe the pairing on every reload below.
  await page.goto(`${BASE}/?demo=0`, { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('.onboarding-screen .pair-card', { timeout: 12000 });
  await sleep(600);
  assert(page.url().includes('#/onboarding'), 'deveria estar em #/onboarding');
  await page.locator('#pair-url').fill('http://127.0.0.1:8796');
  await page.locator('#pair-code').fill('zzzz-zzzz');
  await sleep(150);
  assert((await page.locator('#pair-code').inputValue()) === 'ZZZZ-ZZZZ', 'código deveria ser formatado em maiúsculas XXXX-XXXX');
  await page.locator('.pair-submit').click();
  await page.waitForSelector('.ob-alert--error', { timeout: 8000 });
  await sleep(250);
  const err = await txt('.ob-alert--error');
  assert(err.includes('Código inválido'), `erro esperado de código inválido, veio: ${err}`);
  await page.screenshot({ path: path.join(SCREEN_DIR, 'onboarding-codigo-invalido.png') });
  // código válido, digitado sem hífen e em minúsculas
  await page.locator('#pair-code').fill('k7m4p9qx');
  await sleep(150);
  assert((await page.locator('#pair-code').inputValue()) === 'K7M4-P9QX', 'código válido deveria ser formatado');
  await page.locator('.pair-submit').click();
  await page.waitForSelector('.home-screen .session-card', { timeout: 15000 });
  await sleep(650);
  const stored = await page.evaluate(() => ({
    token: localStorage.getItem('zerith.deviceToken'),
    url: localStorage.getItem('zerith.gatewayUrl'),
    device: localStorage.getItem('zerith.device'),
  }));
  assert(stored.token === MOCK_TOKEN, `token não foi salvo (${stored.token})`);
  assert(stored.url === 'http://127.0.0.1:8796', `URL do gateway não foi salva (${stored.url})`);
  assert(stored.device && stored.device.includes('"platform":"ios"') && stored.device.includes('"name"'), 'metadados do dispositivo não foram salvos');
  const pairReq = mock.state.requests.find((r) => r.path === '/v1/pair');
  assert(pairReq && pairReq.auth === false, 'POST /v1/pair não deveria enviar Authorization');
  const listReq = mock.state.requests.find((r) => r.path.startsWith('/v1/sessions?'));
  assert(listReq && listReq.auth === true, 'GET /v1/sessions deveria usar Bearer');
  assert(!mock.state.requests.some((r) => r.path === '/v1/health'), 'o app não deve chamar /v1/health pelo gateway');
  await page.screenshot({ path: path.join(SCREEN_DIR, 'home-real.png') });
});

await step('Home real: agente online, total do PC, busca e filtros', async () => {
  const bar = await txt('.agent-bar');
  assert(bar.includes('PC-Teste'), `barra deveria mostrar PC-Teste (${bar})`);
  assert((await txt('.agent-bar-status')).includes('Online'), 'PC deveria estar online');
  assert((await count('.session-card')) === 3, 'deveria listar 3 sessões do mock');
  assert((await txt('.section-count')).includes('3 conversas'), 'cabeçalho deveria dizer 3 conversas');
  const chips = await page.locator('.chip').allTextContents();
  assert(chips[0].includes('3'), `chip Todas deveria mostrar 3 (${chips[0]})`);
  assert(chips[2].includes('1'), `chip Arquivadas deveria mostrar 1 (${chips[2]})`);
  await page.locator('.search-input').fill('SNMP');
  await sleep(250);
  assert((await count('.session-card')) === 1, 'busca SNMP deveria retornar 1');
  await page.locator('.search-clear').click();
  await sleep(250);
  await page.locator('.chip', { hasText: 'Arquivadas' }).click();
  await sleep(250);
  assert((await count('.session-card')) === 1, 'filtro Arquivadas deveria mostrar 1');
  await page.locator('.chip', { hasText: 'Todas' }).click();
  await sleep(250);
  assert((await count('.session-card')) === 3, 'Todas deveria mostrar 3');
});

// ── 2. Chat real + SSE ─────────────────────────────────────────────────────
await step('Abrir sessão real com histórico (tabela, código, raciocínio recolhido)', async () => {
  await page.locator('.session-card', { hasText: 'Diagnóstico de BGP em produção' }).click();
  await page.waitForSelector('.chat-screen .assistant-msg', { timeout: 12000 });
  await sleep(500);
  assert((await count('.assistant-msg')) === 1, 'histórico deveria ter 1 resposta');
  assert((await count('.msg-row--user')) === 1, 'histórico deveria ter 1 mensagem do usuário');
  assert((await txt('.chat-title')).includes('Diagnóstico de BGP em produção'), 'título da conversa incorreto');
  const hist = await txt('.assistant-msg');
  assert(hist.includes('AS 64512') && hist.includes('Established'), 'conteúdo do histórico ausente');
  assert((await count('.md table')) === 1, 'tabela do histórico ausente');
  assert((await count('.code-card')) === 1, 'bloco de código do histórico ausente');
  assert((await count('.reasoning')) === 1 && (await count('.reasoning.is-open')) === 0, 'raciocínio histórico deveria estar recolhido');
});

await step('SSE real: aprovação (Permitir uma vez) → continuação → done sem duplicar texto', async () => {
  await send('Aplicar mudança de teste no peer 203.0.113.42');
  await page.waitForSelector('.assistant-msg--live .tool-card', { timeout: 8000 });
  await page.waitForSelector('.sheet--approval', { timeout: 12000 });
  await sleep(300);
  const sheetText = await txt('.sheet--approval');
  console.log('      [debug sheet]', JSON.stringify(sheetText.slice(0, 90)));
  assert(sheetText.includes('Aplicar mudança de teste no peer 203.0.113.42'), 'resumo da aprovação não veio do evento SSE');
  assert(sheetText.includes('Permitir sempre neste projeto · mudanças de rede'), 'escopo always não exibido');
  assert((await page.locator('.tool-card').count()) >= 1, 'card de ferramenta deveria existir antes da aprovação');
  await page.locator('.approval-option--primary').click();
  await page.waitForSelector('.sheet-result--ok', { timeout: 5000 });
  await waitLiveDone();
  await sleep(600);
  const live = await txt('.assistant-msg--live');
  assert(live.includes('Olá mundo! Fim.'), `texto final não chegou pelo SSE (${live.slice(0, 140)})`);
  assert((live.match(/Olá mundo! Fim\./g) || []).length === 1, 'texto final duplicado');
  assert((live.match(/mundo!/g) || []).length === 1, 'delta duplicado');
  assert(live.includes('Ação aprovada') && live.includes('Permitida uma vez'), 'chip inline de aprovação incorreto');
  assert(live.includes('Tarefas') && live.includes('Aplicar hold-time de 90 s'), 'tarefas não renderizadas');
  for (const head of await page.locator('.assistant-msg--live .steps-head').all()) await head.click();
  assert((await count('.assistant-msg--live .tool-card')) === 2, 'deveria haver 2 cards de ferramenta (tc1 e tc2)');
  assert((await count('.assistant-msg--live .reasoning')) === 1, 'raciocínio do turno ausente');
  const meta = await txt('.assistant-msg--live .assistant-meta');
  assert(meta.includes('Claude Opus 5.5'), `meta deveria citar o modelo (${meta})`);
  assert((await count('.composer-stop')) === 0, 'composer deveria voltar ao normal');
  const turn = lastTurn();
  const t = mock.state.turns.get(turn.id);
  assert(t.state === 'done', 'turno deveria estar done no mock');
  assert(t.lastDecision === 'allow', 'decisão allow não chegou ao mock');
  await waitSseClosed();
  await page.screenshot({ path: path.join(SCREEN_DIR, 'chat-sse-aprovado.png') });
});

await step('SSE real: Negar aprovação → turno conclui com "Ação negada" e chip "Negada"', async () => {
  await send('Aplicar outra mudança de teste no peer');
  await page.waitForSelector('.sheet--approval', { timeout: 12000 });
  await sleep(250);
  await page.locator('.approval-option--deny').click();
  await page.waitForSelector('.sheet-result--ok', { timeout: 5000 });
  await waitLiveDone();
  await sleep(600);
  const live = await txt('.assistant-msg--live');
  assert(live.includes('Ação negada, nada foi alterado.'), 'texto de negação ausente');
  assert(live.includes('Ação negada') && live.includes('Negada'), 'chip inline deveria mostrar "Negada" (não "expirada")');
  assert(!live.includes('Aprovação expirada'), 'negação não deveria virar "Aprovação expirada"');
  const t = mock.state.turns.get(lastTurn().id);
  assert(t.lastDecision === 'deny', 'decisão deny não chegou ao mock');
  await waitSseClosed();
});

await step('SSE real: ask_user responde e o turno continua', async () => {
  await send('Qual opção devo escolher para o peer?');
  await page.waitForSelector('.sheet--question', { timeout: 12000 });
  await sleep(300);
  assert((await txt('.sheet--question .sheet-eyebrow')).includes('Pergunta 1 de 1'), 'eyebrow da pergunta incorreto');
  assert((await count('.q-option')) === 2, 'deveria haver 2 opções');
  await page.locator('.q-option', { hasText: 'Beta' }).click();
  await sleep(150);
  await page.locator('.q-next').click();
  await page.waitForSelector('.sheet-result--ok', { timeout: 5000 });
  await waitLiveDone();
  await sleep(550);
  const live = await txt('.assistant-msg--live');
  assert(live.includes('Você escolheu: Beta'), 'resposta do agente não refletiu a escolha');
  assert(live.includes('Respostas enviadas'), 'chip inline de respostas ausente');
  await waitSseClosed();
});

await step('SSE real: reconexão com after/Last-Event-ID sem duplicar deltas', async () => {
  await send('Teste de reconexão do stream');
  await page.waitForSelector('.assistant-msg--live .md', { timeout: 12000 });
  await waitLiveDone();
  await sleep(550);
  const live = await txt('.assistant-msg--live');
  assert(live.includes('Parte um. Parte dois. Fim.'), `texto após reconexão incorreto (${live.slice(0, 160)})`);
  const partText = await txt('.assistant-msg--live .part--text');
  assert((partText.match(/Parte/g) || []).length === 2, `"Parte" deveria aparecer 2x (uma por delta), veio ${(partText.match(/Parte/g) || []).length}`);
  assert((partText.match(/Fim\./g) || []).length === 1, '"Fim." duplicado após reconexão');
  const turnId = lastTurn().id;
  const sse = mock.state.sseLog.filter((s) => s.turnId === turnId);
  assert(sse.length >= 2, `deveria haver ao menos 2 conexões SSE para o turno, houve ${sse.length}`);
  assert(sse[0].dropped === true, 'primeira conexão deveria ter sido derrubada pelo mock');
  assert(sse[1].after === 2 || sse[1].lastEventId === '2', `reconexão deveria usar after=2/Last-Event-ID=2 (after=${sse[1].after}, lei=${sse[1].lastEventId})`);
  await waitSseClosed();
  await page.screenshot({ path: path.join(SCREEN_DIR, 'chat-reconectado.png') });
});

await step('SSE real: 404 stream_not_found → fallback GET /v1/turns/:id até concluir', async () => {
  const before = mock.state.sseLog.length;
  const turnBefore = mock.state.turnLog.length;
  await send('Use o fallback do stream ausente');
  await page.waitForSelector('.assistant-msg--live', { timeout: 6000 });
  await waitLiveDone();
  await sleep(550);
  const live = await txt('.assistant-msg--live');
  assert(live.includes('Recuperado via GET turn.'), `fallback não recuperou o texto (${live.slice(0, 140)})`);
  assert((live.match(/Recuperado via GET turn\./g) || []).length === 1, 'texto do fallback duplicado');
  const turnId = mock.state.turnLog[turnBefore]?.id || lastTurn().id;
  const sse = mock.state.sseLog.slice(before).filter((s) => s.turnId === turnId);
  assert(sse.some((s) => s.notFound === true), 'deveria ter havido tentativa SSE com 404 stream_not_found');
  const gets = mock.state.requests.filter((r) => r.method === 'GET' && r.path === `/v1/turns/${turnId}`);
  assert(gets.length >= 1, `cliente deveria chamar GET /v1/turns/:id (chamou ${gets.length}x)`);
  assert(gets.length >= 2, `cliente deveria fazer polling do GET até concluir (chamou ${gets.length}x)`);
  await waitSseClosed();
  await page.screenshot({ path: path.join(SCREEN_DIR, 'chat-fallback.png') });
});

await step('SSE real: cancelar turno pelo botão quadrado → evento cancelled', async () => {
  await send('Faça um diagnóstico longo para cancelar depois');
  await page.waitForSelector('.assistant-msg--live .md', { timeout: 8000 });
  await page.waitForSelector('.composer-stop', { timeout: 3000 });
  await sleep(350);
  await page.locator('.composer-stop').click();
  await page.waitForSelector('.assistant-msg--live .turn-cancelled', { timeout: 8000 });
  await sleep(500);
  const live = await txt('.assistant-msg--live');
  assert(live.includes('Resposta interrompida'), 'aviso de interrupção ausente');
  assert((await count('.composer-stop')) === 0, 'composer deveria voltar ao normal');
  const t = mock.state.turns.get(lastTurn().id);
  assert(t.state === 'cancelled', `turno deveria estar cancelled no mock (está ${t.state})`);
  await waitSseClosed();
});

await step('SSE real: failed → card de erro → Tentar novamente conclui sem duplicar a bolha do usuário', async () => {
  await send('Simule um erro do provedor');
  await page.waitForSelector('.assistant-msg--live .turn-error', { timeout: 12000 });
  await sleep(350);
  const errText = await txt('.assistant-msg--live .turn-error');
  assert(errText.includes('O turno não foi concluído'), 'título do erro ausente');
  assert(errText.includes('Falha simulada do provedor.'), 'mensagem de erro do runtime ausente');
  const userBefore = await count('.msg-row--user');
  await page.screenshot({ path: path.join(SCREEN_DIR, 'chat-erro.png') });
  await page.locator('.assistant-msg--live .turn-error .btn').click();
  await waitLiveDone();
  await sleep(600);
  const live = await txt('.assistant-msg--live');
  assert(live.includes('Recuperado após nova tentativa.'), 'retry não concluiu com sucesso');
  assert((await count('.assistant-msg--live .turn-error')) === 0, 'card de erro deveria sumir após retry');
  assert((await count('.msg-row--user')) === userBefore, 'retry não deveria duplicar a bolha do usuário');
  await waitSseClosed();
});

await step('SSE real: steer (orientação) durante o turno → evento steered e conclusão', async () => {
  await send('Faça um diagnóstico com orientação detalhada');
  await page.waitForSelector('.assistant-msg--live .reasoning', { timeout: 7000 });
  await sleep(300);
  const ta = page.locator('.composer-input');
  await ta.fill('Foque no peer da AS 64512 e responda em português.');
  await page.waitForSelector('.composer-send--steer:not(:disabled)', { timeout: 3000 });
  await page.locator('.composer-send--steer').click();
  await page.waitForSelector('.assistant-msg--live .msg-user-bubble--steer', { timeout: 5000 });
  assert((await txt('.msg-user-bubble--steer')).includes('Foque no peer da AS 64512'), 'bolha de orientação ausente');
  await waitLiveDone();
  await sleep(550);
  const live = await txt('.assistant-msg--live');
  assert(live.includes('Passo 1.') && live.includes('Passo 14.'), 'resposta do roteiro de steer incompleta');
  assert(live.includes('Foque no peer da AS 64512') && live.includes('Orientação'), 'orientação não apareceu no turno');
  assert(mock.state.turns.get(lastTurn().id).steered === true, 'POST steer não chegou ao mock');
  await waitSseClosed();
  await page.screenshot({ path: path.join(SCREEN_DIR, 'chat-steer.png') });
});

// ── 3. Nova conversa, PATCH, DELETE ────────────────────────────────────────
await step('Nova conversa real: workspace/modelo/título → create + turn → aprovação → done', async () => {
  await page.locator('.chat-back').click();
  await page.waitForSelector('.home-screen .session-card', { timeout: 8000 });
  await sleep(450);
  assert((await count('.session-card')) === 3, 'home deveria ter 3 sessões antes');
  await page.locator('.fab').click();
  await page.waitForSelector('.new-screen .new-form', { timeout: 10000 });
  await sleep(500);
  // workspace
  await page.locator('.context-row').nth(0).click();
  await page.waitForSelector('.sheet--picker', { timeout: 5000 });
  await sleep(250);
  assert((await count('.picker-item')) === 2, 'picker deveria listar 2 workspaces do bootstrap');
  await page.locator('.picker-item', { hasText: 'gateway' }).click();
  await page.waitForSelector('.sheet--picker', { state: 'detached', timeout: 5000 });
  await sleep(200);
  assert((await page.locator('.context-row').nth(0).textContent()).includes('D:\\Projetos\\gateway'), 'workspace não atualizado');
  // modelo
  await page.locator('.context-row').nth(1).click();
  await page.waitForSelector('.sheet--picker', { timeout: 5000 });
  await sleep(250);
  assert((await count('.picker-item--model')) === 3, 'picker deveria listar 3 modelos do bootstrap');
  await page.locator('.picker-item--model', { hasText: 'GPT-5.3 Codex' }).click();
  await page.waitForSelector('.sheet--picker', { state: 'detached', timeout: 5000 });
  await sleep(200);
  assert((await page.locator('.context-row').nth(1).textContent()).includes('GPT-5.3 Codex'), 'modelo não atualizado');
  await page.locator('#new-conv-title').fill('Revisão do coletor SNMP');
  await page.locator('#new-conv-message').fill('Revisar o código do coletor SNMP e aplicar o patch de timeout.');
  await sleep(150);
  await page.screenshot({ path: path.join(SCREEN_DIR, 'nova-conversa-real.png') });
  await page.locator('.new-submit').click();
  await page.waitForSelector('.chat-screen .assistant-msg--live', { timeout: 12000 });
  assert(page.url().includes('#/chat/s-mock-'), 'deveria abrir a sessão criada');
  assert((await txt('.chat-title')).includes('Revisão do coletor SNMP'), 'título no header incorreto');
  assert((await page.locator('.chat-subtitle').textContent()).includes('GPT-5.3 Codex'), 'subtítulo deveria mostrar o modelo escolhido');
  await page.waitForSelector('.sheet--approval', { timeout: 14000 });
  await sleep(300);
  await page.locator('.approval-option', { hasText: 'Permitir nesta sessão' }).click();
  await waitLiveDone();
  await sleep(650);
  const live = await txt('.assistant-msg--live');
  assert(live.includes('Olá mundo! Fim.'), 'turno da nova conversa não concluiu');
  assert(live.includes('Permitida nesta sessão'), 'chip de decisão incorreto');
  assert((await txt('.assistant-msg--live .assistant-meta')).includes('GPT-5.3 Codex'), 'meta deveria citar GPT-5.3 Codex');
  const created = mock.state.sessions.find((s) => s.title === 'Revisão do coletor SNMP');
  assert(created && created.workspace === 'D:\\Projetos\\gateway' && created.model === 'openai:gpt-5.3-codex', 'sessão criada no mock com workspace/modelo errados');
  await waitSseClosed();
  await page.screenshot({ path: path.join(SCREEN_DIR, 'chat-novo-real.png') });
});

await step('Home real reflete a nova sessão; renomear (PATCH título) e trocar modelo (PATCH model)', async () => {
  await page.locator('.chat-back').click();
  await page.waitForSelector('.home-screen .session-card', { timeout: 8000 });
  await sleep(600);
  assert((await count('.session-card')) === 4, 'home deveria ter 4 sessões');
  const first = await txt('.session-card');
  assert(first.includes('Revisão do coletor SNMP'), 'nova sessão deveria estar no topo');
  assert(first.includes('GPT-5.3 Codex'), 'modelo da nova sessão deveria aparecer no cartão');
  await page.locator('.session-card').first().click();
  await page.waitForSelector('.chat-screen .assistant-msg', { timeout: 10000 });
  await sleep(500);
  // histórico persistido no mock (2 respostas: a do turno + ...)
  assert((await txt('.assistant-msg')).includes('Olá mundo! Fim.'), 'histórico da nova conversa não veio do GET session');
  await page.locator('.chat-title-btn').click();
  await page.waitForSelector('.sheet--form .rename-input', { timeout: 5000 });
  await sleep(250);
  await page.locator('.rename-input').fill('Coletor SNMP — revisão final');
  await page.locator('.sheet--form .btn--primary').click();
  await page.waitForSelector('.sheet--form', { state: 'detached', timeout: 5000 });
  await sleep(450);
  assert((await txt('.chat-title')).includes('Coletor SNMP — revisão final'), 'título não atualizado');
  let t = await toast();
  assert(t.includes('Título atualizado'), `toast de rename inesperado: ${t}`);
  assert(mock.state.patches.some((p) => p.body.title === 'Coletor SNMP — revisão final'), 'PATCH de título não chegou ao mock');
  // alterar modelo
  await page.locator('.chat-header button[aria-label="Mais opções da conversa"]').click();
  await page.waitForSelector('.sheet--menu', { timeout: 5000 });
  await sleep(220);
  await page.locator('.menu-item', { hasText: 'Alterar modelo' }).click();
  await page.waitForSelector('.sheet--picker', { timeout: 5000 });
  await sleep(250);
  await page.locator('.picker-item--model', { hasText: 'Gemini 3.1 Pro' }).click();
  await page.waitForSelector('.sheet--picker', { state: 'detached', timeout: 5000 });
  await sleep(500);
  t = await toast();
  assert(t.includes('Gemini 3.1 Pro'), `toast de modelo inesperado: ${t}`);
  assert((await txt('.chat-subtitle')).includes('Gemini 3.1 Pro'), 'subtítulo não atualizou o modelo');
  assert(mock.state.patches.some((p) => p.body.model === 'google:gemini-3.1-pro'), 'PATCH de modelo não chegou ao mock');
});

await step('Excluir conversa (DELETE real): confirmação → some da Home e do mock', async () => {
  await page.locator('.chat-header button[aria-label="Mais opções da conversa"]').click();
  await page.waitForSelector('.sheet--menu', { timeout: 5000 });
  await sleep(220);
  await page.locator('.menu-item', { hasText: 'Excluir conversa' }).click();
  await page.waitForSelector('.sheet--confirm', { timeout: 5000 });
  await sleep(250);
  assert((await txt('.sheet--confirm')).includes('Excluir esta conversa?'), 'confirmação ausente');
  await page.locator('.sheet--confirm .btn--danger').click();
  await page.waitForSelector('.home-screen .session-card', { timeout: 8000 });
  await sleep(550);
  const t = await toast();
  assert(t.includes('Conversa excluída'), `toast de exclusão inesperado: ${t}`);
  assert((await count('.session-card')) === 3, 'home deveria voltar a 3 sessões');
  assert(mock.state.deletes.length === 1, 'DELETE não chegou ao mock');
  assert(!mock.state.sessions.some((s) => s.title.startsWith('Coletor SNMP')), 'sessão ainda existe no mock');
});

// ── 4. Offline, cache, erro e 401 ──────────────────────────────────────────
await step('PC offline: banner + sessões em cache; retry reconecta quando o PC volta', async () => {
  mock.setOnline(false);
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('.home-screen .offline-banner', { timeout: 12000 });
  await sleep(500);
  const banner = await txt('.offline-banner');
  assert(banner.includes('Seu PC está offline'), `banner offline incorreto: ${banner}`);
  assert((await count('.session-card')) === 3, 'sessões em cache deveriam continuar visíveis');
  assert((await txt('.agent-bar-status')).includes('Offline'), 'barra do agente deveria mostrar Offline');
  assert((await count('.state-card')) === 0, 'não deveria mostrar estado de erro cheio com cache disponível');
  await page.screenshot({ path: path.join(SCREEN_DIR, 'home-offline-cache.png') });
  mock.setOnline(true);
  await page.locator('.offline-banner-btn').click();
  await page.waitForSelector('.offline-banner', { state: 'detached', timeout: 10000 });
  await sleep(400);
  assert((await txt('.agent-bar-status')).includes('Online'), 'agente deveria voltar a online após retry');
  assert((await count('.session-card')) === 3, 'sessões deveriam permanecer após reconectar');
});

await step('PC offline sem cache: estado de erro próprio + retry restaura a lista', async () => {
  mock.setOnline(false);
  await page.evaluate(() => {
    localStorage.removeItem('zerith.cache.sessions');
    localStorage.removeItem('zerith.cache.bootstrap');
  });
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('.home-screen .state-card', { timeout: 12000 });
  await sleep(500);
  assert((await count('.session-card')) === 0, 'não deveria haver cartões sem cache');
  const stateText = await txt('.home-screen .state-card');
  assert(stateText.includes('Seu PC está offline'), `estado offline incorreto: ${stateText.slice(0, 100)}`);
  assert(stateText.includes('Tentar novamente'), 'botão de retry ausente');
  await page.screenshot({ path: path.join(SCREEN_DIR, 'home-offline-sem-cache.png') });
  mock.setOnline(true);
  await page.locator('.home-screen .state-card .btn--primary').click();
  await page.waitForSelector('.home-screen .session-card', { timeout: 12000 });
  await sleep(500);
  assert((await count('.session-card')) === 3, 'retry deveria restaurar as 3 sessões');
});

await step('401 unauthorized: estado "Sua sessão expirou" → Parear novamente volta ao onboarding', async () => {
  mock.setInvalidToken(true);
  await page.evaluate(() => {
    localStorage.removeItem('zerith.cache.sessions');
    localStorage.removeItem('zerith.cache.bootstrap');
  });
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('.home-screen .state-card', { timeout: 12000 });
  await sleep(500);
  const stateText = await txt('.home-screen .state-card');
  assert(stateText.includes('Sua sessão expirou'), `estado 401 incorreto: ${stateText.slice(0, 120)}`);
  assert(stateText.includes('Parear novamente'), 'botão "Parear novamente" ausente');
  await page.screenshot({ path: path.join(SCREEN_DIR, 'home-sessao-expirada.png') });
  await page.locator('.home-screen .state-card .btn--primary').click();
  await page.waitForSelector('.onboarding-screen .pair-card', { timeout: 10000 });
  await sleep(600);
  assert(page.url().includes('#/onboarding'), 'deveria voltar ao onboarding');
  assert((await txt('.ob-alert--info')).includes('expirou'), 'aviso de sessão expirada ausente no onboarding');
  assert((await page.evaluate(() => localStorage.getItem('zerith.deviceToken'))) === null, 'token deveria ser limpo no logout');
  mock.setInvalidToken(false);
  await page.screenshot({ path: path.join(SCREEN_DIR, 'onboarding-sessao-expirada.png') });
});

await step('Sem erros de console ou pageerror no fluxo real', async () => {
  assert(refused.length === 0, `pedidos recusados sem motivo: ${refused.slice(0, 6).join(' | ')}`);
  assert(consoleErrors.length === 0, `erros de console: ${consoleErrors.slice(0, 4).join(' | ')}`);
  assert(pageErrors.length === 0, `pageerrors: ${pageErrors.slice(0, 4).join(' | ')}`);
});

await browser.close();
await mock.close();

const report = {
  at: new Date().toISOString(),
  base: BASE,
  mock: `http://127.0.0.1:${MOCK_PORT}`,
  pairCode: MOCK_PAIR_CODE,
  passed: passed.length,
  failed,
  consoleErrors,
  pageErrors,
  counts: { requests: mock.state.requests.length, sse: mock.state.sseLog.length, turns: mock.state.turnLog.length },
};
fs.writeFileSync(path.join(ROOT, 'previews', 'real-report.json'), JSON.stringify(report, null, 2));
console.log(`\n${failed.length ? '❌' : '✅'} REAL-client E2E: ${passed.length} passos OK, ${failed.length} falha(s).`);
if (failed.length) console.log(failed.map((f) => ` - ${f.name}: ${f.error}`).join('\n'));
process.exit(failed.length ? 1 : 0);
