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
    method: 'POST', body: { code: typed, deviceName: '  iPhone de Marina  ', platform: 'iOS' },
  });
  assert.equal(res.status, 200);
  assert.equal(res.headers.get('access-control-allow-origin'), '*');
  assert.equal(res.headers.get('cache-control'), 'no-store');
  const { deviceToken, device, agent, gateway } = res.json;
  assert.equal(typeof deviceToken, 'string');
  assert.ok(deviceToken.length >= 43, 'token de dispositivo com >= 32 bytes (base64url tem 43 chars)');
  assert.match(deviceToken, /^[A-Za-z0-9_-]+$/);
  assert.match(device.id, /^dev_[0-9a-f]{24}$/);
  assert.equal(device.name, 'iPhone de Marina');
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
  assert.equal(stored.name, 'iPhone de Marina');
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
  const agent = new MockAgent(ctx.base, AGENT_TOKEN, { agent: { name: 'PC-Marina', platform: 'win32', version: '0.4.99' } });
  t.after(() => agent.stop());
  await agent.start();

  const code = await createPairingCode(ctx.base);
  const res = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: code.code, deviceName: 'iPhone', platform: 'ios' } });
  assert.equal(res.status, 200);
  assert.deepEqual(res.json.agent, { id: 'pc-teste', name: 'PC-Marina', platform: 'win32', version: '0.4.99', online: true });

  const me = await request(ctx.base, '/v1/me', { token: res.json.deviceToken });
  assert.equal(me.status, 200);
  assert.equal(me.json.agent.online, true);
  assert.equal(me.json.agent.name, 'PC-Marina');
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

test('limite padrão de 32 dispositivos: 33º pareamento → 409 too_many_devices; código não é consumido e revogar libera a vaga', async (t) => {
  const ctx = await setupGateway(t);
  assert.equal(ctx.gw.config.maxDevices, 32);
  const paired = [];
  for (let i = 0; i < 32; i += 1) paired.push(await pairDevice(ctx.base, { deviceName: `iPhone ${i}`, platform: 'ios' }));
  assert.equal(ctx.gw.store.count, 32);
  assert.equal(JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8')).devices.length, 32);

  const code = await createPairingCode(ctx.base);
  const before = fs.readFileSync(ctx.config.stateFile, 'utf8');
  const full = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: code.code, deviceName: 'iPhone 33', platform: 'ios' } });
  assert.equal(full.status, 409);
  assert.equal(full.json.code, 'too_many_devices');
  assert.match(full.json.error, /32/);
  assert.match(full.json.error, /Revogue/i);
  assert.equal(full.headers.get('access-control-allow-origin'), '*');
  assert.equal(full.headers.get('x-frame-options'), 'DENY');
  assert.ok(!full.text.includes('deviceToken'), '409 não pode entregar token');
  assert.equal(fs.readFileSync(ctx.config.stateFile, 'utf8'), before, '409 não altera o estado persistido');
  assert.equal(ctx.gw.store.count, 32);
  // O código continua ativo (não foi consumido) e o 409 não conta como falha de rate-limit.
  assert.equal(ctx.gw._activeCodes('pc-teste', Date.now()).length, 1);
  const again409 = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: code.code, deviceName: 'iPhone 33', platform: 'ios' } });
  assert.equal(again409.status, 409);
  assert.equal(again409.json.code, 'too_many_devices');
  assert.equal(ctx.gw._activeCodes('pc-teste', Date.now()).length, 1);

  // Revoga um dispositivo (o 2º, usando o token do 1º) → libera vaga; o MESMO código pareia.
  const revoke = await request(ctx.base, `/v1/devices/${paired[1].device.id}`, { method: 'DELETE', token: paired[0].deviceToken });
  assert.equal(revoke.status, 200);
  assert.deepEqual(revoke.json, { ok: true, revokedCurrent: false });
  const retry = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: code.code, deviceName: 'iPhone 33', platform: 'ios' } });
  assert.equal(retry.status, 200);
  assert.equal(typeof retry.json.deviceToken, 'string');
  assert.equal(retry.json.device.name, 'iPhone 33');
  assert.equal(ctx.gw.store.count, 32);
  assert.equal((await request(ctx.base, '/v1/me', { token: retry.json.deviceToken })).status, 200);
  assert.equal((await request(ctx.base, '/v1/me', { token: paired[1].deviceToken })).status, 401);
  assert.equal(JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8')).devices.length, 32);

  // 34º dispositivo → 409 de novo.
  const code2 = await createPairingCode(ctx.base);
  const again = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: code2.code, deviceName: 'iPhone 34', platform: 'ios' } });
  assert.equal(again.status, 409);
  assert.equal(again.json.code, 'too_many_devices');
  assert.equal(JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8')).devices.length, 32);
});

