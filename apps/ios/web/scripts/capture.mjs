#!/usr/bin/env node
/**
 * Captura screenshots reais do app (demo) com Edge headless via playwright-core.
 *
 * Uso:
 *   node scripts/capture.mjs                 # captura o conjunto completo em previews/
 *   node scripts/capture.mjs --only home     # só as telas cujo nome contém "home"
 *   node scripts/capture.mjs --base http://127.0.0.1:8795 --out previews
 *
 * Requer o preview rodando (`npm run preview`) em 127.0.0.1:8795.
 * Edge: C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe (ou EDGE_PATH).
 */
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright-core';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(__dirname, '..');
const args = process.argv.slice(2);
function arg(name, fallback) {
  const i = args.indexOf(`--${name}`);
  return i !== -1 && args[i + 1] ? args[i + 1] : fallback;
}
const BASE = arg('base', 'http://127.0.0.1:8795').replace(/\/+$/, '');
const OUT = path.resolve(ROOT, arg('out', 'previews'));
const ONLY = (arg('only', '') || '').split(',').map((s) => s.trim()).filter(Boolean);
const EDGE = process.env.EDGE_PATH || 'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe';
const HEADLESS = arg('headful', '') !== '1';

fs.mkdirSync(OUT, { recursive: true });

const DEVICES = {
  standard: { width: 390, height: 844, dpr: 2 },
  se: { width: 375, height: 667, dpr: 2 },
  promax: { width: 430, height: 932, dpr: 2 },
};

const browser = await chromium.launch({
  executablePath: EDGE,
  headless: HEADLESS,
  args: ['--disable-gpu', '--hide-scrollbars', '--force-color-profile=srgb', '--font-render-hinting=none'],
});

const results = [];
const consoleErrors = [];

async function newPage(device = 'standard', opts = {}) {
  const d = DEVICES[device] || DEVICES.standard;
  const ctx = await browser.newContext({
    viewport: { width: d.width, height: d.height },
    deviceScaleFactor: d.dpr,
    isMobile: true,
    hasTouch: true,
    locale: 'pt-BR',
    timezoneId: 'America/Bahia',
    reducedMotion: opts.reducedMotion || 'reduce',
    colorScheme: opts.colorScheme || 'dark',
  });
  const page = await ctx.newPage();
  page.on('console', (m) => {
    if (m.type() === 'error') consoleErrors.push(`[${device}] ${m.text()}`);
  });
  page.on('pageerror', (e) => consoleErrors.push(`[pageerror][${device}] ${e.message}`));
  return { ctx, page };
}

async function shot(page, name, opts = {}) {
  if (ONLY.length && !ONLY.some((o) => name.startsWith(o))) return;
  await page.waitForTimeout(opts.settle ?? 380);
  const file = path.join(OUT, `${name}.png`);
  await page.screenshot({ path: file, animations: 'disabled', caret: 'initial' });
  const size = await page.evaluate(() => ({ w: window.innerWidth, h: window.innerHeight }));
  // Manifesto portátil: caminho relativo à pasta de saída (nada de drive/diretório pessoal).
  results.push({ name, file: `${name}.png`, viewport: size });
  console.log(`✓ ${name}.png (${size.w}×${size.h})`);
}

