import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';

import {
  setupGateway, request, createPairingCode, pairDevice, MockAgent,
  AGENT_TOKEN, sleep, waitUntil, logText,
} from './helpers.mjs';
import { PAIR_ALPHABET, sha256Hex } from '../src/util.mjs';

const CODE_RE = /^[A-Z2-9]{4}-[A-Z2-9]{4}$/;

test('GET /healthz e GET /v1/ping são públicos, com CORS e sem vazar o agente', async (t) => {
  const ctx = await setupGateway(t);
  const before = Date.now();
  const health = await request(ctx.base, '/healthz');
  const after = Date.now();
  assert.equal(health.status, 200);
  assert.equal(health.headers.get('access-control-allow-origin'), '*');
  assert.match(health.headers.get('content-type'), /^application\/json; charset=utf-8/);
  assert.equal(health.headers.get('cache-control'), 'no-store');
  assert.equal(health.json.ok, true);
  assert.equal(health.json.service, 'zerith-gateway');
  assert.equal(typeof health.json.version, 'string');
  assert.equal(typeof health.json.time, 'number');
  assert.ok(health.json.time >= before && health.json.time <= after, 'time em epoch ms');
  assert.deepEqual(Object.keys(health.json).sort(), ['ok', 'service', 'time', 'version']);

  const ping = await request(ctx.base, '/v1/ping');
  assert.equal(ping.status, 200);
  assert.equal(ping.headers.get('access-control-allow-origin'), '*');
  assert.deepEqual(ping.json, {
    ok: true, service: 'zerith-gateway', version: health.json.version, protocol: 1,
    time: ping.json.time, agentOnline: false,
  });
  assert.equal(typeof ping.json.time, 'number');
  assert.ok(!ping.text.includes('pc-teste'), 'ping não revela agentId/nome do agente');
  assert.ok(!ping.text.includes(AGENT_TOKEN));
});

test('POST /v1/pairing-codes exige Bearer do agente e devolve código XXXX-XXXX do alfabeto', async (t) => {
  const ctx = await setupGateway(t);
  const noAuth = await request(ctx.base, '/v1/pairing-codes', { method: 'POST', body: {} });
  assert.equal(noAuth.status, 401);
  assert.equal(noAuth.json.code, 'unauthorized');
  assert.equal(noAuth.headers.get('access-control-allow-origin'), '*');

  const badAuth = await request(ctx.base, '/v1/pairing-codes', { method: 'POST', agentToken: 'outro-token-qualquer-0123456789abcdefghij', body: {} });
  assert.equal(badAuth.status, 401);
  assert.equal(badAuth.json.code, 'unauthorized');

  const before = Date.now();
  const created = await request(ctx.base, '/v1/pairing-codes', { method: 'POST', agentToken: AGENT_TOKEN, body: {} });
  const after = Date.now();
  assert.equal(created.status, 200);
  assert.equal(created.headers.get('access-control-allow-origin'), '*');
  const { code, expiresAt, expiresIn, gatewayUrl } = created.json;
  assert.match(code, CODE_RE);
  for (const ch of code.replace('-', '')) assert.ok(PAIR_ALPHABET.includes(ch), `caractere fora do alfabeto: ${ch}`);
  assert.equal(expiresIn, 300);
  assert.ok(expiresAt >= before + 300000 - 5 && expiresAt <= after + 300000 + 5, 'expiresAt = agora + 5 min (ms)');
  assert.equal(gatewayUrl, ctx.base);
  assert.deepEqual(Object.keys(created.json).sort(), ['code', 'expiresAt', 'expiresIn', 'gatewayUrl']);

  // Sem body e com body vazio também funciona (backend envia {}).
  const empty = await request(ctx.base, '/v1/pairing-codes', { method: 'POST', agentToken: AGENT_TOKEN });
  assert.equal(empty.status, 200);
  assert.match(empty.json.code, CODE_RE);
  assert.notEqual(empty.json.code, code);

  // Códigos são únicos e podem ser criados com o agente offline.
  const another = await createPairingCode(ctx.base);
  assert.notEqual(another.code, code);
  assert.notEqual(another.code, empty.json.code);
  assert.deepEqual(ctx.gw._agentPublic(Date.now()).online, false);

  // Agente online não é exigido para criar código.
  const agent = new MockAgent(ctx.base);
  t.after(() => agent.stop());
  await agent.start();
  const withAgent = await createPairingCode(ctx.base);
  assert.match(withAgent.code, CODE_RE);
  await agent.stop();

  const notAllowed = await request(ctx.base, '/v1/pairing-codes');
  assert.equal(notAllowed.status, 405);
  assert.equal(notAllowed.json.code, 'method_not_allowed');
  assert.equal(notAllowed.headers.get('allow'), 'POST');

  const badJson = await request(ctx.base, '/v1/pairing-codes', { method: 'POST', agentToken: AGENT_TOKEN, body: '{nope', headers: { 'Content-Type': 'application/json' } });
  assert.equal(badJson.status, 400);
  assert.equal(badJson.json.code, 'bad_request');
});