test('limite configurável (maxDevices) e 409 too_many_devices não conta como falha de rate-limit', async (t) => {
  const ctx = await setupGateway(t, { maxDevices: 3, pairRateLimitMax: 2, pairRateLimitWindowMs: 60000 });
  for (let i = 0; i < 3; i += 1) await pairDevice(ctx.base, { deviceName: `D${i}` });
  assert.equal(ctx.gw.store.count, 3);
  const code = await createPairingCode(ctx.base);
  for (let i = 0; i < 3; i += 1) {
    const full = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: code.code, deviceName: 'Extra', platform: 'ios' } });
    assert.equal(full.status, 409);
    assert.equal(full.json.code, 'too_many_devices');
    assert.match(full.json.error, /Limite de 3 dispositivos/);
  }
  assert.equal(ctx.gw.store.count, 3);
  assert.equal(ctx.gw._activeCodes('pc-teste', Date.now()).length, 1, '409 não consome código');
  // Se os 409 contassem como falha, a 1ª tentativa inválida já seria 429 (max=2).
  const bad = (c) => request(ctx.base, '/v1/pair', { method: 'POST', body: { code: c, deviceName: 'X' } });
  assert.equal((await bad('AAAA-AAAA')).status, 401);
  assert.equal((await bad('BBBB-BBBB')).status, 401);
  const limited = await bad('CCCC-CCCC');
  assert.equal(limited.status, 429);
  assert.equal(limited.json.code, 'rate_limited');
  assert.equal(ctx.gw._activeCodes('pc-teste', Date.now()).length, 1, 'código válido continua ativo após o bloqueio de rate-limit');
});

test('limite atômico sob concorrência: nunca ultrapassa maxDevices e códigos que recebem 409 continuam válidos', async (t) => {
  const ctx = await setupGateway(t, { maxDevices: 5 });
  const baseDevices = [];
  for (let i = 0; i < 4; i += 1) baseDevices.push(await pairDevice(ctx.base, { deviceName: `Base ${i}`, platform: 'ios' }));
  const codes = [];
  for (let i = 0; i < 3; i += 1) codes.push((await createPairingCode(ctx.base)).code);

  const results = await Promise.all(codes.map((code, i) => request(ctx.base, '/v1/pair', { method: 'POST', body: { code, deviceName: `Corrida ${i}`, platform: 'ios' } })));
  const ok = results.filter((r) => r.status === 200);
  const full = results.filter((r) => r.status === 409);
  assert.equal(ok.length, 1, `exatamente um pareamento deve vencer no limite (status: ${results.map((r) => r.status).join(',')})`);
  assert.equal(full.length, 2);
  for (const r of full) {
    assert.equal(r.json.code, 'too_many_devices');
    assert.ok(!r.text.includes('deviceToken'));
  }
  assert.equal(ctx.gw.store.count, 5, 'limite respeitado de forma atômica');
  const state1 = JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8'));
  assert.equal(state1.devices.length, 5);
  assert.equal(new Set(state1.devices.map((d) => d.id)).size, 5);

  // Os dois códigos que receberam 409 não foram consumidos; revogar dois dispositivos libera vaga para ambos.
  const failedCodes = codes.filter((_, i) => results[i].status === 409);
  assert.equal(failedCodes.length, 2);
  const token = ok[0].json.deviceToken;
  for (const victim of baseDevices.slice(0, 2)) {
    const revoked = await request(ctx.base, `/v1/devices/${victim.device.id}`, { method: 'DELETE', token });
    assert.equal(revoked.status, 200);
  }
  assert.equal(ctx.gw.store.count, 3);
  for (const c of failedCodes) {
    const retry = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: c, deviceName: 'Retry', platform: 'ios' } });
    assert.equal(retry.status, 200, `código ${c} deveria continuar válido após 409`);
    assert.equal(typeof retry.json.deviceToken, 'string');
  }
  assert.equal(ctx.gw.store.count, 5);
  assert.equal(JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8')).devices.length, 5);
  assert.equal(new Set(JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8')).devices.map((d) => d.id)).size, 5);
});
