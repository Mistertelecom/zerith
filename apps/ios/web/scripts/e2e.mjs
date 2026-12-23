#!/usr/bin/env node
/**
 * E2E do modo demonstração (sem backend) com Edge headless + playwright-core.
 * Cobre: home/busca/filtros, chat histórico + copiar, streaming, aprovação
 * (permitir/negar), cancelar, orientar (steer), pergunta (ask_user multi-etapas
 * + texto livre), nova conversa (workspace/modelo/título), renomear, trocar
 * modelo, excluir, ajustes (tema/hápticos/demo), onboarding/deep link e
 * ausência de erros de console.
 *
 * Uso: node scripts/e2e.mjs [--base http://127.0.0.1:8795] [--headed]
 */
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright-core';
import fs from 'node:fs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(__dirname, '..');
const args = process.argv.slice(2);
const arg = (n, d) => {
  const i = args.indexOf(`--${n}`);
  return i !== -1 && args[i + 1] ? args[i + 1] : d;
};
const BASE = arg('base', 'http://127.0.0.1:8795').replace(/\/+$/, '');
const EDGE = process.env.EDGE_PATH || 'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe';
const SCREEN_DIR = path.join(ROOT, 'previews', 'e2e');
fs.mkdirSync(SCREEN_DIR, { recursive: true });

const passed = [];
const failed = [];
const consoleErrors = [];
const expectedNetworkNoise = [];
let stepIndex = 0;
let current = '';
const pageErrors = [];

function assert(cond, msg) {
  if (!cond) throw new Error(msg || 'assertion failed');
}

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
await ctx.grantPermissions(['clipboard-read', 'clipboard-write']);
const page = await ctx.newPage();
page.on('console', (m) => {
  if (m.type() !== 'error') return;
  const t = m.text();
  // Falhas de rede deliberadas no teste (gateway inalcançável): o browser
  // registra "Failed to load resource"; o app trata e mostra erro amigável.
  if (/Failed to load resource: net::ERR_CONNECTION_REFUSED/.test(t)) {
    expectedNetworkNoise.push(t);
    return;
  }
  consoleErrors.push(`[console] ${t}`);
});
page.on('pageerror', (e) => pageErrors.push(`[pageerror] ${e.message}`));

const txt = async (selector) => (await page.locator(selector).first().textContent()) || '';
const sleep = (ms) => page.waitForTimeout(ms);
async function toast() {
  await page.waitForSelector('.toast-text', { timeout: 4000 });
  return (await page.locator('.toast-text').last().textContent()) || '';
}
async function send(text) {
  const ta = page.locator('.composer-input');
  await ta.click();
  await ta.fill(text);
  await page.waitForSelector('.composer-send:not(:disabled)', { timeout: 3000 });
  await page.locator('.composer-send').click();
}
async function waitApprovalAndPick(label) {
  await page.waitForSelector('.sheet--approval', { timeout: 15000 });
  const active = await page.evaluate(() => {
    const el = document.activeElement;
    return Boolean(el && el.closest && el.closest('.sheet--approval'));
  });
  assert(active, 'foco inicial deveria estar dentro do sheet de aprovação');
  await page.locator('.approval-option', { hasText: label }).click();
}
async function waitSheetClosed(sel) {
  await page.waitForSelector(sel, { state: 'detached', timeout: 6000 });
}
async function waitDone() {
  await page.waitForSelector('.assistant-msg--live .assistant-foot', { timeout: 30000 });
  await page.waitForFunction(() => !document.querySelector('.assistant-msg--live.is-streaming'), null, { timeout: 8000 });
}

console.log(`\nZerith E2E — demo (${BASE})\n`);

