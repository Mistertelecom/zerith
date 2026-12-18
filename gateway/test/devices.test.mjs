import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import net from 'node:net';

import {
  setupGateway, request, pairDevice, MockAgent, AGENT_TOKEN, sleep, waitUntil,
  tmpDir, removeDir, openSse, logText,
} from './helpers.mjs';

const BASE_SECURITY = {
  'x-content-type-options': 'nosniff',
  'x-frame-options': 'DENY',
  'referrer-policy': 'no-referrer',
  'permissions-policy': 'camera=(),microphone=(),geolocation=()',
};
const CORS_ALLOW_HEADERS = 'Authorization, Content-Type, Last-Event-ID, Accept, Cache-Control';

/** Garante os cabeçalhos de segurança (e CORS) em uma resposta fetch. */
function assertSecurityHeaders(headers, { hsts = false, label = '' } = {}) {
  for (const [name, value] of Object.entries(BASE_SECURITY)) {
    assert.equal(headers.get(name), value, `${label}: ${name}`);
  }
  if (hsts) assert.equal(headers.get('strict-transport-security'), 'max-age=31536000', `${label}: HSTS`);
  else assert.equal(headers.get('strict-transport-security'), null, `${label}: sem HSTS quando publicUrl é http`);
  assert.equal(headers.get('access-control-allow-origin'), '*', `${label}: CORS`);
}

/** Envia uma requisição HTTP crua (para testar o clientError/malformed request). */
function rawHttp(port, payload) {
  return new Promise((resolve, reject) => {
    const socket = net.createConnection({ host: '127.0.0.1', port }, () => socket.write(payload));
    let data = '';
    let timer = null;
    socket.setEncoding('utf8');
    socket.on('data', (chunk) => { data += chunk; });
    socket.on('end', () => { clearTimeout(timer); resolve(data); });
    socket.on('error', (error) => { clearTimeout(timer); if (data.length > 0) resolve(data); else reject(error); });
    timer = setTimeout(() => { socket.destroy(); resolve(data); }, 2500);
  });
}

function deviceIds(stateFile) {
  const state = JSON.parse(fs.readFileSync(stateFile, 'utf8'));
  return state.devices.map((d) => d.id);
}

// ============================================================================
// GET /v1/devices
// ============================================================================

test('GET /v1/devices: lista sem hashes, atual primeiro, demais por lastSeenAt desc, atualiza lastSeenAt do atual', async (t) => {
  const ctx = await setupGateway(t, {}, { logLevel: 'debug' });
  const a = await pairDevice(ctx.base, { deviceName: 'iPhone A', platform: 'ios' });
  await sleep(15);
  const b = await pairDevice(ctx.base, { deviceName: 'iPad B', platform: 'ipados' });
  await sleep(15);
  const c = await pairDevice(ctx.base, { deviceName: 'iPhone C', platform: 'ios' });

  // C fala com o gateway, depois B; A não fala desde o pareamento.
  await sleep(15);
  assert.equal((await request(ctx.base, '/v1/me', { token: c.deviceToken })).status, 200);
  await sleep(15);
  assert.equal((await request(ctx.base, '/v1/me', { token: b.deviceToken })).status, 200);

  await sleep(15);
  const beforeList = Date.now();
  const listB = await request(ctx.base, '/v1/devices', { token: b.deviceToken });
  const afterList = Date.now();
  assert.equal(listB.status, 200);
  assertSecurityHeaders(listB.headers, { hsts: false, label: 'GET /v1/devices' });
  assert.deepEqual(Object.keys(listB.json).sort(), ['currentDeviceId', 'devices']);
  assert.equal(listB.json.currentDeviceId, b.device.id);
  // B (atual) primeiro; entre C e A, C tem lastSeenAt mais recente.
  assert.deepEqual(listB.json.devices.map((d) => d.id), [b.device.id, c.device.id, a.device.id]);
  assert.deepEqual(listB.json.devices.map((d) => d.current), [true, false, false]);
  assert.equal(listB.json.devices[0].name, 'iPad B');
  assert.equal(listB.json.devices[0].platform, 'ipados');
  assert.equal(listB.json.devices[1].name, 'iPhone C');
  assert.equal(listB.json.devices[2].name, 'iPhone A');
  for (const d of listB.json.devices) {
    assert.deepEqual(Object.keys(d).sort(), ['createdAt', 'current', 'id', 'lastSeenAt', 'name', 'platform']);
    assert.equal(typeof d.createdAt, 'number');
    assert.equal(typeof d.lastSeenAt, 'number');
  }
  // lastSeenAt do atual foi atualizado para o instante da chamada.
  assert.ok(listB.json.devices[0].lastSeenAt >= beforeList && listB.json.devices[0].lastSeenAt <= afterList, 'lastSeenAt do atual atualizado');
  assert.ok(listB.json.devices[0].lastSeenAt > b.device.createdAt);

  // Nunca inclui hash/token/segredos.
  assert.ok(!listB.text.includes('tokenHash') && !listB.text.includes('deviceToken') && !listB.text.includes('authorization'));
  for (const secret of [a.deviceToken, b.deviceToken, c.deviceToken, AGENT_TOKEN]) {
    assert.ok(!listB.text.includes(secret), 'lista não pode conter tokens');
  }
  // Estado persistido continua com hashes (não foi alterado pela listagem).
  const state = JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8'));
  assert.equal(state.devices.length, 3);
  for (const d of state.devices) assert.match(d.tokenHash, /^[0-9a-f]{64}$/);

  // Listando como A: A (atual, recém-tocado) primeiro; depois B (último list) e C.
  await sleep(15);
  const listA = await request(ctx.base, '/v1/devices', { token: a.deviceToken });
  assert.equal(listA.status, 200);
  assert.equal(listA.json.currentDeviceId, a.device.id);
  assert.deepEqual(listA.json.devices.map((d) => d.id), [a.device.id, b.device.id, c.device.id]);
  assert.deepEqual(listA.json.devices.map((d) => d.current), [true, false, false]);
  assert.ok(listA.json.devices[0].lastSeenAt > listB.json.devices[0].lastSeenAt);

  // Logs de listagem são debug, sem tokens/códigos.
  const entries = ctx.logs.map((line) => JSON.parse(line));
  assert.equal(entries.filter((e) => e.event === 'devices_listed').length, 2);
  const text = logText(ctx.logs);
  for (const secret of [a.deviceToken, b.deviceToken, c.deviceToken, AGENT_TOKEN]) assert.ok(!text.includes(secret));
});