test('pareamento feliz: código case-insensitive sem hífen, deviceToken só em hash, /v1/me', async (t) => {
  const ctx = await setupGateway(t);
  const created = await createPairingCode(ctx.base);
  const typed = `  ${created.code.replace('-', ' ').toLowerCase()}  `;
  const res = await request(ctx.base, '/v1/pair', {
    method: 'POST', body: { code: typed, deviceName: '  iPhone de João  ', platform: 'iOS' },
  });
  assert.equal(res.status, 200);
  assert.equal(res.headers.get('access-control-allow-origin'), '*');
  assert.equal(res.headers.get('cache-control'), 'no-store');
  const { deviceToken, device, agent, gateway } = res.json;
  assert.equal(typeof deviceToken, 'string');
  assert.ok(deviceToken.length >= 43, 'token de dispositivo com >= 32 bytes (base64url tem 43 chars)');
  assert.match(deviceToken, /^[A-Za-z0-9_-]+$/);
  assert.match(device.id, /^dev_[0-9a-f]{24}$/);
  assert.equal(device.name, 'iPhone de João');
  assert.equal(device.platform, 'ios');
  assert.equal(typeof device.createdAt, 'number');
  assert.deepEqual(Object.keys(device).sort(), ['createdAt', 'id', 'name', 'platform']);
  assert.deepEqual(agent, { id: 'pc-teste', name: 'pc-teste', platform: '', version: '', online: false });
  assert.deepEqual(gateway, { url: ctx.base });

  // Estado persistido: somente hash + metadados, sem token em claro, modo 0600, sem tmp órfão.
  const stateFile = ctx.config.stateFile;
  const rawText = fs.readFileSync(stateFile, 'utf8');
  const state = JSON.parse(rawText);
  assert.equal(state.version, 1);
  assert.equal(state.devices.length, 1);
  const stored = state.devices[0];
  assert.deepEqual(Object.keys(stored).sort(), ['createdAt', 'id', 'lastSeenAt', 'name', 'platform', 'tokenHash']);
  assert.equal(stored.tokenHash, sha256Hex(deviceToken));
  assert.equal(stored.tokenHash.length, 64);
  assert.equal(stored.id, device.id);
  assert.equal(stored.name, 'iPhone de João');
  assert.equal(stored.platform, 'ios');
  assert.equal(stored.createdAt, device.createdAt);
  assert.equal(typeof stored.lastSeenAt, 'number');
  assert.ok(!rawText.includes(deviceToken), 'token do dispositivo não aparece no state.json');
  assert.ok(!rawText.includes(created.code) && !rawText.includes(created.code.replace('-', '')));
  if (process.platform !== 'win32') {
    assert.equal(fs.statSync(stateFile).mode & 0o777, 0o600, 'state.json com permissão 0600');
  }
  const left = fs.readdirSync(ctx.tmpDir).filter((name) => name.includes('.tmp-'));
  assert.deepEqual(left, [], 'nenhum arquivo temporário órfão após rename atômico');

  // /v1/me autenticado pelo token do dispositivo.
  const me = await request(ctx.base, '/v1/me', { token: deviceToken });
  assert.equal(me.status, 200);
  assert.equal(me.headers.get('access-control-allow-origin'), '*');
  assert.deepEqual(me.json.device, device);
  assert.deepEqual(me.json.agent, { id: 'pc-teste', name: 'pc-teste', platform: '', version: '', online: false, lastSeenAt: null });
  assert.equal(me.json.gateway.url, ctx.base);
  assert.equal(typeof me.json.gateway.version, 'string');
  assert.equal(typeof me.json.gateway.time, 'number');
  assert.ok(!me.text.includes(deviceToken) && !me.text.includes('tokenHash'));

  // Código é de uso único: segunda tentativa → 401 pair_invalid.
  const reuse = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: created.code, deviceName: 'Outro', platform: 'ios' } });
  assert.equal(reuse.status, 401);
  assert.equal(reuse.json.code, 'pair_invalid');
  assert.equal(JSON.parse(fs.readFileSync(stateFile, 'utf8')).devices.length, 1);

  // Nenhum segredo nos logs.
  assert.ok(!logText(ctx.logs).includes(deviceToken), 'deviceToken não pode aparecer em log');
  assert.ok(!logText(ctx.logs).includes(AGENT_TOKEN), 'agentToken não pode aparecer em log');
  assert.ok(!logText(ctx.logs).includes(created.code), 'código de pareamento completo não pode aparecer em log');
  assert.ok(!logText(ctx.logs).includes(created.code.replace('-', '')));
});