// ── 1. Home, busca, filtros ────────────────────────────────────────────────
await step('Demo abre direto na Home com sessões e status do PC', async () => {
  await page.goto(`${BASE}/?demo=1`, { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('.home-screen .session-card', { timeout: 15000 });
  await page.evaluate(() => document.fonts && document.fonts.ready);
  await sleep(500);
  const cards = await page.locator('.session-card').count();
  assert(cards === 6, `esperava 6 sessões, veio ${cards}`);
  assert((await txt('.home-greeting')).includes('Marina'), 'saudação deveria citar Marina');
  assert((await txt('.agent-bar')).includes('PC-Marina'), 'barra do agente deveria mostrar PC-Marina');
  assert((await txt('.agent-bar-status')).includes('Online'), 'PC deveria estar online no demo');
  assert((await page.locator('.demo-chip').count()) === 1, 'chip demo ausente');
  const titles = await page.locator('.session-title').allTextContents();
  assert(titles.some((t) => t.includes('BGP')), 'sessão de BGP ausente');
  assert(titles.some((t) => t.includes('PR #482')), 'sessão de revisão ausente');
  assert(titles.some((t) => t.includes('OLT')), 'sessão de OLT ausente');
  // indicador de turno rodando (a triagem inicia rodando no demo; tolera já ter concluído)
  const runningBadge = await page.locator('.running-badge').count();
  console.log(`      (indicador "Respondendo" visível: ${runningBadge > 0 ? 'sim' : 'não — triagem já concluiu'})`);
});

await step('Busca filtra por título/workspace/modelo e limpa', async () => {
  await page.locator('.search-input').fill('OLT');
  await sleep(250);
  let cards = await page.locator('.session-card').count();
  assert(cards === 1, `busca "OLT" deveria retornar 1, retornou ${cards}`);
  assert((await txt('.session-title')).includes('OLT'), 'resultado errado para OLT');
  await page.locator('.search-input').fill('gpt-5.3');
  await sleep(250);
  cards = await page.locator('.session-card').count();
  assert(cards === 2, `busca por modelo deveria retornar 2, retornou ${cards}`);
  await page.locator('.search-input').fill('xyz-nao-existe');
  await sleep(250);
  assert(await page.locator('.state-card--empty').count() === 1, 'estado vazio de busca ausente');
  assert((await txt('.state-title')).includes('Nada encontrado'), 'título do vazio de busca errado');
  await page.locator('.state-card--empty .btn--primary').click();
  await sleep(250);
  assert((await page.locator('.session-card').count()) === 6, 'limpar busca deveria restaurar 6 sessões');
});

await step('Chips filtram arquivadas e rodando', async () => {
  await page.locator('.chip', { hasText: 'Arquivadas' }).click();
  await sleep(250);
  let cards = await page.locator('.session-card').count();
  assert(cards === 2, `arquivadas deveriam ser 2, veio ${cards}`);
  const titles = await page.locator('.session-title').allTextContents();
  assert(titles.every((t) => /capacidade|SNMP/i.test(t)), 'filtro de arquivadas trouxe sessão errada');
  await page.locator('.chip', { hasText: 'Rodando' }).click();
  await sleep(250);
  const runningCards = await page.locator('.session-card').count();
  const emptyRunning = await page.locator('.state-card--empty').count();
  assert(runningCards === 1 || emptyRunning === 1, 'filtro Rodando deveria mostrar 1 sessão ou o vazio elegante');
  await page.locator('.chip', { hasText: 'Todas' }).click();
  await sleep(250);
  assert((await page.locator('.session-card').count()) === 6, 'chip Todas deveria mostrar 6');
});

// ── 2. Chat histórico, markdown, copiar, scroll ────────────────────────────
await step('Abrir sessão de BGP: markdown, tabela, código e cópia', async () => {
  await page.locator('.session-card', { hasText: 'Diagnóstico de queda de BGP' }).click();
  await page.waitForSelector('.chat-screen .assistant-msg', { timeout: 12000 });
  await sleep(500);
  assert((await page.locator('.assistant-msg').count()) === 2, 'deveria haver 2 respostas no histórico');
  assert((await page.locator('.msg-row--user').count()) === 2, 'deveria haver 2 mensagens do usuário no histórico');
  assert((await page.locator('.md table').count()) >= 2, 'tabelas markdown ausentes');
  assert((await page.locator('.code-card').count()) >= 2, 'blocos de código ausentes');
  assert((await page.locator('.code-card [class^="tok-"]').count()) > 0, 'realce de sintaxe ausente');
  assert((await page.locator('.reasoning').count()) === 2, 'blocos de raciocínio histórico ausentes');
  assert((await page.locator('.reasoning.is-open').count()) === 0, 'raciocínio histórico deveria iniciar recolhido');
  // expandir raciocínio
  await page.locator('.reasoning-head').first().click();
  await sleep(200);
  assert((await page.locator('.reasoning.is-open').count()) === 1, 'raciocínio deveria expandir ao toque');
  await page.locator('.reasoning-head').first().click();
  // copiar resposta
  await page.locator('.copy-answer-btn').last().click();
  let t = await toast();
  assert(t.includes('Resposta copiada'), `toast de cópia inesperado: ${t}`);
  // copiar bloco de código
  await page.locator('.code-copy').last().click();
  await sleep(150);
  t = await toast();
  assert(t.includes('Código copiado'), `toast de código inesperado: ${t}`);
  assert((await page.locator('.code-copy.is-copied').count()) >= 1, 'feedback "Copiado" ausente no botão');
  const clip = await page.evaluate(() => navigator.clipboard.readText());
  assert(clip.includes('bgp_guard.py'), 'código copiado não está na área de transferência');
  // rolar para cima → botão "ir para o fim"
  await page.locator('.chat-scroll').evaluate((el) => el.scrollTo({ top: 0, behavior: 'instant' }));
  await sleep(400);
  assert(await page.locator('.jump-btn').count() === 1, 'botão "Ir para o fim" deveria aparecer ao rolar para cima');
  await page.locator('.jump-btn').click();
  await sleep(500);
  const dist = await page.locator('.chat-scroll').evaluate((el) => el.scrollHeight - el.scrollTop - el.clientHeight);
  assert(dist < 30, `deveria voltar ao fim (dist=${dist})`);
});

// ── 3. Turno ao vivo: streaming → aprovação → continuação → done ───────────
await step('Enviar mensagem → streaming → aprovação (Permitir nesta sessão) → concluir', async () => {
  const before = await page.locator('.msg-row--user').count();
  await send('A sessão BGP do PoP Norte oscilou de novo agora há pouco. Pode investigar e aplicar o hold-time de 90 s?');
  await page.waitForSelector('.assistant-msg--live', { timeout: 6000 });
  await page.waitForSelector('.live-strip', { timeout: 3000 });
  await page.waitForSelector('.composer-stop', { timeout: 3000 });
  await sleep(300);
  assert((await page.locator('.msg-row--user').count()) === before + 1, 'bolha do usuário não apareceu');
  assert((await txt('.live-strip-label')).length > 3, 'status ao vivo vazio');
  // raciocínio em streaming visível
  await page.waitForSelector('.assistant-msg--live .reasoning.is-open', { timeout: 5000 });
  // ferramenta em execução
  await page.waitForSelector('.assistant-msg--live .tool-card--running', { timeout: 8000 });
  // aprovação
  await page.waitForSelector('.sheet--approval', { timeout: 14000 });
  await sleep(350);
  const sheetText = await txt('.sheet--approval');
  assert(sheetText.includes('Aprovação necessária'.toUpperCase()) || sheetText.includes('Aprovação necessária') || sheetText.includes('APROVAÇÃO NECESSÁRIA'), 'eyebrow de aprovação ausente');
  assert(sheetText.includes('Permitir uma vez'), 'opção Permitir uma vez ausente');
  assert(sheetText.includes('Permitir nesta sessão'), 'opção Permitir nesta sessão ausente');
  assert(sheetText.includes('Permitir sempre neste projeto'), 'opção Permitir sempre neste projeto ausente (always presente)');
  assert(sheetText.includes('Negar'), 'opção Negar ausente');
  assert(sheetText.includes('borda-pnorte-01'), 'resumo da ação ausente');
  // foco preso: Tab algumas vezes deve continuar dentro do sheet
  for (let i = 0; i < 8; i += 1) {
    await page.keyboard.press('Tab');
    const inside = await page.evaluate(() => Boolean(document.activeElement && document.activeElement.closest('.sheet--approval')));
    assert(inside, 'foco escapou do sheet de aprovação');
  }
  // Escape não deve fechar aprovação (bloqueante)
  await page.keyboard.press('Escape');
  await sleep(150);
  assert((await page.locator('.sheet--approval').count()) === 1, 'Escape não deveria fechar aprovação bloqueante');
  await page.locator('.approval-option', { hasText: 'Permitir nesta sessão' }).click();
  await page.waitForSelector('.sheet-result--ok', { timeout: 4000 });
  assert((await txt('.sheet-result--ok')).includes('Decisão enviada'), 'feedback "Decisão enviada" ausente');
  await page.screenshot({ path: path.join(SCREEN_DIR, 'aprovacao-enviada.png') });
  await waitSheetClosed('.sheet--approval');
  await page.waitForSelector('.assistant-msg--live .tool-card--ok', { timeout: 12000 });
  await page.waitForSelector('.assistant-msg--live .md', { timeout: 16000 });
  await sleep(450);
  await page.screenshot({ path: path.join(SCREEN_DIR, 'streaming-texto.png') });
  await waitDone();
  await sleep(500);
  const liveText = await txt('.assistant-msg--live');
  assert(liveText.includes('normalizou'), 'resposta final não contém o texto esperado');
  assert(liveText.includes('Ação aprovada'), 'chip inline de aprovação ausente');
  assert(liveText.includes('Permitida nesta sessão'), 'decisão registrada incorreta');
  assert(liveText.includes('Tarefas'), 'card de tarefas ausente');
  assert(liveText.includes('coletor-bgp'), 'card de subagente ausente');
  assert((await page.locator('.assistant-msg--live .md table').count()) >= 1, 'tabela da resposta ao vivo ausente');
  assert((await page.locator('.assistant-msg--live .tool-card').count()) === 2, 'deveria haver 2 cards de ferramenta');
  assert((await txt('.assistant-msg--live .assistant-meta')).includes('Claude Opus 5.5'), 'meta deveria citar o modelo');
  // Os tokens ficam nas informações da conversa, não embaixo de cada resposta.
  await page.locator('.chat-ctx').click();
  await page.waitForSelector('.insight-rows', { timeout: 6000 });
  assert((await txt('.insight-rows')).includes('Tokens de entrada'), 'informações deveriam citar tokens de entrada');
  await page.keyboard.press('Escape');
  await page.waitForSelector('.insight-rows', { state: 'detached', timeout: 4000 });
  assert((await page.locator('.composer-stop').count()) === 0, 'botão de interromper deveria sumir ao concluir');
  assert((await page.locator('.live-strip').count()) === 0, 'faixa ao vivo deveria sumir ao concluir');
  await page.screenshot({ path: path.join(SCREEN_DIR, 'turno-concluido.png') });
});

await step('Negar aprovação: nada é executado e o agente explica', async () => {
  await send('Pode aplicar o hold-time de 60 s no peer da AS 64512?');
  await page.waitForSelector('.sheet--approval', { timeout: 15000 });
  await sleep(250);
  await page.locator('.approval-option--deny').click();
  await page.waitForSelector('.sheet-result--ok', { timeout: 4000 });
  await waitSheetClosed('.sheet--approval');
  await waitDone();
  await sleep(450);
  const liveText = await txt('.assistant-msg--live');
  assert(liveText.includes('Ação negada'), 'chip inline de negação ausente');
  assert(liveText.includes('Negada'), 'decisão "Negada" ausente');
  assert(liveText.includes('não alterei nada'), 'resposta de negação não contém o texto esperado');
  assert((await page.locator('.assistant-msg--live .tool-card--error').count()) >= 1, 'card de ferramenta deveria mostrar erro/negado');
  assert((await page.locator('.assistant-msg--live .task-item--cancelled').count()) >= 1, 'tarefas canceladas deveriam aparecer');
  await page.screenshot({ path: path.join(SCREEN_DIR, 'negado.png') });
});

await step('Rede: ações viram uma linha com o equipamento e os comandos reais', async () => {
  await send('As rotas OSPF entre o core e a borda não entram.');
  await page.waitForSelector('.assistant-msg--live .steps .tool-card--running', { timeout: 8000 });
  assert((await page.locator('.assistant-msg--live .tool-card').count()) === 1, 'só a ação em execução deveria ficar aberta');
  await waitDone();
  const head = page.locator('.assistant-msg--live .steps-head');
  assert((await head.innerText()).includes('4 ações') && (await head.innerText()).includes('acme/core'), 'resumo sem o equipamento');
  assert((await page.locator('.assistant-msg--live .tool-card').count()) === 0, 'ações deveriam recolher ao concluir');
  await head.click();
  const live = await txt('.assistant-msg--live');
  assert(live.includes('show ip ospf neighbor') && live.includes('+2'), 'comandos do lote ausentes');
  assert(!live.includes('"commands"') && !live.includes('term-1'), 'JSON ou id interno apareceu na conversa');
});

await step('Cancelar (botão quadrado) interrompe o turno e preserva a conversa', async () => {
  await send('Investigue os peers do PoP Norte e aplique o monitor de flap por 24 horas.');
  await page.waitForSelector('.assistant-msg--live', { timeout: 6000 });
  await page.waitForSelector('.composer-stop', { timeout: 3000 });
  await page.waitForSelector('.assistant-msg--live .reasoning', { timeout: 5000 });
  await sleep(350);
  await page.locator('.composer-stop').click();
  await page.waitForSelector('.assistant-msg--live .turn-cancelled', { timeout: 7000 });
  await sleep(350);
  const liveText = await txt('.assistant-msg--live');
  assert(liveText.includes('Resposta interrompida'), 'aviso de interrupção ausente');
  assert(liveText.includes('Tentar novamente'), 'ação de tentar novamente ausente');
  assert((await page.locator('.composer-stop').count()) === 0, 'composer deveria voltar ao estado normal');
  assert((await page.locator('.live-strip').count()) === 0, 'faixa ao vivo deveria sumir');
  // composer volta a enviar
  await page.locator('.composer-input').fill('ok');
  await sleep(150);
  assert((await page.locator('.composer-send:not(:disabled)').count()) === 1, 'enviar deveria reabilitar após cancelar');
  await page.locator('.composer-input').fill('');
  await page.screenshot({ path: path.join(SCREEN_DIR, 'cancelado.png') });
});

await step('Orientar (steer) durante o turno e interromper pelo sheet', async () => {
  // enviar nova mensagem arquiva o turno cancelado anterior e abre um novo
  await send('Faça um diagnóstico completo da sessão BGP do PoP Norte, por favor.');
  await page.waitForSelector('.assistant-msg--live .reasoning', { timeout: 6000 });
  await sleep(250);
  const ta = page.locator('.composer-input');
  await ta.fill('Foque no peer da AS 64512 e explique em português.');
  await page.waitForSelector('.composer-send--steer:not(:disabled)', { timeout: 3000 });
  await page.locator('.composer-send--steer').click();
  await page.waitForSelector('.assistant-msg--live .msg-user-bubble--steer', { timeout: 4000 });
  assert((await txt('.msg-user-bubble--steer')).includes('Foque no peer da AS 64512'), 'bolha de orientação ausente/incorreta');
  assert((await ta.inputValue()) === '', 'rascunho deveria limpar após orientar');
  // o roteiro segue até pedir aprovação; então interrompemos pelo próprio sheet
  await page.waitForSelector('.sheet--approval', { timeout: 14000 });
  await sleep(250);
  await page.locator('.sheet--approval .sheet-quiet-btn').click();
  await waitSheetClosed('.sheet--approval');
  await page.waitForSelector('.assistant-msg--live .turn-cancelled', { timeout: 6000 });
  await sleep(300);
  assert((await page.locator('.assistant-msg--live .decision-chip--expired').count()) >= 1 || (await page.locator('.assistant-msg--live').count()) === 1, 'estado do turno após interromper inesperado');
  const tc = await toast().catch(() => '');
  assert(tc.includes('Turno interrompido'), `toast de interrupção esperado, veio: ${tc}`);
});

// ── 4. Pergunta (ask_user) ─────────────────────────────────────────────────
await step('Pergunta (ask_user): 3 etapas, múltipla escolha, respostas refletidas', async () => {
  await send('Qual é a melhor janela de manutenção para aplicar a mudança do BGP? Preciso decidir hoje.');
  await page.waitForSelector('.sheet--question', { timeout: 14000 });
  await sleep(300);
  assert((await txt('.sheet--question .sheet-eyebrow')).includes('Pergunta 1 de 3'), 'eyebrow da etapa 1 incorreto');
  assert((await page.locator('.q-option').count()) === 3, 'etapa 1 deveria ter 3 opções');
  await page.locator('.q-option', { hasText: 'Amanhã, 04h–05h' }).click();
  await sleep(150);
  assert((await page.locator('.q-option.is-checked').count()) === 1, 'seleção única deveria marcar 1 opção');
  await page.locator('.q-option', { hasText: 'Hoje, 23h–00h' }).click();
  await sleep(100);
  assert((await page.locator('.q-option.is-checked').count()) === 1, 'single-select deveria trocar a seleção');
  await page.locator('.q-option', { hasText: 'Amanhã, 04h–05h' }).click();
  await page.locator('.q-next').click();
  await sleep(300);
  assert((await txt('.sheet--question .sheet-eyebrow')).includes('Pergunta 2 de 3'), 'não avançou para a etapa 2');
  await page.locator('.q-option', { hasText: 'Apenas hold-time e monitor de flap' }).click();
  await page.locator('.q-next').click();
  await sleep(300);
  assert((await txt('.sheet--question .sheet-eyebrow')).includes('múltipla escolha'), 'etapa 3 deveria indicar múltipla escolha');
  await page.locator('.q-option', { hasText: 'Avisar plantão no grupo de NOC' }).click();
  await page.locator('.q-option', { hasText: 'Abrir chamado na operadora' }).click();
  await sleep(150);
  assert((await page.locator('.q-option.is-checked').count()) === 2, 'multi-select deveria marcar 2 opções');
  await page.screenshot({ path: path.join(SCREEN_DIR, 'pergunta-multi.png') });
  await page.locator('.q-next').click();
  await page.waitForSelector('.sheet-result--ok', { timeout: 5000 });
  assert((await txt('.sheet-result--ok')).includes('Respostas enviadas'), 'feedback de respostas ausente');
  await waitSheetClosed('.sheet--question');
  await page.waitForSelector('.assistant-msg--live .md', { timeout: 12000 });
  await waitDone();
  await sleep(450);
  const liveText = await txt('.assistant-msg--live');
  assert(liveText.includes('Amanhã, 04h–05h'), 'resposta deveria citar a janela escolhida');
  assert(liveText.includes('Apenas hold-time e monitor de flap'), 'resposta deveria citar o escopo escolhido');
  assert(liveText.includes('Avisar plantão no grupo de NOC'), 'resposta deveria citar o aviso escolhido');
  assert(liveText.includes('Abrir chamado na operadora'), 'resposta deveria citar o segundo aviso escolhido');
  assert(liveText.includes('Respostas enviadas'), 'chip inline de respostas ausente');
  assert((await page.locator('.assistant-msg--live .decision-chip--allow').count()) === 1, 'chip de respostas deveria estar resolvido');
  await page.screenshot({ path: path.join(SCREEN_DIR, 'apos-pergunta.png') });
});

await step('Pergunta com resposta livre + validação de etapa', async () => {
  await send('Me pergunte de novo qual janela prefere, quero responder com outro horário.');
  await page.waitForSelector('.sheet--question', { timeout: 14000 });
  await sleep(300);
  // tentar avançar sem responder → hint
  await page.locator('.q-next').click();
  await sleep(200);
  assert(await page.locator('.q-hint').count() === 1, 'deveria exigir resposta antes de continuar');
  const free = page.locator('.q-free-input');
  await free.fill('Hoje às 22h30, se a operadora confirmar o acesso.');
  await sleep(150);
  assert((await page.locator('.q-option.is-checked').count()) === 0, 'texto livre deveria limpar seleção no single-select');
  await page.locator('.q-next').click();
  await sleep(300);
  await page.locator('.q-option').first().click();
  await page.locator('.q-next').click();
  await sleep(300);
  await page.locator('.q-option').first().click();
  await page.locator('.q-free-input').fill('Também avisar o plantão de plantão.');
  await page.locator('.q-next').click();
  await page.waitForSelector('.sheet-result--ok', { timeout: 5000 });
  await waitSheetClosed('.sheet--question');
  await page.waitForSelector('.assistant-msg--live .md', { timeout: 12000 });
  await waitDone();
  await sleep(450);
  const liveText = await txt('.assistant-msg--live');
  assert(liveText.includes('Hoje às 22h30, se a operadora confirmar o acesso.'), 'resposta livre não apareceu na resposta final');
  assert(liveText.includes('Também avisar o plantão de plantão.'), 'texto livre do multi-select não apareceu na resposta final');
});

// ── 5. Nova conversa (workspace/modelo/título) ─────────────────────────────
await step('Nova conversa: escolher workspace/modelo, título e enviar primeira mensagem', async () => {
  await page.locator('.chat-back').click();
  await page.waitForSelector('.home-screen .session-card', { timeout: 8000 });
  await sleep(350);
  const before = await page.locator('.session-card').count();
  assert(before === 6, `home deveria ter 6 sessões antes da nova, tem ${before}`);
  await page.locator('.fab').click();
  await page.waitForSelector('.new-screen .new-form', { timeout: 10000 });
  await sleep(350);
  assert((await txt('.new-title')).includes('resolver'), 'título editorial da nova conversa ausente');
  // workspace
  await page.locator('.context-row').nth(0).click();
  await page.waitForSelector('.sheet--picker', { timeout: 5000 });
  await sleep(220);
  assert((await page.locator('.picker-item').count()) >= 4, 'picker de workspace deveria listar workspaces');
  await page.locator('.picker-item', { hasText: 'zerith' }).first().click();
  await waitSheetClosed('.sheet--picker');
  await sleep(200);
  assert((await txt('.context-row').catch(() => '')) === '' || (await page.locator('.context-row').nth(0).textContent()).includes('zerith'), 'workspace não foi atualizado');
  // modelo
  await page.locator('.context-row').nth(1).click();
  await page.waitForSelector('.sheet--picker', { timeout: 5000 });
  await sleep(220);
  assert((await page.locator('.picker-item--model').count()) === 4, 'picker de modelo deveria listar 4 modelos');
  await page.locator('.picker-item--model', { hasText: 'Claude Sonnet 4.6' }).click();
  await waitSheetClosed('.sheet--picker');
  await sleep(200);
  assert((await page.locator('.context-row').nth(1).textContent()).includes('Claude Sonnet 4.6'), 'modelo não foi atualizado');
  // título + mensagem
  await page.locator('#new-conv-title').fill('Monitoramento do enlace SP–RJ');
  await page.locator('#new-conv-message').fill('Revise o código do cache de sessões do gateway e aplique o patch com lock. Rode os testes do session-cache também.');
  await sleep(150);
  await page.screenshot({ path: path.join(SCREEN_DIR, 'nova-conversa-preenchida.png') });
  await page.locator('.new-submit').click();
  await page.waitForSelector('.chat-screen .assistant-msg--live', { timeout: 10000 });
  assert(page.url().includes('#/chat/demo-'), 'deveria navegar para a conversa criada');
  assert((await page.locator('.chat-title').textContent()).includes('Monitoramento do enlace SP–RJ'), 'título da nova conversa incorreto no header');
  const userBubble = await txt('.msg-row--user');
  assert(userBubble.includes('cache de sessões'), 'mensagem otimista do usuário ausente');
  // roteiro de código pede aprovação de edição
  await page.waitForSelector('.sheet--approval', { timeout: 14000 });
  await sleep(250);
  const sheetText = await txt('.sheet--approval');
  assert(sheetText.includes('Editar arquivo'), 'aprovação de edição deveria dizer "Editar arquivo"');
  assert(sheetText.includes('session-cache.ts'), 'resumo deveria citar session-cache.ts');
  assert(sheetText.includes('Permitir sempre neste projeto · escrita no workspace'), `escopo always inesperado: ${sheetText.slice(0, 220)}`);
  await page.locator('.approval-option--primary').click();
  await page.waitForSelector('.sheet-result--ok', { timeout: 4000 });
  await waitSheetClosed('.sheet--approval');
  await page.waitForSelector('.assistant-msg--live .md', { timeout: 16000 });
  await waitDone();
  await sleep(600);
  const liveText = await txt('.assistant-msg--live');
  assert(liveText.includes('condição de corrida'), 'resposta do roteiro de código ausente');
  assert(liveText.includes('18 passed'), 'resultado dos testes ausente');
  assert(liveText.includes('Tarefas'), 'tarefas do roteiro de código ausentes');
  assert(liveText.includes('revisor-seguranca'), 'subagente do roteiro de código ausente');
  assert((await txt('.assistant-msg--live .assistant-meta')).includes('Claude Sonnet 4.6'), 'meta deveria citar Claude Sonnet 4.6');
  assert(liveText.includes('Permitida uma vez'), 'chip de aprovação "Permitida uma vez" ausente');
  await page.screenshot({ path: path.join(SCREEN_DIR, 'nova-conversa-concluida.png') });
});

await step('Voltar à Home: nova sessão no topo com título/modelo corretos', async () => {
  await page.locator('.chat-back').click();
  await page.waitForSelector('.home-screen .session-card', { timeout: 8000 });
  await sleep(500);
  const cards = await page.locator('.session-card').count();
  assert(cards === 7, `home deveria ter 7 sessões, tem ${cards}`);
  const first = await page.locator('.session-card').first().textContent();
  assert(first.includes('Monitoramento do enlace SP–RJ'), 'nova sessão deveria estar no topo');
  assert(first.includes('Sonnet 4.6'), 'modelo da nova sessão deveria ser exibido');
  await page.screenshot({ path: path.join(SCREEN_DIR, 'home-com-nova-sessao.png') });
});

// ── 6. Renomear, trocar modelo, excluir ────────────────────────────────────
await step('Renomear pelo título e alterar modelo pelo menu', async () => {
  await page.locator('.session-card').first().click();
  await page.waitForSelector('.chat-screen .assistant-msg', { timeout: 10000 });
  await sleep(400);
  // renomear tocando no título
  await page.locator('.chat-title-btn').click();
  await page.waitForSelector('.sheet--form .rename-input', { timeout: 5000 });
  await sleep(250);
  const active = await page.evaluate(() => document.activeElement && document.activeElement.classList.contains('rename-input'));
  assert(active, 'input de renomear deveria receber foco');
  await page.locator('.rename-input').fill('Enlace SP–RJ — revisão do cache');
  await page.locator('.sheet--form .btn--primary').click();
  await page.waitForSelector('.sheet--form', { state: 'detached', timeout: 5000 });
  await sleep(350);
  assert((await txt('.chat-title')).includes('Enlace SP–RJ — revisão do cache'), 'título não foi atualizado no header');
  let t = await toast();
  assert(t.includes('Título atualizado'), `toast de renomear inesperado: ${t}`);
  // menu → alterar modelo
  await page.locator('.chat-header button[aria-label="Mais opções da conversa"]').click();
  await page.waitForSelector('.sheet--menu', { timeout: 5000 });
  await sleep(220);
  assert((await page.locator('.menu-item').count()) === 5, 'menu deveria ter 5 ações');
  await page.locator('.menu-item', { hasText: 'Alterar modelo' }).click();
  await page.waitForSelector('.sheet--picker', { timeout: 5000 });
  await sleep(250);
  await page.locator('.picker-item--model', { hasText: 'Gemini 3.1 Pro' }).click();
  await waitSheetClosed('.sheet--picker');
  await sleep(500);
  t = await toast();
  assert(t.includes('Gemini 3.1 Pro'), `toast de troca de modelo inesperado: ${t}`);
  assert((await txt('.chat-subtitle')).includes('Gemini 3.1 Pro'), 'subtítulo deveria mostrar o novo modelo');
  await page.screenshot({ path: path.join(SCREEN_DIR, 'renomeada-e-modelo.png') });
});

await step('Excluir: confirmação, cancelar mantém, confirmar remove e volta à Home', async () => {
  await page.locator('.chat-header button[aria-label="Mais opções da conversa"]').click();
  await page.waitForSelector('.sheet--menu', { timeout: 5000 });
  await sleep(200);
  await page.locator('.menu-item', { hasText: 'Excluir conversa' }).click();
  await page.waitForSelector('.sheet--confirm', { timeout: 5000 });
  await sleep(250);
  const confirmText = await txt('.sheet--confirm');
  assert(confirmText.includes('Excluir esta conversa?'), 'confirmação de exclusão ausente');
  assert(confirmText.includes('Não é possível desfazer'), 'aviso de irreversibilidade ausente');
  await page.locator('.sheet--confirm .btn--ghost').click();
  await waitSheetClosed('.sheet--confirm');
  assert(page.url().includes('#/chat/'), 'cancelar não deveria sair da conversa');
  // agora excluir de verdade
  await page.locator('.chat-header button[aria-label="Mais opções da conversa"]').click();
  await page.waitForSelector('.sheet--menu', { timeout: 5000 });
  await sleep(200);
  await page.locator('.menu-item', { hasText: 'Excluir conversa' }).click();
  await page.waitForSelector('.sheet--confirm', { timeout: 5000 });
  await sleep(200);
  await page.screenshot({ path: path.join(SCREEN_DIR, 'confirmar-exclusao.png') });
  await page.locator('.sheet--confirm .btn--danger').click();
  await page.waitForSelector('.home-screen .session-card', { timeout: 8000 });
  await sleep(500);
  const t = await toast();
  assert(t.includes('Conversa excluída'), `toast de exclusão inesperado: ${t}`);
  const cards = await page.locator('.session-card').count();
  assert(cards === 6, `após excluir deveria haver 6 sessões, há ${cards}`);
  const titles = await page.locator('.session-title').allTextContents();
  assert(!titles.some((x) => x.includes('Enlace SP–RJ')), 'sessão excluída ainda aparece na Home');
});

// ── 7. Ajustes, tema, demo, onboarding, deep link ──────────────────────────
await step('Ajustes: cartão de conexão, tema claro/escuro e hápticos', async () => {
  await page.locator('.tabbar-item[aria-label="Ajustes"]').click();
  await page.waitForSelector('.settings-screen .conn-card', { timeout: 10000 });
  await sleep(500);
  const conn = await txt('.conn-card');
  assert(conn.includes('iPhone de Marina'), 'cartão deveria citar o iPhone');
  assert(conn.includes('PC-Marina'), 'cartão deveria citar o PC');
  assert(conn.includes('Windows'), 'cartão deveria citar o SO do PC');
  assert(conn.includes('https://demo.zerith.app'), 'cartão deveria mostrar o gateway');
  assert(conn.includes('Workspace padrão'), 'cartão deveria mostrar o workspace padrão');
  assert(conn.includes('Tudo conectado'), 'status conectado ausente');
  assert((await page.locator('.theme-seg-item').count()) === 3, 'seletor de tema deveria ter 3 opções');
  // tema claro
  await page.locator('.theme-seg-item', { hasText: 'Claro' }).click();
  await sleep(400);
  assert((await page.evaluate(() => document.documentElement.dataset.theme)) === 'light', 'data-theme deveria virar light');
  assert((await page.locator('.theme-seg-item[aria-checked="true"]').textContent()).includes('Claro'), 'opção Claro deveria estar ativa');
  assert((await page.evaluate(() => document.querySelector('meta[name="theme-color"]').getAttribute('content'))) === '#eef2fa', 'theme-color claro não aplicado');
  await page.screenshot({ path: path.join(SCREEN_DIR, 'ajustes-claro.png') });
  // automático (contexto escuro → dark)
  await page.locator('.theme-seg-item', { hasText: 'Automático' }).click();
  await sleep(350);
  assert((await page.evaluate(() => document.documentElement.dataset.theme)) === 'dark', 'Automático com sistema escuro deveria resolver dark');
  await page.locator('.theme-seg-item', { hasText: 'Escuro' }).click();
  await sleep(200);
  // hápticos (a tela de Segurança tem um segundo switch — o do bloqueio do app)
  const sw = page.locator('.switch[aria-label="Vibração e hápticos"]');
  assert((await sw.getAttribute('aria-checked')) === 'true', 'switch de hápticos deveria iniciar ligado');
  await sw.click();
  await sleep(200);
  assert((await sw.getAttribute('aria-checked')) === 'false', 'switch de hápticos deveria desligar');
  assert((await page.evaluate(() => localStorage.getItem('zerith.haptics'))) === '0', 'preferência de hápticos não persistiu');
  await sw.click();
  await sleep(150);
  assert((await page.evaluate(() => localStorage.getItem('zerith.haptics'))) === '1', 'preferência de hápticos não religou');
  // persistência do tema entre reloads
  await page.locator('.theme-seg-item', { hasText: 'Claro' }).click();
  await sleep(250);
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('.settings-screen .conn-card', { timeout: 12000 }).catch(() => {});
  await sleep(400);
  // reload cai em #/settings (hash preservado) ou home — ambos devem respeitar light
  assert((await page.evaluate(() => document.documentElement.dataset.theme)) === 'light', 'tema claro não persistiu após reload');
  await page.evaluate(() => localStorage.setItem('zerith.theme', 'dark'));
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('.settings-screen .conn-card', { timeout: 10000 });
  await sleep(450);
  assert((await page.evaluate(() => document.documentElement.dataset.theme)) === 'dark', 'tema escuro não aplicado');
});

await step('Sair da demonstração → onboarding com aviso → voltar à demo', async () => {
  await page.locator('.conn-demo-exit').click();
  await page.waitForSelector('.onboarding-screen .pair-card', { timeout: 8000 });
  await sleep(450);
  assert(page.url().includes('#/onboarding'), 'deveria ir para #/onboarding');
  const info = await txt('.ob-alert--info');
  assert(info.includes('saiu da demonstração'), `aviso de saída da demo ausente: ${info}`);
  // deep link (modo demonstração): pré-preenche e avisa
  await page.evaluate(() => {
    window.__zerithDeepLink('zerith://pair?code=K7M4-P9QX');
  });
  await sleep(600);
  const urlVal = await page.locator('#pair-url').inputValue();
  const codeVal = await page.locator('#pair-code').inputValue();
  assert(urlVal === '', `deep link só com código não deveria inventar URL (${urlVal})`);
  assert(codeVal === 'K7M4-P9QX', `deep link não preencheu código (${codeVal})`);
  // onboarding em modo real (demo=0) para testar validação e deep link url+code
  await page.goto(`${BASE}/?demo=0&onboarding=1`, { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('.onboarding-screen .pair-card', { timeout: 10000 });
  await sleep(500);
  assert((await page.locator('.ob-top-badge').textContent()).includes('Conexão protegida'), 'badge deveria indicar modo real');
  // validação: campos vazios
  await page.locator('.pair-submit').click();
  await sleep(300);
  assert((await page.locator('.field-error').count()) === 2, 'validação deveria acusar URL e código');
  assert((await page.locator('#pair-url').getAttribute('aria-invalid')) === 'true', 'aria-invalid ausente na URL');
  // URL inválida + código incompleto
  await page.locator('#pair-url').fill('ftp://servidor-invalido');
  await page.locator('#pair-code').fill('ab');
  await page.locator('.pair-submit').click();
  await sleep(300);
  assert((await txt('#pair-url-error')).includes('URL inválida'), 'erro de URL inválida ausente');
  assert((await txt('#pair-code-error')).includes('8 caracteres'), 'erro de código incompleto ausente');
  // código com caracteres proibidos
  await page.locator('#pair-code').fill('ABCO-EFGH');
  await page.locator('.pair-submit').click();
  await sleep(250);
  assert((await txt('#pair-code-error')).includes('não usa as letras I, O'), 'erro de alfabeto do código ausente');
  // deep link no modo real: url+code → pré-preenche e tenta conectar (vai falhar por rede → erro amigável)
  await page.locator('#pair-code').fill('');
  await page.locator('#pair-url').fill('');
  await page.evaluate(() => {
    window.__zerithDeepLink('zerith://pair?url=http%3A%2F%2F127.0.0.1%3A8799%2F&code=K7M4-P9QX');
  });
  await page.waitForSelector('.ob-alert--error', { timeout: 12000 });
  await sleep(300);
  const url2 = await page.locator('#pair-url').inputValue();
  assert(url2 === 'http://127.0.0.1:8799', `deep link url+code não preencheu URL (${url2})`);
  const errText = await txt('.ob-alert--error');
  assert(/Não foi possível|não foi possível|alcançar|conexão/i.test(errText), `erro amigável de rede ausente: ${errText}`);
  await page.screenshot({ path: path.join(SCREEN_DIR, 'onboarding-erro-rede.png') });
  // explorar demonstração a partir do onboarding real
  await page.locator('.demo-entry').click();
  await page.waitForSelector('.home-screen .session-card', { timeout: 12000 });
  await sleep(450);
  assert((await txt('.home-greeting')).includes('Marina'), 'demo deveria abrir na Home após Explorar demonstração');
});

// ── 8. Console ─────────────────────────────────────────────────────────────
await step('Sem erros de console ou pageerror durante todo o fluxo', async () => {
  assert(consoleErrors.length === 0, `erros de console: ${consoleErrors.slice(0, 4).join(' | ')}`);
  assert(pageErrors.length === 0, `pageerrors: ${pageErrors.slice(0, 4).join(' | ')}`);
});

await browser.close();

const report = { at: new Date().toISOString(), base: BASE, passed: passed.length, failed, consoleErrors, pageErrors, expectedNetworkNoise };
fs.writeFileSync(path.join(ROOT, 'previews', 'e2e-report.json'), JSON.stringify(report, null, 2));
console.log(`\n${failed.length ? '❌' : '✅'} E2E demo: ${passed.length} passos OK, ${failed.length} falha(s).`);
if (failed.length) console.log(failed.map((f) => ` - ${f.name}: ${f.error}`).join('\n'));
process.exit(failed.length ? 1 : 0);