test('GET /v1/devices exige Bearer do dispositivo e não é encaminhado ao PC', async (t) => {
  const ctx = await setupGateway(t, {}, { logLevel: 'debug' });
  const { deviceToken } = await pairDevice(ctx.base);
  const agent = new MockAgent(ctx.base);
  t.after(() => agent.stop());
  await agent.start();

  for (const [label, opts] of [
    ['sem token', {}],
    ['token aleatório', { token: 'nao-e-um-token-valido-0123456789' }],
    ['token do agente', { token: AGENT_TOKEN }],
  ]) {
    const res = await request(ctx.base, '/v1/devices', opts);
    assert.equal(res.status, 401, label);
    assert.equal(res.json.code, 'unauthorized', label);
    assertSecurityHeaders(res.headers, { label: `401 ${label}` });
  }
  const ok = await request(ctx.base, '/v1/devices', { token: deviceToken });
  assert.equal(ok.status, 200);
  await sleep(60);
  assert.equal(agent.commands.length, 0, 'GET /v1/devices é atendido pelo gateway, nunca encaminhado');
  await agent.stop();
});

// ============================================================================
// DELETE /v1/devices/:id
// ============================================================================

test('DELETE /v1/devices/:id: revoga outro dispositivo; token do revogado deixa de valer; estado/lista/log', async (t) => {
  const ctx = await setupGateway(t, {}, { logLevel: 'debug' });
  const a = await pairDevice(ctx.base, { deviceName: 'iPhone A', platform: 'ios' });
  const b = await pairDevice(ctx.base, { deviceName: 'iPhone B', platform: 'ios' });
  const c = await pairDevice(ctx.base, { deviceName: 'iPhone C', platform: 'ios' });

  const res = await request(ctx.base, `/v1/devices/${c.device.id}`, { method: 'DELETE', token: a.deviceToken });
  assert.equal(res.status, 200);
  assertSecurityHeaders(res.headers, { label: 'DELETE /v1/devices/:id' });
  assert.deepEqual(res.json, { ok: true, revokedCurrent: false });
  assert.ok(!res.text.includes(c.deviceToken));

  // O token do revogado deixa de valer em todas as rotas de dispositivo.
  for (const [method, pathname] of [['GET', '/v1/me'], ['GET', '/v1/devices'], ['GET', '/v1/sessions'], ['GET', '/v1/turns/abc/events']]) {
    const denied = await request(ctx.base, pathname, { method, token: c.deviceToken });
    assert.equal(denied.status, 401, `token revogado em ${method} ${pathname}`);
    assert.equal(denied.json.code, 'unauthorized');
    assertSecurityHeaders(denied.headers, { label: `401 revogado ${pathname}` });
  }
  // Os demais continuam válidos.
  assert.equal((await request(ctx.base, '/v1/me', { token: a.deviceToken })).status, 200);
  assert.equal((await request(ctx.base, '/v1/me', { token: b.deviceToken })).status, 200);
  const list = await request(ctx.base, '/v1/devices', { token: a.deviceToken });
  assert.deepEqual(list.json.devices.map((d) => d.id).sort(), [a.device.id, b.device.id].sort());
  assert.equal(list.json.devices.length, 2);

  // Estado persistido já não contém o dispositivo revogado.
  assert.deepEqual(deviceIds(ctx.config.stateFile).sort(), [a.device.id, b.device.id].sort());
  assert.ok(!fs.readFileSync(ctx.config.stateFile, 'utf8').includes(c.deviceToken));
  assert.equal(JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8')).devices.length, 2);

  // Log device_revoked com ids (ator/alvo) e sem tokens/códigos.
  const entries = ctx.logs.map((line) => JSON.parse(line));
  const revoked = entries.filter((e) => e.event === 'device_revoked');
  assert.equal(revoked.length, 1);
  assert.equal(revoked[0].actorDeviceId, a.device.id);
  assert.equal(revoked[0].deviceId, c.device.id);
  assert.equal(revoked[0].revokedCurrent, false);
  const text = logText(ctx.logs);
  for (const secret of [a.deviceToken, b.deviceToken, c.deviceToken, AGENT_TOKEN]) assert.ok(!text.includes(secret), 'log não pode conter tokens');
  assert.ok(!/Bearer\s+[A-Za-z0-9_-]{20,}/.test(text));
});

test('DELETE do próprio dispositivo: revokedCurrent=true e o Bearer invalida nas chamadas seguintes', async (t) => {
  const ctx = await setupGateway(t, {}, { logLevel: 'debug' });
  const a = await pairDevice(ctx.base, { deviceName: 'iPhone A' });
  const b = await pairDevice(ctx.base, { deviceName: 'iPhone B' });

  const res = await request(ctx.base, `/v1/devices/${b.device.id}`, { method: 'DELETE', token: b.deviceToken });
  assert.equal(res.status, 200);
  assert.deepEqual(res.json, { ok: true, revokedCurrent: true });

  // A própria chamada funcionou (Bearer era válido no início), mas o token morre em seguida.
  for (const pathname of ['/v1/me', '/v1/devices', '/v1/sessions', '/v1/turns/abc/events']) {
    const denied = await request(ctx.base, pathname, { token: b.deviceToken });
    assert.equal(denied.status, 401, `token auto-revogado em ${pathname}`);
    assert.equal(denied.json.code, 'unauthorized');
  }
  const meA = await request(ctx.base, '/v1/me', { token: a.deviceToken });
  assert.equal(meA.status, 200);
  const list = await request(ctx.base, '/v1/devices', { token: a.deviceToken });
  assert.deepEqual(list.json.devices, [{ ...a.device, current: true, lastSeenAt: list.json.devices[0].lastSeenAt }]);
  assert.deepEqual(deviceIds(ctx.config.stateFile), [a.device.id]);

  const revoked = ctx.logs.map((line) => JSON.parse(line)).filter((e) => e.event === 'device_revoked');
  assert.equal(revoked.length, 1);
  assert.deepEqual({ actor: revoked[0].actorDeviceId, target: revoked[0].deviceId, current: revoked[0].revokedCurrent }, { actor: b.device.id, target: b.device.id, current: true });
  for (const secret of [a.deviceToken, b.deviceToken, AGENT_TOKEN]) assert.ok(!logText(ctx.logs).includes(secret));
});

test('DELETE desconhecido → 404 not_found; o ator é sempre o Bearer (um dispositivo nunca revoga em nome de outro)', async (t) => {
  const ctx = await setupGateway(t, {}, { logLevel: 'debug' });
  const a = await pairDevice(ctx.base, { deviceName: 'iPhone A' });
  const b = await pairDevice(ctx.base, { deviceName: 'iPhone B' });
  const c = await pairDevice(ctx.base, { deviceName: 'iPhone C' });
  const before = fs.readFileSync(ctx.config.stateFile, 'utf8');

  for (const id of ['dev_000000000000000000000000', 'nao-existe', 'dev_ABC', encodeURIComponent('id estranho')]) {
    const missing = await request(ctx.base, `/v1/devices/${id}`, { method: 'DELETE', token: a.deviceToken });
    assert.equal(missing.status, 404, `DELETE ${id}`);
    assert.equal(missing.json.code, 'not_found');
    assert.equal(typeof missing.json.error, 'string');
    assertSecurityHeaders(missing.headers, { label: 'DELETE 404' });
  }
  assert.equal(fs.readFileSync(ctx.config.stateFile, 'utf8'), before, '404 não altera o estado');

  // A tenta forjar identidade de C (query, headers e body): o ator continua sendo A
  // (Bearer); C é apenas o alvo → revokedCurrent=false, A continua válido.
  const spoof = await request(ctx.base, `/v1/devices/${c.device.id}?current=true&deviceId=${c.device.id}`, {
    method: 'DELETE', token: a.deviceToken,
    headers: { 'X-Device-Id': c.device.id, 'X-Zerith-Device-Id': c.device.id, 'Content-Type': 'application/json' },
    body: { currentDeviceId: c.device.id, deviceId: c.device.id, actorDeviceId: c.device.id },
  });
  assert.equal(spoof.status, 200);
  assert.deepEqual(spoof.json, { ok: true, revokedCurrent: false });
  assert.equal((await request(ctx.base, '/v1/me', { token: a.deviceToken })).status, 200, 'ator A continua válido');
  assert.equal((await request(ctx.base, '/v1/me', { token: c.deviceToken })).status, 401, 'alvo C foi revogado');

  // C (já revogado) não consegue revogar A — token inválido não age.
  const byRevoked = await request(ctx.base, `/v1/devices/${a.device.id}`, { method: 'DELETE', token: c.deviceToken });
  assert.equal(byRevoked.status, 401);
  assert.equal(byRevoked.json.code, 'unauthorized');
  assert.equal((await request(ctx.base, '/v1/me', { token: a.deviceToken })).status, 200);

  // B (válido) revoga A: permitido revogar outro, mas revokedCurrent=false (o ator é B).
  const bRevokesA = await request(ctx.base, `/v1/devices/${a.device.id}`, { method: 'DELETE', token: b.deviceToken });
  assert.equal(bRevokesA.status, 200);
  assert.deepEqual(bRevokesA.json, { ok: true, revokedCurrent: false });
  assert.equal((await request(ctx.base, '/v1/me', { token: a.deviceToken })).status, 401);
  assert.equal((await request(ctx.base, '/v1/me', { token: b.deviceToken })).status, 200);
  assert.deepEqual(deviceIds(ctx.config.stateFile), [b.device.id]);

  const revoked = ctx.logs.map((line) => JSON.parse(line)).filter((e) => e.event === 'device_revoked');
  assert.equal(revoked.length, 2);
  assert.deepEqual(revoked.map((e) => [e.actorDeviceId, e.deviceId, e.revokedCurrent]), [
    [a.device.id, c.device.id, false],
    [b.device.id, a.device.id, false],
  ]);
});

// ============================================================================
// POST /v1/devices/revoke-others
// ============================================================================

test('POST /v1/devices/revoke-others: remove todos exceto o atual, retorna count, idempotente e persiste', async (t) => {
  const ctx = await setupGateway(t, {}, { logLevel: 'debug' });
  const a = await pairDevice(ctx.base, { deviceName: 'iPhone A' });
  const b = await pairDevice(ctx.base, { deviceName: 'iPhone B' });
  const c = await pairDevice(ctx.base, { deviceName: 'iPhone C' });
  const d = await pairDevice(ctx.base, { deviceName: 'iPhone D' });

  // Body/headers com "outro dispositivo" são ignorados: o atual é sempre o do Bearer (A).
  const res = await request(ctx.base, '/v1/devices/revoke-others', {
    method: 'POST', token: a.deviceToken,
    headers: { 'Content-Type': 'application/json', 'X-Device-Id': b.device.id },
    body: { currentDeviceId: b.device.id, deviceId: b.device.id },
  });
  assert.equal(res.status, 200);
  assertSecurityHeaders(res.headers, { label: 'revoke-others' });
  assert.deepEqual(res.json, { ok: true, revoked: 3 });
  assert.deepEqual(Object.keys(res.json).sort(), ['ok', 'revoked']);

  // Só A continua válido; B, C e D foram revogados.
  assert.equal((await request(ctx.base, '/v1/me', { token: a.deviceToken })).status, 200);
  for (const other of [b, c, d]) {
    assert.equal((await request(ctx.base, '/v1/me', { token: other.deviceToken })).status, 401, `${other.device.name} deveria estar revogado`);
  }
  const list = await request(ctx.base, '/v1/devices', { token: a.deviceToken });
  assert.equal(list.json.currentDeviceId, a.device.id);
  assert.deepEqual(list.json.devices.map((x) => x.id), [a.device.id]);
  const state = JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8'));
  assert.deepEqual(state.devices.map((x) => x.id), [a.device.id]);
  assert.equal(state.devices[0].tokenHash, JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8')).devices[0].tokenHash);

  // Idempotente: com só o atual, revoked=0 e nada muda.
  const again = await request(ctx.base, '/v1/devices/revoke-others', { method: 'POST', token: a.deviceToken });
  assert.equal(again.status, 200);
  assert.deepEqual(again.json, { ok: true, revoked: 0 });
  assert.equal((await request(ctx.base, '/v1/me', { token: a.deviceToken })).status, 200);

  // Logs: device_revoked_others com actorDeviceId e count; sem tokens.
  const entries = ctx.logs.map((line) => JSON.parse(line));
  const others = entries.filter((e) => e.event === 'device_revoked_others');
  assert.equal(others.length, 2);
  assert.equal(others[0].actorDeviceId, a.device.id);
  assert.equal(others[0].count, 3);
  assert.equal(others[1].count, 0);
  const text = logText(ctx.logs);
  for (const secret of [a.deviceToken, b.deviceToken, c.deviceToken, d.deviceToken, AGENT_TOKEN]) assert.ok(!text.includes(secret));
});

// ============================================================================
// namespace /v1/devices: métodos/rotas e não-encaminhamento
// ============================================================================

test('namespace /v1/devices: métodos errados → 405 com Allow, subrotas inválidas → 404, nada é encaminhado ao PC', async (t) => {
  const ctx = await setupGateway(t);
  const a = await pairDevice(ctx.base, { deviceName: 'iPhone A' });
  const agent = new MockAgent(ctx.base);
  t.after(() => agent.stop());
  agent.handler = (cmd) => ({ status: 404, headers: { 'content-type': 'application/json; charset=utf-8' }, body: JSON.stringify({ error: 'não encontrado no PC', code: 'not_found', path: cmd.path }) });
  await agent.start();

  // Sem token: rotas existentes → 401; métodos errados → 405 (checagem de método antes do handler).
  for (const [method, pathname, expected, allow] of [
    ['POST', '/v1/devices', 405, 'GET'],
    ['PUT', '/v1/devices', 405, 'GET'],
    ['GET', '/v1/devices/revoke-others', 405, 'POST'],
    ['DELETE', '/v1/devices/revoke-others', 405, 'POST'],
    ['PUT', `/v1/devices/${a.device.id}`, 405, 'DELETE'],
    ['GET', `/v1/devices/${a.device.id}`, 405, 'DELETE'],
    ['POST', `/v1/devices/${a.device.id}`, 405, 'DELETE'],
    ['GET', '/v1/devices/a/b', 404, null],
    ['GET', '/v1/devices/', 404, null],
  ]) {
    const res = await request(ctx.base, pathname, { method, token: a.deviceToken });
    assert.equal(res.status, expected, `${method} ${pathname}`);
    if (allow) {
      assert.equal(res.json.code, 'method_not_allowed');
      assert.equal(res.headers.get('allow'), allow);
    } else {
      assert.equal(res.json.code, 'not_found');
    }
    assertSecurityHeaders(res.headers, { label: `${method} ${pathname}` });
  }
  for (const [method, pathname] of [['GET', '/v1/devices'], ['DELETE', `/v1/devices/${a.device.id}`], ['POST', '/v1/devices/revoke-others']]) {
    const res = await request(ctx.base, pathname, { method });
    assert.equal(res.status, 401, `${method} ${pathname} sem token`);
    assert.equal(res.json.code, 'unauthorized');
  }
  await sleep(60);
  assert.equal(agent.commands.length, 0, 'nenhuma rota /v1/devices* pode chegar ao PC');

  // Já /v1/devicesx não é o namespace: segue o encaminhamento genérico de /v1/*.
  const forward = await request(ctx.base, '/v1/devicesx', { token: a.deviceToken });
  assert.equal(forward.status, 404);
  assert.equal(forward.json.path, '/v1/devicesx');
  assert.equal(agent.commands.length, 1);
  await agent.stop();
});

// ============================================================================
// persistência, concorrência e falha de disco
// ============================================================================

test('revogações persistem entre reinícios; estado atômico; lastSeenAt da listagem é gravado no shutdown', async (t) => {
  const dir = tmpDir('zerith-gw-dev-');
  t.after(() => removeDir(dir));
  const first = await setupGateway(t, {}, { tmpDir: dir, keepTmp: true });
  const a = await pairDevice(first.base, { deviceName: 'iPhone A' });
  const b = await pairDevice(first.base, { deviceName: 'iPhone B' });
  const c = await pairDevice(first.base, { deviceName: 'iPhone C' });
  const d = await pairDevice(first.base, { deviceName: 'iPhone D' });
  const e = await pairDevice(first.base, { deviceName: 'iPhone E' });

  // A revoga B; C chama revoke-others (remove A, D, E; mantém C).
  assert.equal((await request(first.base, `/v1/devices/${b.device.id}`, { method: 'DELETE', token: a.deviceToken })).status, 200);
  await sleep(15);
  const beforeList = Date.now();
  assert.equal((await request(first.base, '/v1/devices', { token: c.deviceToken })).status, 200);
  const afterList = Date.now();
  const beforeRevokeOthers = Date.now();
  const others = await request(first.base, '/v1/devices/revoke-others', { method: 'POST', token: c.deviceToken });
  const afterRevokeOthers = Date.now();
  assert.equal(others.status, 200);
  assert.deepEqual(others.json, { ok: true, revoked: 3 }); // A, D, E (B já tinha saído)
  await first.cleanup();

  const stateText = fs.readFileSync(first.config.stateFile, 'utf8');
  const state = JSON.parse(stateText);
  assert.equal(state.version, 1);
  assert.deepEqual(state.devices.map((x) => x.id), [c.device.id]);
  assert.equal(state.devices[0].name, 'iPhone C');
  assert.ok(state.devices[0].lastSeenAt >= beforeList, 'lastSeenAt atualizado pela listagem/revogação foi persistido');
  assert.ok(state.devices[0].lastSeenAt <= afterRevokeOthers);
  assert.ok(afterList >= beforeList && beforeRevokeOthers >= afterList);
  assert.equal(fs.readdirSync(dir).filter((name) => name.includes('.tmp-')).length, 0, 'sem temporários órfãos');
  for (const secret of [a.deviceToken, b.deviceToken, c.deviceToken, d.deviceToken, e.deviceToken, AGENT_TOKEN]) {
    assert.ok(!stateText.includes(secret), 'state.json só tem hashes');
  }

  // Reinício com o mesmo stateFile: só C continua válido.
  const second = await setupGateway(t, {}, { tmpDir: dir });
  assert.equal((await request(second.base, '/v1/me', { token: c.deviceToken })).status, 200);
  for (const revoked of [a, b, d, e]) {
    assert.equal((await request(second.base, '/v1/me', { token: revoked.deviceToken })).status, 401, `${revoked.device.name} deve continuar revogado após reinício`);
  }
  const list = await request(second.base, '/v1/devices', { token: c.deviceToken });
  assert.equal(list.status, 200);
  assert.deepEqual(list.json.devices.map((x) => x.id), [c.device.id]);
  assert.equal(list.json.currentDeviceId, c.device.id);
  // Pareamento novo volta a funcionar após o reinício.
  const fresh = await pairDevice(second.base, { deviceName: 'iPhone Novo' });
  assert.equal((await request(second.base, '/v1/me', { token: fresh.deviceToken })).status, 200);
  assert.equal(JSON.parse(fs.readFileSync(second.config.stateFile, 'utf8')).devices.length, 2);
});

test('revogações concorrentes de dispositivos distintos: todas persistem, estado consistente e sem temporários', async (t) => {
  const ctx = await setupGateway(t, { maxBodyBytes: 2097152 });
  const a = await pairDevice(ctx.base, { deviceName: 'iPhone A' });
  const others = [];
  for (let i = 0; i < 6; i += 1) others.push(await pairDevice(ctx.base, { deviceName: `iPhone ${i}` }));

  // Leitor concorrente: state.json sempre é JSON válido.
  let reading = true;
  let reads = 0;
  const reader = (async () => {
    while (reading) {
      try {
        const parsed = JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8'));
        assert.equal(parsed.version, 1);
        assert.ok(Array.isArray(parsed.devices) && parsed.devices.length <= 7);
        reads += 1;
      } catch (error) {
        if (error?.code !== 'ENOENT') throw error;
      }
      await sleep(1);
    }
  })();
  const results = await Promise.all(others.map((other) => request(ctx.base, `/v1/devices/${other.device.id}`, { method: 'DELETE', token: a.deviceToken })));
  reading = false;
  await reader;
  assert.ok(results.every((r) => r.status === 200 && r.json.revokedCurrent === false), `todas as revogações deveriam vencer: ${results.map((r) => r.status).join(',')}`);
  const state = JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8'));
  assert.deepEqual(state.devices.map((x) => x.id), [a.device.id]);
  assert.ok(reads > 0);
  for (const other of others) assert.equal((await request(ctx.base, '/v1/me', { token: other.deviceToken })).status, 401);
  assert.equal((await request(ctx.base, '/v1/me', { token: a.deviceToken })).status, 200);
  assert.equal(fs.readdirSync(ctx.tmpDir).filter((name) => name.includes('.tmp-')).length, 0);
});

test('falha de disco na revogação: rollback em memória, 500 internal_error, tokens seguem válidos; retry funciona depois', async (t) => {
  const dir = tmpDir('zerith-gw-devfail-');
  t.after(() => removeDir(dir));
  const dataDir = path.join(dir, 'dados');
  const ctx = await setupGateway(t, { stateFile: path.join(dataDir, 'state.json') }, { logLevel: 'error' });
  const a = await pairDevice(ctx.base, { deviceName: 'iPhone A' });
  const b = await pairDevice(ctx.base, { deviceName: 'iPhone B' });
  const c = await pairDevice(ctx.base, { deviceName: 'iPhone C' });

  // Bloqueia o diretório de estado: move o diretório (com o state.json válido) e
  // coloca um ARQUIVO no lugar, de modo que criar/gravar `dados/state.json` falhe.
  const dataBackup = path.join(dir, 'dados-backup');
  fs.renameSync(dataDir, dataBackup);
  fs.writeFileSync(dataDir, 'bloqueio proposital');

  const failed = await request(ctx.base, `/v1/devices/${c.device.id}`, { method: 'DELETE', token: a.deviceToken });
  assert.equal(failed.status, 500);
  assert.equal(failed.json.code, 'internal_error');
  assertSecurityHeaders(failed.headers, { label: '500 revogação' });
  // Rollback: C continua válido e listado.
  assert.equal((await request(ctx.base, '/v1/me', { token: c.deviceToken })).status, 200, 'C não pode ser revogado se não foi persistido');
  assert.equal(ctx.gw.store.count, 3);
  assert.deepEqual((await request(ctx.base, '/v1/devices', { token: a.deviceToken })).json.devices.map((x) => x.id).sort(), [a.device.id, b.device.id, c.device.id].sort());

  const failedOthers = await request(ctx.base, '/v1/devices/revoke-others', { method: 'POST', token: a.deviceToken });
  assert.equal(failedOthers.status, 500);
  assert.equal(failedOthers.json.code, 'internal_error');
  for (const token of [a.deviceToken, b.deviceToken, c.deviceToken]) {
    assert.equal((await request(ctx.base, '/v1/me', { token })).status, 200, 'rollback do revoke-others mantém todos válidos');
  }
  assert.equal(ctx.gw.store.count, 3);

  // Disco volta (diretório original restaurado com o state.json de antes): as mesmas operações funcionam e persistem.
  fs.rmSync(dataDir, { force: true });
  fs.renameSync(dataBackup, dataDir);
  const retry = await request(ctx.base, `/v1/devices/${c.device.id}`, { method: 'DELETE', token: a.deviceToken });
  assert.equal(retry.status, 200);
  assert.deepEqual(retry.json, { ok: true, revokedCurrent: false });
  assert.equal((await request(ctx.base, '/v1/me', { token: c.deviceToken })).status, 401);
  const retryOthers = await request(ctx.base, '/v1/devices/revoke-others', { method: 'POST', token: a.deviceToken });
  assert.equal(retryOthers.status, 200);
  assert.deepEqual(retryOthers.json, { ok: true, revoked: 1 });
  assert.equal((await request(ctx.base, '/v1/me', { token: b.deviceToken })).status, 401);
  assert.deepEqual(deviceIds(ctx.config.stateFile), [a.device.id]);
  const errors = ctx.logs.map((line) => JSON.parse(line)).filter((e) => e.event === 'state_save_failed');
  assert.ok(errors.length >= 1, 'falha de persistência é logada');
  for (const secret of [a.deviceToken, b.deviceToken, c.deviceToken, AGENT_TOKEN]) assert.ok(!logText(ctx.logs).includes(secret));
});

// ============================================================================
// Cabeçalhos de segurança em TODAS as respostas
// ============================================================================

test('cabeçalhos de segurança (sem HSTS em publicUrl http) em JSON, erros, 204, OPTIONS, encaminhadas e SSE; CORS preservado', async (t) => {
  const ctx = await setupGateway(t, {}, { logLevel: 'error' });
  const agent = new MockAgent(ctx.base, AGENT_TOKEN, { waitMs: 300 });
  t.after(() => agent.stop());
  agent.handler = (cmd) => {
    if (cmd.path === '/v1/echo-204') return { status: 204, headers: { 'x-zerith-empty': '1' }, body: '' };
    if (cmd.path === '/v1/echo-conflict') return { status: 409, headers: { 'content-type': 'application/json; charset=utf-8' }, body: JSON.stringify({ error: 'conflito', code: 'turn_in_progress', activeTurnId: 't1' }) };
    // O PC tenta impor cabeçalhos de segurança frouxos: devem ser descartados pela allowlist.
    return {
      status: 200,
      headers: {
        'content-type': 'application/json; charset=utf-8',
        'x-frame-options': 'SAMEORIGIN',
        'referrer-policy': 'unsafe-url',
        'permissions-policy': 'camera=*',
        'strict-transport-security': 'max-age=0',
        'x-content-type-options': 'snapshot',
        'x-zerith-ok': '1',
      },
      body: JSON.stringify({ ok: true }),
    };
  };
  await agent.start();
  const paired = await pairDevice(ctx.base, { deviceName: 'iPhone Seg' });
  const token = paired.deviceToken;

  const checks = [];
  const check = async (label, promise, { hsts = false } = {}) => {
    const res = await promise;
    assertSecurityHeaders(res.headers, { hsts, label });
    assert.equal(res.headers.get('access-control-allow-headers'), CORS_ALLOW_HEADERS, `${label}: CORS allow-headers (inclui Cache-Control)`);
    assert.equal(res.headers.get('access-control-allow-methods'), 'GET,POST,PATCH,DELETE,OPTIONS', `${label}: CORS allow-methods`);
    assert.equal(res.headers.get('access-control-expose-headers'), 'Content-Type', `${label}: CORS expose`);
    checks.push([label, res.status]);
    return res;
  };

  // Públicas / básicas.
  assert.equal((await check('healthz', request(ctx.base, '/healthz'))).status, 200);
  assert.equal((await check('ping', request(ctx.base, '/v1/ping'))).status, 200);
  const options = await check('OPTIONS /v1/devices', fetch(`${ctx.base}/v1/devices`, { method: 'OPTIONS', headers: { Origin: 'https://app.example', 'Access-Control-Request-Method': 'DELETE' } }));
  assert.equal(options.status, 204);
  assert.equal(await options.text(), '');
  // Erros.
  assert.equal((await check('401 /v1/me sem token', request(ctx.base, '/v1/me'))).status, 401);
  assert.equal((await check('401 /v1/devices token inválido', request(ctx.base, '/v1/devices', { token: 'errado' }))).status, 401);
  assert.equal((await check('404 rota inexistente', request(ctx.base, '/nao-existe'))).status, 404);
  assert.equal((await check('405 método errado', request(ctx.base, '/healthz', { method: 'POST' }))).status, 405);
  assert.equal((await check('400 JSON inválido', request(ctx.base, '/v1/pair', { method: 'POST', body: '{nope', headers: { 'Content-Type': 'application/json' } }))).status, 400);
  assert.equal((await check('404 DELETE dispositivo desconhecido', request(ctx.base, '/v1/devices/dev_000000000000000000000000', { method: 'DELETE', token }))).status, 404);
  assert.equal((await check('405 POST /v1/devices', request(ctx.base, '/v1/devices', { method: 'POST', token }))).status, 405);
  // Pareamento / agente.
  const created = await check('POST /v1/pairing-codes', request(ctx.base, '/v1/pairing-codes', { method: 'POST', agentToken: AGENT_TOKEN, body: {} }));
  assert.equal(created.status, 200);
  const wrongCode = await check('401 pair_invalid', request(ctx.base, '/v1/pair', { method: 'POST', body: { code: 'ZZZZ-ZZZZ', deviceName: 'X' } }));
  assert.equal(wrongCode.status, 401);
  const poll = await check('POST /agent/poll', request(ctx.base, '/agent/poll', { method: 'POST', agentToken: AGENT_TOKEN, body: { agent: { name: 'PC Seg', platform: 'linux', version: '1.2.0' }, waitMs: 0 } }));
  assert.equal(poll.status, 200);
  assert.equal((await check('POST /agent/respond desconhecido', request(ctx.base, '/agent/respond', { method: 'POST', agentToken: AGENT_TOKEN, body: { id: 'cmd_x', status: 200, body: '' } }))).status, 204);
  const event = await check('POST /agent/events', request(ctx.base, '/agent/events', { method: 'POST', agentToken: AGENT_TOKEN, body: { turnId: 'turno-seg', type: 'notice', data: { text: 'oi' } } }));
  assert.equal(event.status, 202);
  // Dispositivo.
  const me = await check('GET /v1/me', request(ctx.base, '/v1/me', { token }));
  assert.equal(me.status, 200);
  assert.equal((await check('GET /v1/devices', request(ctx.base, '/v1/devices', { token }))).status, 200);
  // Encaminhadas ao PC (200, 204, 409) — cabeçalhos do PC não afrouxam os do gateway.
  const forwarded = await check('forward 200', request(ctx.base, '/v1/echo-ok', { token, headers: { 'x-zerith-test': '1' } }));
  assert.equal(forwarded.status, 200);
  assert.equal(forwarded.headers.get('x-zerith-ok'), '1');
  const forwarded204 = await check('forward 204', request(ctx.base, '/v1/echo-204', { token }));
  assert.equal(forwarded204.status, 204);
  assert.equal(forwarded204.headers.get('x-zerith-empty'), '1');
  const forwarded409 = await check('forward 409', request(ctx.base, '/v1/echo-conflict', { token }));
  assert.equal(forwarded409.status, 409);
  assert.equal(forwarded409.json.code, 'turn_in_progress');
  // SSE 200, SSE 404 e SSE 400.
  const sse = await openSse(ctx.base, '/v1/turns/turno-seg/events', { token });
  assert.equal(sse.status, 200);
  assertSecurityHeaders(sse.headers, { label: 'SSE 200' });
  assert.equal(sse.headers.get('access-control-allow-headers'), CORS_ALLOW_HEADERS);
  await sse.waitForEvents(1);
  await sse.close();
  const sse404 = await openSse(ctx.base, '/v1/turns/nao-existe/events', { token });
  assert.equal(sse404.status, 404);
  assertSecurityHeaders(sse404.headers, { label: 'SSE 404' });
  const sse400 = await openSse(ctx.base, '/v1/turns/turno-seg/events?after=abc', { token });
  assert.equal(sse400.status, 400);
  assertSecurityHeaders(sse400.headers, { label: 'SSE 400' });
  // 413 (corpo acima do limite padrão de 2 MiB).
  const big = `{"text":"${'a'.repeat(2 * 1024 * 1024 + 1)}"}`;
  const tooBig = await check('413 payload_too_large', request(ctx.base, '/v1/echo-ok', { method: 'POST', token, body: big, headers: { 'Content-Type': 'application/json' } }));
  assert.equal(tooBig.status, 413);
  assert.equal(tooBig.json.code, 'payload_too_large');

  // Resposta crua a requisição HTTP malformada (clientError) também leva os cabeçalhos.
  const raw = await rawHttp(ctx.port, 'GET /healthz HTTP/1.1\r\nHost: localhost\r\nBad Header: x\r\n\r\n');
  assert.match(raw, /^HTTP\/1\.1 400 /, `resposta crua inesperada: ${raw.slice(0, 80)}`);
  for (const [name, value] of Object.entries(BASE_SECURITY)) {
    assert.ok(raw.toLowerCase().includes(`${name}: ${value}`.toLowerCase()), `resposta crua sem ${name}`);
  }
  assert.ok(!raw.toLowerCase().includes('strict-transport-security'), 'sem HSTS em publicUrl http');

  assert.ok(checks.length >= 20);
  await agent.stop();
});

test('HSTS: Strict-Transport-Security max-age=31536000 somente quando publicUrl é https (proxy TLS), em todas as respostas', async (t) => {
  const ctx = await setupGateway(t, {}, { logLevel: 'error' });
  const agent = new MockAgent(ctx.base, AGENT_TOKEN, { waitMs: 300 });
  t.after(() => agent.stop());
  agent.handler = (cmd) => (cmd.path === '/v1/echo-204'
    ? { status: 204, headers: {}, body: '' }
    : { status: 200, headers: { 'content-type': 'application/json; charset=utf-8', 'strict-transport-security': 'max-age=0' }, body: '{"ok":true}' });
  await agent.start();
  const paired = await pairDevice(ctx.base, { deviceName: 'iPhone HSTS' });
  const token = paired.deviceToken;

  // O gateway continua falando HTTP localmente (proxy na frente), mas a URL pública é https.
  ctx.gw.setPublicUrl('https://gw.exemplo.com');
  const hsts = { hsts: true };
  const check = async (label, promise) => {
    const res = await promise;
    assertSecurityHeaders(res.headers, { ...hsts, label });
    return res;
  };

  assert.equal((await check('healthz https', request(ctx.base, '/healthz'))).headers.get('strict-transport-security'), 'max-age=31536000');
  assert.equal((await check('ping https', request(ctx.base, '/v1/ping'))).status, 200);
  const created = await check('pairing-codes https', request(ctx.base, '/v1/pairing-codes', { method: 'POST', agentToken: AGENT_TOKEN, body: {} }));
  assert.equal(created.json.gatewayUrl, 'https://gw.exemplo.com', 'gatewayUrl usa a publicUrl https');
  assert.equal((await check('pair inválido https', request(ctx.base, '/v1/pair', { method: 'POST', body: { code: 'AAAA-AAAA', deviceName: 'X' } }))).status, 401);
  const options = await check('OPTIONS https', fetch(`${ctx.base}/v1/devices`, { method: 'OPTIONS' }));
  assert.equal(options.status, 204);
  assert.equal((await check('401 https', request(ctx.base, '/v1/me'))).status, 401);
  assert.equal((await check('404 https', request(ctx.base, '/rota-inexistente'))).status, 404);
  const me = await check('GET /v1/me https', request(ctx.base, '/v1/me', { token }));
  assert.equal(me.json.gateway.url, 'https://gw.exemplo.com');
  const list = await check('GET /v1/devices https', request(ctx.base, '/v1/devices', { token }));
  assert.equal(list.status, 200);
  const forward = await check('forward 200 https', request(ctx.base, '/v1/echo-ok', { token }));
  assert.equal(forward.headers.get('strict-transport-security'), 'max-age=31536000', 'PC não consegue sobrescrever HSTS');
  assert.equal((await check('forward 204 https', request(ctx.base, '/v1/echo-204', { token }))).status, 204);
  const event = await check('event https', request(ctx.base, '/agent/events', { method: 'POST', agentToken: AGENT_TOKEN, body: { turnId: 'turno-hsts', type: 'notice', data: { text: 'x' } } }));
  assert.equal(event.status, 202);
  const sse = await openSse(ctx.base, '/v1/turns/turno-hsts/events', { token });
  assert.equal(sse.status, 200);
  assertSecurityHeaders(sse.headers, { ...hsts, label: 'SSE https' });
  await sse.waitForEvents(1);
  await sse.close();
  const sse404 = await openSse(ctx.base, '/v1/turns/inexistente/events', { token });
  assert.equal(sse404.status, 404);
  assertSecurityHeaders(sse404.headers, { ...hsts, label: 'SSE 404 https' });
  // Revogação (200) e erro de dispositivo (404) com HSTS.
  const other = await pairDevice(ctx.base, { deviceName: 'Outro' });
  const revoked = await check('DELETE https', request(ctx.base, `/v1/devices/${other.device.id}`, { method: 'DELETE', token }));
  assert.deepEqual(revoked.json, { ok: true, revokedCurrent: false });
  assert.equal((await check('404 DELETE https', request(ctx.base, '/v1/devices/dev_000000000000000000000000', { method: 'DELETE', token }))).status, 404);

  // Resposta crua de HTTP malformado também inclui HSTS quando publicUrl é https.
  const raw = await rawHttp(ctx.port, 'GET /healthz HTTP/1.1\r\nHost: localhost\r\nBad Header: x\r\n\r\n');
  assert.match(raw, /^HTTP\/1\.1 400 /);
  assert.ok(raw.toLowerCase().includes('strict-transport-security: max-age=31536000'), 'clientError com HSTS');
  assert.ok(raw.toLowerCase().includes('x-frame-options: deny'));

  // De volta para http: HSTS some (decisão dinâmica por publicUrl).
  ctx.gw.setPublicUrl(ctx.base);
  const plain = await request(ctx.base, '/healthz');
  assert.equal(plain.headers.get('strict-transport-security'), null);
  assertSecurityHeaders(plain.headers, { hsts: false, label: 'healthz http após voltar' });
  await agent.stop();
});