async function openDemo(page, query = '?demo=1') {
  await page.goto(`${BASE}/${query}`, { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('.home-screen .session-card', { timeout: 15000 });
  await page.evaluate(() => document.fonts && document.fonts.ready);
  await page.waitForTimeout(450);
}

async function waitChatReady(page) {
  await page.waitForSelector('.chat-screen .assistant-msg', { timeout: 12000 });
  await page.waitForTimeout(350);
}

async function sendMessage(page, text) {
  const ta = page.locator('.composer-input');
  await ta.click();
  await ta.fill(text);
  await page.locator('.composer-send:not(:disabled)').click();
}

/** `id` é o começo do nome do PNG (ex.: "04-chat-streaming"); "--only 04" casa. */
const want = (id) => !ONLY.length || ONLY.some((o) => id.startsWith(o));

// ── 1. Onboarding ──────────────────────────────────────────────────────────
if (want('01-onboarding')) {
  for (const [device, name] of [
    ['standard', '01-onboarding'],
    ['se', '11-onboarding-se-375'],
    ['promax', '12-onboarding-promax'],
  ]) {
    const { ctx, page } = await newPage(device);
    await page.goto(`${BASE}/?demo=0&onboarding=1`, { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('.pair-card', { timeout: 12000 });
    await page.evaluate(() => document.fonts && document.fonts.ready);
    await page.waitForTimeout(800);
    await shot(page, name, { settle: 250 });
    await ctx.close();
  }
}

// ── 2. Home + chat (histórico) ─────────────────────────────────────────────
if (want('02-home') || want('03-chat') || want('10-home-se-375') || want('12-home-promax')) {
  const { ctx, page } = await newPage('standard');
  await openDemo(page);
  await shot(page, '02-home', { settle: 150 });
  await ctx.close();
}

if (want('10-home-se-375')) {
  const { ctx, page } = await newPage('se');
  await openDemo(page);
  await shot(page, '10-home-se-375', { settle: 200 });
  await ctx.close();
}

if (want('12-home-promax')) {
  const { ctx, page } = await newPage('promax');
  await openDemo(page);
  await shot(page, '12-home-promax', { settle: 200 });
  await ctx.close();
}

if (want('03-chat') || want('13-chat-tema-claro')) {
  const { ctx, page } = await newPage('standard');
  await openDemo(page);
  await page.locator('.session-card', { hasText: 'Diagnóstico de queda de BGP' }).click();
  await waitChatReady(page);
  await shot(page, '03-chat', { settle: 300 });
  await ctx.close();
}

// ── 4. Fluxo ao vivo: envio → raciocínio/ferramenta → aprovação → conclusão ─
let flow = null;
if (want('04-chat-streaming') || want('05-aprovacao') || want('15-aprovacao-enviada') || want('16-chat-final') || want('17-chat-streaming-texto')) {
  const { ctx, page } = await newPage('standard');
  flow = { ctx, page };
  await openDemo(page);
  // Abre a conversa de BGP e envia um pedido que dispara o roteiro de diagnóstico
  await page.locator('.session-card', { hasText: 'Diagnóstico de queda de BGP' }).click();
  await waitChatReady(page);
  await sendMessage(page, 'A sessão BGP do PoP Norte oscilou de novo agora há pouco. Pode investigar e aplicar o hold-time de 90 s?');

  if (want('04-chat-streaming')) {
    // espera o card de ferramenta em execução com saída ao vivo (streaming visível)
    await page.waitForSelector('.assistant-msg--live .tool-card--running .tool-pre--out', { timeout: 12000 });
    await page.waitForTimeout(140);
    await shot(page, '04-chat-streaming', { settle: 30 });
  }
  // espera a aprovação
  await page.waitForSelector('.sheet--approval', { timeout: 15000 });
  await page.waitForTimeout(450);
  if (want('05-aprovacao')) await shot(page, '05-aprovacao', { settle: 100 });
  if (want('15-aprovacao-enviada')) {
    await page.locator('.approval-option--primary').click();
    await page.waitForSelector('.sheet-result--ok', { timeout: 5000 });
    await shot(page, '15-aprovacao-enviada', { settle: 30 });
  } else {
    await page.locator('.approval-option--primary').click();
  }
  // continuação: captura o streaming de texto durante a resposta final
  if (want('17-chat-streaming-texto')) {
    await page.waitForSelector('.assistant-msg--live .md', { timeout: 15000 });
    await page.waitForTimeout(1250);
    await shot(page, '17-chat-streaming-texto', { settle: 100 });
  }
  // conclusão
  await page.waitForSelector('.assistant-msg--live .tool-card--ok', { timeout: 12000 });
  await page.waitForSelector('.assistant-msg--live .assistant-foot', { timeout: 25000 });
  await page.waitForTimeout(700);
  if (want('16-chat-final')) await shot(page, '16-chat-final', { settle: 200 });
}

// ── Rede: vários equipamentos, ao vivo e com as ações abertas ───────────────
if (want('48-rede')) {
  for (const theme of ['dark', 'light']) {
    const { ctx, page } = await newPage('standard');
    await page.addInitScript((t) => window.localStorage.setItem('zerith.theme', t), theme);
    await openDemo(page);
    await page.locator('.session-card', { hasText: 'Diagnóstico de queda de BGP' }).click();
    await waitChatReady(page);
    await sendMessage(page, 'As rotas OSPF entre o core e a borda não entram.');
    await page.waitForSelector('.steps .tool-card--running .tool-pre--out', { timeout: 12000 });
    await page.waitForTimeout(500);
    await shot(page, `48-rede-ao-vivo-${theme}`, { settle: 30 });
    await page.waitForSelector('.assistant-msg--live .assistant-foot', { timeout: 20000 });
    await page.locator('.assistant-msg--live .steps-head').click();
    await page.locator('.assistant-msg--live .tool-head').nth(2).click();
    await shot(page, `48-rede-aberto-${theme}`, { settle: 400 });
    await ctx.close();
  }
}

// ── 6. Pergunta (ask_user) ─────────────────────────────────────────────────
if (flow && want('06-pergunta')) {
  const { page } = flow;
  // garante que não há turno ativo; envia uma pergunta que dispara ask_user
  const stop = page.locator('.composer-stop');
  if (await stop.count()) {
    await stop.click().catch(() => {});
    await page.waitForTimeout(900);
  }
  await sendMessage(page, 'Qual é a melhor janela de manutenção para aplicar a mudança do BGP? Preciso decidir hoje.');
  await page.waitForSelector('.sheet--question', { timeout: 15000 });
  await page.waitForTimeout(500);
  await shot(page, '06-pergunta', { settle: 100 });
  // escolhe a primeira opção para capturar o estado selecionado
  await page.locator('.q-option').first().click();
  await shot(page, '18-pergunta-selecionada', { settle: 160 });
  // responde todas as etapas
  await page.locator('.q-next').click();
  await page.waitForTimeout(350);
  await shot(page, '19-pergunta-etapa-2', { settle: 160 });
  await page.locator('.q-option').first().click();
  await page.locator('.q-next').click();
  await page.waitForTimeout(350);
  await page.locator('.q-option').first().click();
  await page.locator('.q-next').click();
  await page.waitForSelector('.assistant-msg--live .assistant-foot', { timeout: 20000 }).catch(() => {});
  await page.waitForTimeout(600);
  await shot(page, '20-chat-apos-pergunta', { settle: 150 });
}

// ── 7. Ajustes / nova conversa / tema claro ────────────────────────────────
if (want('07-ajustes') || want('08-nova-conversa') || want('09-tema-claro') || want('13-chat-tema-claro')) {
  let ctx, page;
  if (flow && want('07-ajustes')) {
    ({ ctx, page } = flow);
  } else {
    ({ ctx, page } = await newPage('standard'));
  }
  if (!flow || !want('07-ajustes')) {
    await openDemo(page);
  }

  if (want('08-nova-conversa')) {
    // Nova conversa com sugestão preenchida
    await page.goto(`${BASE}/?demo=1#/new`, { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('.new-form', { timeout: 12000 }).catch(async () => {
      await page.locator('.fab').click();
      await page.waitForSelector('.new-form', { timeout: 8000 });
    });
    await page.waitForTimeout(400);
    await page.locator('.suggestion-row .suggestion-chip').first().click();
    await page.waitForTimeout(250);
    await shot(page, '08-nova-conversa', { settle: 200 });
    if (want('21-escolher-modelo')) {
      await page.locator('.context-row').nth(1).click();
      await page.waitForSelector('.sheet--picker', { timeout: 5000 });
      await shot(page, '21-escolher-modelo', { settle: 200 });
      await page.keyboard.press('Escape');
      await page.waitForTimeout(200);
    }
  }

  if (want('07-ajustes')) {
    await page.goto(`${BASE}/?demo=1#/home`, { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('.session-card', { timeout: 10000 });
    await page.locator('.tabbar-item[aria-label="Ajustes"]').click();
    await page.waitForSelector('.settings-screen .conn-card', { timeout: 10000 });
    await page.waitForTimeout(500);
    await shot(page, '07-ajustes', { settle: 250 });
    // rola para mostrar aparência/sobre/segurança
    await page.locator('.settings-scroll').evaluate((el) => el.scrollTo({ top: 520, behavior: 'instant' }));
    await page.waitForTimeout(250);
    await shot(page, '07b-ajustes-aparencia', { settle: 180 });
    await page.locator('.settings-scroll').evaluate((el) => el.scrollTo({ top: 1080, behavior: 'instant' }));
    await page.waitForTimeout(250);
    await shot(page, '07c-ajustes-sobre-seguranca', { settle: 180 });

    // Tema claro nas Ajustes
    await page.locator('.theme-seg-item', { hasText: 'Claro' }).click();
    await page.waitForTimeout(450);
    await shot(page, '22-ajustes-tema-claro', { settle: 220 });
  }

  if (want('09-tema-claro')) {
    // Home no tema claro
    await page.goto(`${BASE}/?demo=1#/home`, { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('.session-card', { timeout: 10000 });
    await page.waitForTimeout(600);
    await shot(page, '09-tema-claro', { settle: 250 });

    // Chat no tema claro
    await page.locator('.session-card', { hasText: 'Diagnóstico de queda de BGP' }).click();
    await waitChatReady(page);
    await shot(page, '13-chat-tema-claro', { settle: 300 });
    // volta ao escuro para não afetar as próximas capturas
    await page.evaluate(() => {
      try {
        window.localStorage.setItem('zerith.theme', 'dark');
      } catch {}
    });
  }
  await ctx.close();
}

// ── v1.2: tab bar + Inventário + Memória + Uso + Segurança + App Lock ──────
{
  const { ctx, page } = await newPage('standard');
  await openDemo(page);
  await shot(page, '28-tabbar-home', { settle: 450 });

  await page.locator('.tabbar-item[aria-label="Inventário"]').click();
  await page.waitForSelector('.inventory-screen .inv-row', { timeout: 10000 });
  await shot(page, '23-inventario', { settle: 650 });
  await page.locator('.inventory-screen .inv-row').filter({ hasText: 'edge-alfa-01' }).first().click();
  await page.waitForSelector('.sheet--inventory-detail', { timeout: 6000 });
  await shot(page, '24-inventario-detalhe', { settle: 550 });
  await page.locator('.inv-close-btn').click();
  await page.waitForSelector('.sheet--inventory-detail', { state: 'detached', timeout: 6000 });

  await page.locator('.tabbar-item[aria-label="Biblioteca"]').click();
  await page.locator('.lib-tab', { hasText: 'Memória' }).click();
  await page.waitForSelector('.memory-screen .mem-fact', { timeout: 10000 });
  await shot(page, '25-memoria', { settle: 650 });
  await page.locator('#mem-tab-pages').click();
  await page.waitForSelector('.mem-page', { timeout: 6000 });
  await shot(page, '30-memoria-paginas', { settle: 600 });
  await page.locator('#mem-tab-facts').click();
  await page.waitForSelector('.mem-fact', { timeout: 6000 });

  await page.locator('.tabbar-item[aria-label="Uso"]').click();
  await page.waitForSelector('.usage-screen .usage-summary', { timeout: 10000 });
  await shot(page, '26-uso', { settle: 650 });
  await page.locator('.usage-seg .ext-seg-item', { hasText: '7 dias' }).click();
  await page.waitForTimeout(900);
  await shot(page, '31-uso-7dias', { settle: 450 });

  await page.locator('.tabbar-item[aria-label="Ajustes"]').click();
  await page.waitForSelector('.settings-screen .devices-card', { timeout: 10000 });
  await page.locator('.devices-card').scrollIntoViewIfNeeded();
  await page.waitForTimeout(700);
  await shot(page, '27-seguranca', { settle: 550 });
  await ctx.close();
}

// Biblioteca, histórico com ações e informações da conversa, nos dois temas.
for (const theme of ['dark', 'light']) {
  const { ctx, page } = await newPage('standard', { colorScheme: theme });
  await page.addInitScript((t) => {
    try {
      window.localStorage.setItem('zerith.theme', t);
    } catch {}
  }, theme);
  await openDemo(page);
  await shot(page, `40-inicio-${theme}`, { settle: 500 });
  await page.locator('.home-routines').click();
  await page.waitForSelector('.lib-item', { timeout: 8000 });
  await shot(page, `41-rotinas-${theme}`);
  await page.locator('.lib-item').first().click();
  await page.waitForSelector('.sheet--library', { timeout: 6000 });
  await shot(page, `42-rotina-${theme}`, { settle: 500 });
  await page.keyboard.press('Escape');
  await page.locator('.lib-tab', { hasText: 'Skills' }).click();
  await page.waitForSelector('.lib-item', { timeout: 8000 });
  await shot(page, `43-skills-${theme}`);
  await page.locator('.lib-item').first().click();
  await page.waitForSelector('.lib-body', { timeout: 6000 });
  await shot(page, `44-skill-${theme}`, { settle: 500 });
  await page.keyboard.press('Escape');
  await page.locator('.tabbar-item[aria-label="Conversas"]').click();
  await page.locator('.session-card', { hasText: 'Diagnóstico de queda de BGP' }).click();
  await page.waitForSelector('.composer-input', { timeout: 8000 });
  await page.locator('.composer-input').fill('Rode o diagnóstico de novo');
  await page.locator('.composer-send').click();
  await page.waitForSelector('.sheet--approval', { timeout: 20000 });
  await page.locator('.approval-option--primary').first().click();
  await page.waitForSelector('.sheet--approval', { state: 'detached', timeout: 8000 });
  await page.waitForSelector('.assistant-msg--live:not(.is-streaming) .assistant-foot', { timeout: 30000 });
  await shot(page, `45-chat-concluido-${theme}`, { settle: 900 });
  await page.locator('.chat-ctx').click();
  await page.waitForSelector('.insight-rows', { timeout: 6000 });
  await shot(page, `46-informacoes-${theme}`, { settle: 500 });
  await page.keyboard.press('Escape');
  // reabrindo, o turno vem do histórico
  await page.locator('.chat-back').click();
  await page.locator('.session-card', { hasText: 'Diagnóstico de queda de BGP' }).click();
  await page.waitForSelector('.steps-head', { timeout: 8000 });
  await page.locator('.steps-head').last().click();
  await page.locator('.steps-head').last().scrollIntoViewIfNeeded();
  await shot(page, `47-historico-acoes-${theme}`, { settle: 600 });
  await ctx.close();
}

// App Lock: preferência zerith.appLock=1 (no navegador sem bridge usa liberação local)
{
  const { ctx, page } = await newPage('standard');
  await page.addInitScript(() => {
    try {
      window.localStorage.setItem('zerith.appLock', '1');
    } catch {}
  });
  await openDemo(page);
  await page.waitForSelector('.app-lock', { timeout: 8000 });
  await shot(page, '29-app-lock', { settle: 650 });
  await page.locator('.app-lock-unlock').click();
  await page.waitForSelector('.app-lock', { state: 'detached', timeout: 6000 });
  await page.waitForTimeout(350);
  await shot(page, '32-app-lock-desbloqueado', { settle: 300 });
  await ctx.close();
}

await browser.close();

fs.writeFileSync(path.join(OUT, 'capture-manifest.json'), JSON.stringify({ generatedAt: new Date().toISOString(), base: BASE, results, consoleErrors }, null, 2));
if (consoleErrors.length) {
  console.log('\n⚠ erros de console capturados:');
  for (const e of consoleErrors) console.log('  ' + e);
}
console.log(`\n${results.length} screenshot(s) em ${OUT}`);
process.exit(0);