test('agente online: pareamento e /v1/me refletem presença e metadados do poll', async (t) => {
  const ctx = await setupGateway(t);
  const agent = new MockAgent(ctx.base, AGENT_TOKEN, { agent: { name: 'PC-João', platform: 'win32', version: '0.4.99' } });
  t.after(() => agent.stop());
  await agent.start();

  const code = await createPairingCode(ctx.base);
  const res = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: code.code, deviceName: 'iPhone', platform: 'ios' } });
  assert.equal(res.status, 200);
  assert.deepEqual(res.json.agent, { id: 'pc-teste', name: 'PC-João', platform: 'win32', version: '0.4.99', online: true });

  const me = await request(ctx.base, '/v1/me', { token: res.json.deviceToken });
  assert.equal(me.status, 200);
  assert.equal(me.json.agent.online, true);
  assert.equal(me.json.agent.name, 'PC-João');
  assert.equal(me.json.agent.platform, 'win32');
  assert.equal(me.json.agent.version, '0.4.99');
  assert.equal(typeof me.json.agent.lastSeenAt, 'number');
  assert.ok(Date.now() - me.json.agent.lastSeenAt < 5000, 'lastSeenAt é o último contato do conector (epoch ms)');
  assert.ok(me.json.agent.lastSeenAt <= Date.now());
  await agent.stop();
});

