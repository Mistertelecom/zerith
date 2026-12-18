import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';

import {
  setupGateway, request, pairDevice, MockAgent, AGENT_TOKEN, sleep, waitUntil, logText,
} from './helpers.mjs';
import { safeEqualSecrets, parseBearer, normalizePairCode, formatPairCode, generatePairCodeRaw, sanitizeText, PAIR_ALPHABET } from '../src/util.mjs';

test('comparação timing-safe, parse de Bearer e normalização de código (unidade)', () => {
  assert.equal(safeEqualSecrets('segredo-abcdefghijklmnopqrstuvwxyz', 'segredo-abcdefghijklmnopqrstuvwxyz'), true);
  assert.equal(safeEqualSecrets('segredo-abcdefghijklmnopqrstuvwxyz', 'segredo-abcdefghijklmnopqrstuvwxyZ'), false);
  assert.equal(safeEqualSecrets('curto', 'curto-mais-longo'), false);
  assert.equal(safeEqualSecrets('', ''), true);
  assert.equal(safeEqualSecrets(undefined, 'x'), false);

  assert.equal(parseBearer('Bearer abc'), 'abc');
  assert.equal(parseBearer('bearer abc'), 'abc');
  assert.equal(parseBearer('BEARER   abc  '), 'abc');
  assert.equal(parseBearer('Basic abc'), null);
  assert.equal(parseBearer('Bearer'), null);
  assert.equal(parseBearer('Bearer a b'), null);
  assert.equal(parseBearer(undefined), null);

  assert.equal(normalizePairCode('abcd-efgh'), 'ABCDEFGH');
  assert.equal(normalizePairCode('  AB CD - EF GH '), 'ABCDEFGH');
  assert.equal(normalizePairCode('ABCD-EFG'), null);
  assert.equal(normalizePairCode('ABCD-EFGI'), null);
  assert.equal(normalizePairCode(123), null);
  assert.equal(PAIR_ALPHABET.length, 32);
  for (const ch of 'IO01') assert.ok(!PAIR_ALPHABET.includes(ch));
  const raw = generatePairCodeRaw();
  assert.match(formatPairCode(raw), /^[A-Z2-9]{4}-[A-Z2-9]{4}$/);
  assert.equal(sanitizeText('  a\u0000\u202Eb  ', { max: 10 }), 'a b');
});

test('rotas de dispositivo exigem Bearer do dispositivo; token do agente não serve', async (t) => {
  const ctx = await setupGateway(t);
  const { deviceToken } = await pairDevice(ctx.base);

  for (const [name, opts] of [
    ['sem Authorization', {}],
    ['token inválido', { token: 'token-invalido-qualquer' }],
    ['token do agente', { token: AGENT_TOKEN }],
    ['esquema errado', { headers: { Authorization: `Basic ${deviceToken}` } }],
    ['Bearer vazio', { headers: { Authorization: 'Bearer ' } }],
    ['token com sufixo', { token: `${deviceToken}x` }],
    ['token truncado', { token: deviceToken.slice(0, -1) }],
  ]) {
    const res = await request(ctx.base, '/v1/me', opts);
    assert.equal(res.status, 401, `${name} deveria ser 401`);
    assert.equal(res.json.code, 'unauthorized', name);
    assert.equal(typeof res.json.error, 'string');
    assert.equal(res.headers.get('access-control-allow-origin'), '*');
    assert.match(res.headers.get('content-type'), /^application\/json/);
  }

  // Token válido funciona.
  assert.equal((await request(ctx.base, '/v1/me', { token: deviceToken })).status, 200);
});