test('código inválido / formato inválido / expirado / body malformado', async (t) => {
  const ctx = await setupGateway(t);
  const code = await createPairingCode(ctx.base);

  const wrong = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: 'AAAA-AAAA', deviceName: 'X', platform: 'ios' } });
  assert.equal(wrong.status, 401);
  assert.equal(wrong.json.code, 'pair_invalid');
  assert.equal(typeof wrong.json.error, 'string');

  for (const bad of ['AAAA-AAAI', 'AAAA-AAA0', 'ABC', 'ABCD-EFGHI', 'ABCD-EFGH-', '!!!!!!!!']) {
    const r = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: bad, deviceName: 'X', platform: 'ios' } });
    assert.equal(r.status, 401, `código ${JSON.stringify(bad)} deveria ser pair_invalid`);
    assert.equal(r.json.code, 'pair_invalid');
  }
  // Corpo malformado (sem código / código não-string) → 400 bad_request e não conta como tentativa.
  for (const body of [{ deviceName: 'X' }, { code: 12345678 }, { code: null }, { code: '   ' }]) {
    const r = await request(ctx.base, '/v1/pair', { method: 'POST', body });
    assert.equal(r.status, 400, `body ${JSON.stringify(body)} deveria ser bad_request`);
    assert.equal(r.json.code, 'bad_request');
  }
  const badJson = await request(ctx.base, '/v1/pair', { method: 'POST', body: '{oops', headers: { 'Content-Type': 'application/json' } });
  assert.equal(badJson.status, 400);
  assert.equal(badJson.json.code, 'bad_request');
  const arrayBody = await request(ctx.base, '/v1/pair', { method: 'POST', body: '[]', headers: { 'Content-Type': 'application/json' } });
  assert.equal(arrayBody.status, 400);
  assert.equal(arrayBody.json.code, 'bad_request');
  const getPair = await request(ctx.base, '/v1/pair');
  assert.equal(getPair.status, 405);
  assert.equal(getPair.headers.get('allow'), 'POST');

  // O código original continua válido após tentativas inválidas (desde que não estoure o rate-limit).
  const ok = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: code.code, deviceName: 'X', platform: 'ios' } });
  assert.equal(ok.status, 200);
  assert.equal(JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8')).devices.length, 1);
});

test('código expirado → 410 pair_expired (e não cria dispositivo)', async (t) => {
  const ctx = await setupGateway(t, { pairTtlSeconds: 0.15, sweepIntervalMs: 20 });
  const code = await createPairingCode(ctx.base);
  assert.equal(code.expiresIn, 0.15);
  assert.ok(code.expiresAt - Date.now() <= 160);
  await sleep(230);
  const expired = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: code.code, deviceName: 'Tarde', platform: 'ios' } });
  assert.equal(expired.status, 410);
  assert.equal(expired.json.code, 'pair_expired');
  assert.equal(expired.headers.get('access-control-allow-origin'), '*');
  // Continua respondendo 410 (registro expirado é retido por alguns minutos).
  const again = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: code.code, deviceName: 'Tarde', platform: 'ios' } });
  assert.equal(again.status, 410);
  assert.equal(again.json.code, 'pair_expired');
  // Nenhum dispositivo persistido (state.json nem chega a ser criado sem pareamento).
  assert.equal(fs.existsSync(ctx.config.stateFile) ? JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8')).devices.length : 0, 0);
  assert.ok(!fs.existsSync(ctx.config.stateFile), 'state.json não é criado por tentativa expirada');
  // Código expirado não conta como ativo: pode criar novos códigos.
  const fresh = await createPairingCode(ctx.base);
  const ok = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: fresh.code, deviceName: 'Novo', platform: 'ios' } });
  assert.equal(ok.status, 200);
});

test('uso único sob concorrência: apenas um pareamento consome o código', async (t) => {
  const ctx = await setupGateway(t);
  const code = await createPairingCode(ctx.base);
  const attempts = await Promise.all(Array.from({ length: 8 }, (_, i) => request(ctx.base, '/v1/pair', {
    method: 'POST', body: { code: code.code, deviceName: `iPhone ${i}`, platform: 'ios' },
  })));
  const ok = attempts.filter((r) => r.status === 200);
  const failed = attempts.filter((r) => r.status === 401);
  assert.equal(ok.length, 1, `exatamente um pareamento deve vencer (status: ${attempts.map((r) => r.status).join(',')})`);
  assert.equal(failed.length, 7);
  for (const r of failed) assert.equal(r.json.code, 'pair_invalid');
  const state = JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8'));
  assert.equal(state.devices.length, 1);
  const me = await request(ctx.base, '/v1/me', { token: ok[0].json.deviceToken });
  assert.equal(me.status, 200);
  assert.equal(me.json.device.name, ok[0].json.device.name);
});