test('Bearer inválido/ausente em /agent/* → 401; token de dispositivo não autentica agente', async (t) => {
  const ctx = await setupGateway(t);
  const { deviceToken } = await pairDevice(ctx.base);
  const routes = [
    ['/agent/poll', { agent: { name: 'x' }, waitMs: 0 }],
    ['/agent/respond', { id: 'cmd_x', status: 200, body: '' }],
    ['/agent/events', { turnId: 'turno1', type: 'delta', data: { text: 'oi' } }],
    ['/v1/pairing-codes', {}],
  ];
  for (const [pathname, body] of routes) {
    for (const [name, opts] of [
      ['sem token', {}],
      ['token aleatório', { agentToken: 'nao-e-o-token-do-agente-0123456789abcdef' }],
      ['token de dispositivo', { agentToken: deviceToken }],
      ['token do agente com 1 char a mais', { agentToken: `${AGENT_TOKEN}x` }],
      ['esquema Basic', { headers: { Authorization: `Basic ${AGENT_TOKEN}` }, agentToken: undefined }],
    ]) {
      const res = await request(ctx.base, pathname, { method: 'POST', body, ...opts });
      assert.equal(res.status, 401, `${pathname} ${name}`);
      assert.equal(res.json.code, 'unauthorized', `${pathname} ${name}`);
      assert.equal(res.headers.get('access-control-allow-origin'), '*');
    }
  }
  // Nada foi enfileirado/entregue e o stream não recebeu eventos.
  assert.equal(ctx.gw.inflight.size, 0);
  assert.equal(ctx.gw.streams.stats().streams, 0);
  const state = JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8'));
  assert.equal(state.devices.length, 1);
});

test('SSE exige Bearer do dispositivo (401 JSON, não text/event-stream)', async (t) => {
  const ctx = await setupGateway(t);
  await pairDevice(ctx.base);
  const noAuth = await request(ctx.base, '/v1/turns/abc/events');
  assert.equal(noAuth.status, 401);
  assert.equal(noAuth.json.code, 'unauthorized');
  assert.match(noAuth.headers.get('content-type'), /^application\/json/);
  const wrong = await request(ctx.base, '/v1/turns/abc/events', { token: 'errado' });
  assert.equal(wrong.status, 401);
  const agentToken = await request(ctx.base, '/v1/turns/abc/events', { token: AGENT_TOKEN });
  assert.equal(agentToken.status, 401);
});

test('encaminhamento autentica antes de enfileirar: sem token → 401 e o agente não recebe nada', async (t) => {
  const ctx = await setupGateway(t);
  const agent = new MockAgent(ctx.base);
  t.after(() => agent.stop());
  await agent.start();
  const { deviceToken } = await pairDevice(ctx.base);

  const noAuth = await request(ctx.base, '/v1/sessions');
  assert.equal(noAuth.status, 401);
  assert.equal(noAuth.json.code, 'unauthorized');
  const wrong = await request(ctx.base, '/v1/sessions', { token: 'errado' });
  assert.equal(wrong.status, 401);
  await sleep(60);
  assert.equal(agent.commands.length, 0, 'nenhum comando pode ser encaminhado sem auth de dispositivo');
  assert.equal(ctx.gw.inflight.size, 0);

  // Com token válido, encaminha.
  const ok = await request(ctx.base, '/v1/sessions', { token: deviceToken });
  assert.equal(ok.status, 200);
  assert.equal(agent.commands.length, 1);
  await agent.stop();
});

test('rotas inexistentes, métodos errados e rotas local-only (não encaminhadas)', async (t) => {
  const ctx = await setupGateway(t);
  const { deviceToken } = await pairDevice(ctx.base);
  const agent = new MockAgent(ctx.base);
  t.after(() => agent.stop());
  await agent.start();

  // Públicas desconhecidas → 404 JSON com CORS, sem auth.
  for (const pathname of ['/', '/nope', '/v1x', '/agent/desconhecida', '/v1', '/healthz/extra']) {
    const res = await request(ctx.base, pathname);
    assert.equal(res.status, 404, pathname);
    assert.equal(res.json.code, 'not_found', pathname);
    assert.equal(res.headers.get('access-control-allow-origin'), '*', pathname);
    assert.match(res.headers.get('content-type'), /^application\/json/, pathname);
  }

  // Rotas exclusivas da API local do PC nunca são encaminhadas ao agente.
  for (const [method, pathname] of [['GET', '/v1/health'], ['POST', '/v1/pairing'], ['GET', '/v1/health?x=1']]) {
    const res = await request(ctx.base, pathname, { method, token: deviceToken, body: method === 'POST' ? {} : undefined });
    assert.equal(res.status, 404, `${method} ${pathname}`);
    assert.equal(res.json.code, 'not_found');
  }
  await sleep(60);
  assert.equal(agent.commands.length, 0, '/v1/health e /v1/pairing não podem ser encaminhadas');
  assert.equal(ctx.gw.inflight.size, 0);

  // Rota /v1/* desconhecida, porém autenticada, é encaminhada ao PC (que decide o 404).
  agent.handler = (cmd) => ({ status: 404, headers: { 'content-type': 'application/json; charset=utf-8' }, body: JSON.stringify({ error: 'Sessão não encontrada.', code: 'not_found', via: 'pc', path: cmd.path }) });
  const unknown = await request(ctx.base, '/v1/nao-existe?x=1', { token: deviceToken });
  assert.equal(unknown.status, 404);
  assert.equal(unknown.json.via, 'pc');
  assert.equal(unknown.json.path, '/v1/nao-existe?x=1');
  assert.equal(agent.commands.length, 1);

  // Métodos não suportados nas rotas do gateway → 405 com Allow.
  for (const [method, pathname, allow] of [
    ['POST', '/healthz', 'GET'], ['DELETE', '/v1/ping', 'GET'], ['PUT', '/v1/me', 'GET'],
    ['GET', '/v1/pair', 'POST'], ['DELETE', '/v1/pairing-codes', 'POST'],
    ['GET', '/agent/poll', 'POST'], ['PUT', '/agent/respond', 'POST'], ['GET', '/agent/events', 'POST'],
  ]) {
    const res = await request(ctx.base, pathname, { method, token: deviceToken, agentToken: AGENT_TOKEN });
    assert.equal(res.status, 405, `${method} ${pathname}`);
    assert.equal(res.json.code, 'method_not_allowed');
    assert.equal(res.headers.get('allow'), allow);
    assert.equal(res.headers.get('access-control-allow-origin'), '*');
  }
  await agent.stop();
});

test('CORS: OPTIONS → 204 com cabeçalhos exatos; respostas de erro também têm CORS e cabeçalhos de segurança', async (t) => {
  const ctx = await setupGateway(t);
  const security = {
    'x-content-type-options': 'nosniff',
    'x-frame-options': 'DENY',
    'referrer-policy': 'no-referrer',
    'permissions-policy': 'camera=(),microphone=(),geolocation=()',
  };
  const assertSecurity = (headers, label) => {
    for (const [name, value] of Object.entries(security)) assert.equal(headers.get(name), value, `${label}: ${name}`);
    // publicUrl http (dev/testes): sem HSTS.
    assert.equal(headers.get('strict-transport-security'), null, `${label}: sem HSTS em http`);
  };
  for (const pathname of ['/v1/sessions', '/v1/me', '/v1/devices', '/agent/poll', '/v1/turns/abc/events', '/rota-inexistente']) {
    const res = await fetch(ctx.base + pathname, {
      method: 'OPTIONS',
      headers: {
        Origin: 'https://app.example',
        'Access-Control-Request-Method': 'POST',
        'Access-Control-Request-Headers': 'authorization, content-type, last-event-id, cache-control',
      },
    });
    assert.equal(res.status, 204, pathname);
    assert.equal(await res.text(), '');
    assert.equal(res.headers.get('access-control-allow-origin'), '*');
    assert.equal(res.headers.get('access-control-allow-headers'), 'Authorization, Content-Type, Last-Event-ID, Accept, Cache-Control');
    assert.equal(res.headers.get('access-control-allow-methods'), 'GET,POST,PATCH,DELETE,OPTIONS');
    assert.equal(res.headers.get('access-control-expose-headers'), 'Content-Type');
    assertSecurity(res.headers, `OPTIONS ${pathname}`);
    // OPTIONS não exige auth (inclusive nas rotas novas de dispositivos).
    assert.equal(res.headers.get('allow'), null);
  }

  // 401, 404, 405 e 413 também incluem CORS e cabeçalhos de segurança.
  const unauth = await request(ctx.base, '/v1/me');
  assert.equal(unauth.headers.get('access-control-allow-origin'), '*');
  assertSecurity(unauth.headers, '401 /v1/me');
  const notFound = await request(ctx.base, '/nao-existe');
  assert.equal(notFound.headers.get('access-control-allow-origin'), '*');
  assertSecurity(notFound.headers, '404');
  const notAllowed = await request(ctx.base, '/v1/devices', { method: 'POST' });
  assert.equal(notAllowed.status, 405);
  assert.equal(notAllowed.headers.get('access-control-allow-origin'), '*');
  assertSecurity(notAllowed.headers, '405 /v1/devices');

  // Resposta 204 do agente (respond desconhecido) e 202 de events incluem CORS + segurança.
  const respond = await request(ctx.base, '/agent/respond', { method: 'POST', agentToken: AGENT_TOKEN, body: { id: 'cmd_inexistente', status: 200, body: '' } });
  assert.equal(respond.status, 204);
  assert.equal(respond.headers.get('access-control-allow-origin'), '*');
  assertSecurity(respond.headers, '204 respond');
  const evt = await request(ctx.base, '/agent/events', { method: 'POST', agentToken: AGENT_TOKEN, body: { turnId: 'cors1', type: 'notice', data: { text: 'oi' } } });
  assert.equal(evt.status, 202);
  assert.equal(evt.headers.get('access-control-allow-origin'), '*');
  assertSecurity(evt.headers, '202 events');
});