test('rate-limit por IP: 10 falhas/min → 429; janela expira e volta a permitir', async (t) => {
  const ctx = await setupGateway(t, { pairRateLimitMax: 3, pairRateLimitWindowMs: 260, sweepIntervalMs: 20 });
  const first = await createPairingCode(ctx.base);
  const bad = (code) => request(ctx.base, '/v1/pair', { method: 'POST', body: { code, deviceName: 'Ataque', platform: 'ios' } });

  assert.equal((await bad('AAAA-AAAA')).status, 401);
  assert.equal((await bad('BBBB-BBBB')).status, 401);

  // Sucesso no meio do caminho não zera o contador de falhas.
  const good = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: first.code, deviceName: 'iPhone', platform: 'ios' } });
  assert.equal(good.status, 200);
  assert.equal((await bad('CCCC-CCCC')).status, 401); // 3ª falha (atinge o limite)

  const blocked = await bad('DDDD-DDDD');
  assert.equal(blocked.status, 429);
  assert.equal(blocked.json.code, 'rate_limited');
  assert.equal(blocked.headers.get('access-control-allow-origin'), '*');
  const retryAfter = Number(blocked.headers.get('retry-after'));
  assert.ok(Number.isInteger(retryAfter) && retryAfter >= 1);

  // IP bloqueado não consegue parear nem com código válido.
  const validCode = await createPairingCode(ctx.base);
  const validWhileBlocked = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: validCode.code, deviceName: 'iPhone', platform: 'ios' } });
  assert.equal(validWhileBlocked.status, 429);
  assert.equal(validWhileBlocked.json.code, 'rate_limited');
  assert.equal(JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8')).devices.length, 1);

  // Depois da janela, o mesmo código (não consumido) pareia normalmente.
  await sleep(330);
  const afterWindow = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: validCode.code, deviceName: 'iPhone', platform: 'ios' } });
  assert.equal(afterWindow.status, 200);
  assert.equal(JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8')).devices.length, 2);
});

test('rate-limit usa o IP real do socket por padrão e X-Forwarded-For só com trustProxy', async (t) => {
  // Sem trustProxy: XFF é ignorado; o mesmo socket (127.0.0.1) é limitado.
  const plain = await setupGateway(t, { pairRateLimitMax: 1, pairRateLimitWindowMs: 400 });
  const first = await request(plain.base, '/v1/pair', { method: 'POST', headers: { 'X-Forwarded-For': '198.51.100.1' }, body: { code: 'AAAA-AAAA', deviceName: 'X' } });
  assert.equal(first.status, 401);
  const second = await request(plain.base, '/v1/pair', { method: 'POST', headers: { 'X-Forwarded-For': '203.0.113.99' }, body: { code: 'BBBB-BBBB', deviceName: 'X' } });
  assert.equal(second.status, 429, 'sem trustProxy, XFF forjado não troca o IP');

  // Com trustProxy: usa a última entrada do XFF; IPs distintos têm contadores distintos.
  const proxied = await setupGateway(t, { trustProxy: true, pairRateLimitMax: 1, pairRateLimitWindowMs: 400 });
  const a1 = await request(proxied.base, '/v1/pair', { method: 'POST', headers: { 'X-Forwarded-For': '198.51.100.7' }, body: { code: 'AAAA-AAAA', deviceName: 'X' } });
  assert.equal(a1.status, 401);
  const a2 = await request(proxied.base, '/v1/pair', { method: 'POST', headers: { 'X-Forwarded-For': '10.0.0.1, 198.51.100.7' }, body: { code: 'BBBB-BBBB', deviceName: 'X' } });
  assert.equal(a2.status, 429, 'mesmo IP na última posição do XFF continua bloqueado');
  const code = await createPairingCode(proxied.base);
  const b = await request(proxied.base, '/v1/pair', { method: 'POST', headers: { 'X-Forwarded-For': '203.0.113.9' }, body: { code: code.code, deviceName: 'Outro IP', platform: 'ios' } });
  assert.equal(b.status, 200, 'outro IP não herda o bloqueio');
});