test('limite de corpo configurável: no limite encaminha; Content-Length e chunked acima → 413 sem enfileirar', async (t) => {
  // Limite pequeno para o teste; respond tem limite próprio (envelope carrega a resposta do PC).
  const ctx = await setupGateway(t, { maxBodyBytes: 1024, maxAgentRespondBytes: 4096 });
  const agent = new MockAgent(ctx.base);
  t.after(() => agent.stop());
  agent.handler = (cmd) => ({
    status: 200,
    headers: { 'content-type': 'application/json; charset=utf-8' },
    body: JSON.stringify({ ok: true, len: cmd.body.length, method: cmd.method }),
  });
  await agent.start();
  const { deviceToken } = await pairDevice(ctx.base);

  // Exatamente no limite: aceito e encaminhado inteiro.
  const prefix = '{"text":"';
  const suffix = '"}';
  const fill = 'a'.repeat(1024 - prefix.length - suffix.length);
  const exact = prefix + fill + suffix;
  assert.equal(Buffer.byteLength(exact, 'utf8'), 1024);
  const accepted = await request(ctx.base, '/v1/sessions', { method: 'POST', token: deviceToken, body: exact, headers: { 'Content-Type': 'application/json' } });
  assert.equal(accepted.status, 200);
  assert.equal(agent.commands.length, 1);
  assert.equal(agent.commands[0].body.length, 1024);
  assert.equal(accepted.json.len, 1024);

  // 1 byte acima, com Content-Length → 413 payload_too_large; nada é enfileirado.
  const over = prefix + fill + 'a' + suffix;
  assert.equal(Buffer.byteLength(over, 'utf8'), 1025);
  const tooBig = await request(ctx.base, '/v1/sessions', { method: 'POST', token: deviceToken, body: over, headers: { 'Content-Type': 'application/json' } });
  assert.equal(tooBig.status, 413);
  assert.equal(tooBig.json.code, 'payload_too_large');
  assert.equal(tooBig.headers.get('access-control-allow-origin'), '*');
  await sleep(60);
  assert.equal(agent.commands.length, 1, 'corpo acima do limite não pode chegar ao agente');
  assert.equal(ctx.gw.inflight.size, 0);

  // Chunked (sem Content-Length): também 413.
  const stream = new ReadableStream({ start(controller) { controller.enqueue(new TextEncoder().encode(over)); controller.close(); } });
  const chunked = await request(ctx.base, '/v1/sessions', { method: 'POST', token: deviceToken, body: stream, headers: { 'Content-Type': 'application/json' }, duplex: 'half' });
  assert.equal(chunked.status, 413);
  assert.equal(chunked.json.code, 'payload_too_large');
  await sleep(60);
  assert.equal(agent.commands.length, 1);

  // Outras rotas com corpo JSON também respeitam maxBodyBytes.
  const bigJson = JSON.stringify({ turnId: 't1', type: 'notice', data: { text: 'x'.repeat(1500) } });
  const evt = await request(ctx.base, '/agent/events', { method: 'POST', agentToken: AGENT_TOKEN, body: bigJson, headers: { 'Content-Type': 'application/json' } });
  assert.equal(evt.status, 413);
  assert.equal(evt.json.code, 'payload_too_large');
  assert.equal(ctx.gw.streams.stats().streams, 0);
  const pair = await request(ctx.base, '/v1/pair', { method: 'POST', body: JSON.stringify({ code: 'AAAA-AAAA', deviceName: 'x'.repeat(1500) }), headers: { 'Content-Type': 'application/json' } });
  assert.equal(pair.status, 413);
  const codes = await request(ctx.base, '/v1/pairing-codes', { method: 'POST', agentToken: AGENT_TOKEN, body: JSON.stringify({ pad: 'x'.repeat(1500) }), headers: { 'Content-Type': 'application/json' } });
  assert.equal(codes.status, 413);
  // Respond aceita envelope até maxAgentRespondBytes (4096) e recusa acima.
  const smallRespond = await request(ctx.base, '/agent/respond', { method: 'POST', agentToken: AGENT_TOKEN, body: JSON.stringify({ id: 'cmd_x', status: 200, body: 'x'.repeat(500) }), headers: { 'Content-Type': 'application/json' } });
  assert.equal(smallRespond.status, 204);
  const respond = await request(ctx.base, '/agent/respond', { method: 'POST', agentToken: AGENT_TOKEN, body: JSON.stringify({ id: 'cmd_x', status: 200, body: 'x'.repeat(5000) }), headers: { 'Content-Type': 'application/json' } });
  assert.equal(respond.status, 413);
  assert.equal(respond.json.code, 'payload_too_large');

  await agent.stop();
});

test('limite padrão de 2 MiB é aplicado quando maxBodyBytes não é configurado', async (t) => {
  const ctx = await setupGateway(t);
  const { deviceToken } = await pairDevice(ctx.base);
  // 2 MiB + 1 byte de JSON (sem agente online: o 413 vem antes de qualquer 503).
  const prefix = '{"text":"';
  const suffix = '"}';
  const over = prefix + 'a'.repeat(2 * 1024 * 1024 + 1 - prefix.length - suffix.length) + suffix;
  assert.equal(Buffer.byteLength(over, 'utf8'), 2 * 1024 * 1024 + 1);
  const res = await request(ctx.base, '/v1/sessions', { method: 'POST', token: deviceToken, body: over, headers: { 'Content-Type': 'application/json' } });
  assert.equal(res.status, 413);
  assert.equal(res.json.code, 'payload_too_large');
  assert.equal(ctx.gw.inflight.size, 0);
});

test('logs não contêm tokens/códigos mesmo com logLevel debug', async (t) => {
  const ctx = await setupGateway(t, {}, { logLevel: 'debug' });
  const wrongSecret = 'segredo-errado-nao-pode-vazar-0123456789abcdef';
  const badAuth = await request(ctx.base, '/v1/me', { token: wrongSecret });
  assert.equal(badAuth.status, 401);
  const badAgent = await request(ctx.base, '/agent/poll', { method: 'POST', agentToken: wrongSecret, body: { waitMs: 0 } });
  assert.equal(badAgent.status, 401);
  const code = await request(ctx.base, '/v1/pairing-codes', { method: 'POST', agentToken: AGENT_TOKEN, body: {} });
  assert.equal(code.status, 200);
  assert.equal((await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: 'ZZZZ-ZZZZ', deviceName: 'x' } })).status, 401);
  const paired = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: code.json.code, deviceName: 'iPhone', platform: 'ios' } });
  assert.equal(paired.status, 200);
  const agent = new MockAgent(ctx.base);
  t.after(() => agent.stop());
  await agent.start();
  assert.equal((await request(ctx.base, '/v1/me', { token: paired.json.deviceToken })).status, 200);
  await request(ctx.base, '/v1/me'); // 401
  await agent.stop();

  const text = logText(ctx.logs);
  for (const secret of [AGENT_TOKEN, wrongSecret, paired.json.deviceToken, code.json.code, code.json.code.replace('-', '')]) {
    assert.ok(!text.includes(secret), `log não pode conter segredo (${secret.slice(0, 6)}…)`);
  }
  // Logs são JSON Lines estruturados e registram eventos úteis sem segredos.
  const entries = ctx.logs.map((line) => JSON.parse(line));
  const events = new Set(entries.map((e) => e.event));
  for (const expected of ['gateway_started', 'pairing_code_created', 'pair_failed', 'pair_success', 'agent_online', 'auth_failed', 'http_request']) {
    assert.ok(events.has(expected), `evento de log ausente: ${expected}`);
  }
  for (const entry of entries) {
    assert.equal(typeof entry.ts, 'string');
    assert.equal(typeof entry.level, 'string');
    assert.equal(typeof entry.event, 'string');
  }
  // Caminho do log não inclui query string (poderia conter segredo do cliente).
  await request(ctx.base, '/v1/turns/abc/events?after=0&token=nao-logar', { token: paired.json.deviceToken });
  assert.ok(!logText(ctx.logs).includes('token=nao-logar'));
});