test('até 5 códigos ativos por agente: o mais antigo é invalidado ao criar o 6º', async (t) => {
  const ctx = await setupGateway(t);
  const codes = [];
  for (let i = 0; i < 6; i += 1) codes.push((await createPairingCode(ctx.base)).code);
  assert.equal(new Set(codes).size, 6);
  assert.equal(ctx.gw._activeCodes('pc-teste', Date.now()).length, 5);

  const evicted = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: codes[0], deviceName: 'Antigo', platform: 'ios' } });
  assert.equal(evicted.status, 401);
  assert.equal(evicted.json.code, 'pair_invalid');

  const second = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: codes[1], deviceName: 'iPhone 2', platform: 'ios' } });
  assert.equal(second.status, 200);
  const last = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: codes[5], deviceName: 'iPhone 6', platform: 'ios' } });
  assert.equal(last.status, 200);
  assert.equal(ctx.gw._activeCodes('pc-teste', Date.now()).length, 3);
  assert.equal(JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8')).devices.length, 2);
});

test('deviceName e platform são saneados e limitados', async (t) => {
  const ctx = await setupGateway(t);

  const pair = async (body) => {
    const code = await createPairingCode(ctx.base);
    return request(ctx.base, '/v1/pair', { method: 'POST', body: { code: code.code, ...body } });
  };

  const r1 = await pair({ deviceName: '  <b>João</b>\u0000\u202E  da   Silva  ', platform: 'iOS<script>' });
  assert.equal(r1.status, 200);
  assert.equal(r1.json.device.name, '<b>João</b> da Silva');
  assert.ok(!/[\u0000-\u001F\u007F-\u009F\u202A-\u202E]/.test(r1.json.device.name));
  assert.equal(r1.json.device.platform, 'iosscript');

  const r2 = await pair({ deviceName: '', platform: '' });
  assert.equal(r2.status, 200);
  assert.equal(r2.json.device.name, 'Dispositivo');
  assert.equal(r2.json.device.platform, 'ios');

  const r3 = await pair({ deviceName: 12345, platform: { evil: true } });
  assert.equal(r3.status, 200);
  assert.equal(r3.json.device.name, 'Dispositivo');
  assert.equal(r3.json.device.platform, 'ios');

  const longName = 'A'.repeat(300);
  const r4 = await pair({ deviceName: longName, platform: 'x'.repeat(100) });
  assert.equal(r4.status, 200);
  assert.equal(r4.json.device.name.length, 64);
  assert.equal(r4.json.device.platform.length, 24);

  const emoji = '😀'.repeat(80);
  const r5 = await pair({ deviceName: emoji });
  assert.equal(r5.status, 200);
  assert.equal(Array.from(r5.json.device.name).length, 64);
  assert.ok(!r5.json.device.name.includes('\uFFFD'), 'não quebra par surrogate');
  assert.equal(r5.json.device.name, '😀'.repeat(64));

  // O nome saneado é o que persiste e aparece em /v1/me.
  const me = await request(ctx.base, '/v1/me', { token: r1.json.deviceToken });
  assert.equal(me.json.device.name, '<b>João</b> da Silva');
  const state = JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8'));
  assert.equal(state.devices.length, 5);
  assert.ok(state.devices.every((d) => Array.from(d.name).length <= 64 && d.platform.length <= 24));
});

test('tokens de dispositivo são aleatórios e distintos entre pareamentos', async (t) => {
  const ctx = await setupGateway(t);
  const tokens = new Set();
  for (let i = 0; i < 4; i += 1) {
    const paired = await pairDevice(ctx.base, { deviceName: `iPhone ${i}` });
    assert.ok(!tokens.has(paired.deviceToken));
    tokens.add(paired.deviceToken);
  }
  assert.equal(tokens.size, 4);
  const state = JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8'));
  assert.equal(state.devices.length, 4);
  assert.equal(new Set(state.devices.map((d) => d.tokenHash)).size, 4);
  for (const token of tokens) assert.ok(!fs.readFileSync(ctx.config.stateFile, 'utf8').includes(token));
});
