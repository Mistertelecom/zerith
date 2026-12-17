import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';

import {
  setupGateway, request, pairDevice, createPairingCode, openSse, agentPoll,
  AGENT_TOKEN, sleep, tmpDir, removeDir, waitUntil, logText,
} from './helpers.mjs';
import { sha256Hex } from '../src/util.mjs';

test('persistência entre reinícios: dispositivos sobrevivem; códigos, streams e presença não', async (t) => {
  const dir = tmpDir();
  t.after(() => removeDir(dir));

  // --- 1ª instância ---
  const first = await setupGateway(t, {}, { tmpDir: dir, keepTmp: true });
  const a = await pairDevice(first.base, { deviceName: 'iPhone da Ana', platform: 'ios' });
  await sleep(20);
  const b = await pairDevice(first.base, { deviceName: 'iPad do Bruno', platform: 'ipados' });
  assert.notEqual(a.device.id, b.device.id);
  assert.notEqual(a.deviceToken, b.deviceToken);
  const meA = await request(first.base, '/v1/me', { token: a.deviceToken });
  assert.equal(meA.status, 200);

  // Código pendente e stream em memória não devem persistir.
  const pendingCode = await createPairingCode(first.base);
  assert.equal((await request(first.base, '/agent/events', { method: 'POST', agentToken: AGENT_TOKEN, body: { turnId: 'turno-efemero', type: 'notice', data: { text: 'x' } } })).status, 202);
  assert.equal((await agentPoll(first.base, { waitMs: 0 })).status, 200); // agente online na 1ª instância
  assert.equal((await request(first.base, '/v1/ping')).json.agentOnline, true);

  // Shutdown limpo (flush do lastSeenAt debounced).
  await first.cleanup();

  // Estado em disco: exatamente o formato do contrato, sem tokens em claro.
  const stateText = fs.readFileSync(first.config.stateFile, 'utf8');
  const state = JSON.parse(stateText);
  assert.deepEqual(Object.keys(state).sort(), ['devices', 'version']);
  assert.equal(state.version, 1);
  assert.equal(state.devices.length, 2);
  for (const stored of state.devices) {
    assert.deepEqual(Object.keys(stored).sort(), ['createdAt', 'id', 'lastSeenAt', 'name', 'platform', 'tokenHash']);
    assert.match(stored.tokenHash, /^[0-9a-f]{64}$/);
    assert.equal(typeof stored.lastSeenAt, 'number');
  }
  const storedA = state.devices.find((d) => d.id === a.device.id);
  const storedB = state.devices.find((d) => d.id === b.device.id);
  assert.equal(storedA.name, 'iPhone da Ana');
  assert.equal(storedA.tokenHash, sha256Hex(a.deviceToken));
  assert.equal(storedB.name, 'iPad do Bruno');
  assert.equal(storedB.platform, 'ipados');
  assert.ok(storedA.lastSeenAt > storedA.createdAt, 'lastSeenAt do dispositivo é atualizado pelo uso e persistido no shutdown');
  for (const secret of [a.deviceToken, b.deviceToken, AGENT_TOKEN, pendingCode.code, pendingCode.code.replace('-', '')]) {
    assert.ok(!stateText.includes(secret), 'state.json não pode conter segredo em claro');
  }

  // --- 2ª instância (mesmo stateFile) ---
  const second = await setupGateway(t, {}, { tmpDir: dir });
  const meA2 = await request(second.base, '/v1/me', { token: a.deviceToken });
  assert.equal(meA2.status, 200, 'token do dispositivo continua válido após reinício');
  assert.deepEqual(meA2.json.device, { id: a.device.id, name: 'iPhone da Ana', platform: 'ios', createdAt: a.device.createdAt });
  const meB2 = await request(second.base, '/v1/me', { token: b.deviceToken });
  assert.equal(meB2.status, 200);
  assert.equal(meB2.json.device.name, 'iPad do Bruno');
  assert.equal(meB2.json.device.platform, 'ipados');

  // Presença é memória: agente aparece offline e lastSeenAt null até novo poll.
  assert.equal((await request(second.base, '/v1/ping')).json.agentOnline, false);
  assert.equal(meA2.json.agent.online, false);
  assert.equal(meA2.json.agent.lastSeenAt, null);

  // Código pendente e stream não sobrevivem ao reinício.
  const oldCode = await request(second.base, '/v1/pair', { method: 'POST', body: { code: pendingCode.code, deviceName: 'Tarde', platform: 'ios' } });
  assert.equal(oldCode.status, 401);
  assert.equal(oldCode.json.code, 'pair_invalid');
  const oldStream = await openSse(second.base, '/v1/turns/turno-efemero/events', { token: a.deviceToken });
  assert.equal(oldStream.status, 404);
  assert.equal(oldStream.json.code, 'stream_not_found');

  // Token antigo forjado/errado não funciona; pareamento novo persiste e soma ao estado.
  assert.equal((await request(second.base, '/v1/me', { token: `${a.deviceToken}x` })).status, 401);
  const c = await pairDevice(second.base, { deviceName: 'iPhone Novo' });
  assert.equal((await request(second.base, '/v1/me', { token: c.deviceToken })).status, 200);
  const state2 = JSON.parse(fs.readFileSync(second.config.stateFile, 'utf8'));
  assert.equal(state2.devices.length, 3);
  assert.equal(state2.devices.filter((d) => d.id === a.device.id || d.id === b.device.id).length, 2, 'dispositivos antigos preservados');
  assert.equal(state2.devices.find((d) => d.id === c.device.id).tokenHash, sha256Hex(c.deviceToken));
  assert.ok(!fs.readFileSync(second.config.stateFile, 'utf8').includes(c.deviceToken));
  const leftover = fs.readdirSync(dir).filter((name) => name.includes('.tmp-'));
  assert.deepEqual(leftover, [], 'sem temporários órfãos após gravações e reinício');
});

test('estado atômico sob concorrência: 12 pareamentos simultâneos persistem todos e o arquivo nunca fica parcial', async (t) => {
  const ctx = await setupGateway(t, { maxActivePairingCodes: 12 }, { logLevel: 'info' });
  const codes = [];
  for (let i = 0; i < 12; i += 1) codes.push((await createPairingCode(ctx.base)).code);

  // Leitor concorrente: cada leitura do state.json deve ser JSON válido e com devices coerentes.
  const observed = [];
  let reading = true;
  const reader = (async () => {
    while (reading) {
      try {
        const text = fs.readFileSync(ctx.config.stateFile, 'utf8');
        const parsed = JSON.parse(text);
        assert.equal(parsed.version, 1);
        assert.ok(Array.isArray(parsed.devices) && parsed.devices.length <= 12);
        observed.push(parsed.devices.length);
      } catch (error) {
        if (error && error.code === 'ENOENT') { /* antes do primeiro pareamento concluir */ } else throw error;
      }
      await sleep(1);
    }
  })();

  const results = await Promise.all(codes.map((code, i) => request(ctx.base, '/v1/pair', { method: 'POST', body: { code, deviceName: `iPhone ${i}`, platform: 'ios' } })));
  reading = false;
  await reader;

  assert.ok(results.every((r) => r.status === 200), `todos os 12 pareamentos deveriam vencer: ${results.map((r) => r.status).join(',')}`);
  const state = JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8'));
  assert.equal(state.devices.length, 12);
  assert.equal(new Set(state.devices.map((d) => d.id)).size, 12);
  assert.equal(new Set(state.devices.map((d) => d.tokenHash)).size, 12);
  for (const r of results) {
    assert.equal(sha256Hex(r.json.deviceToken), state.devices.find((d) => d.id === r.json.device.id).tokenHash);
  }
  assert.deepEqual(state.devices.map((d) => d.name).sort(), Array.from({ length: 12 }, (_, i) => `iPhone ${i}`).sort());
  for (const r of results.slice(0, 3)) assert.equal((await request(ctx.base, '/v1/me', { token: r.json.deviceToken })).status, 200);
  assert.deepEqual(fs.readdirSync(ctx.tmpDir).filter((name) => name.includes('.tmp-')), []);
  assert.ok(observed.length > 0, 'leitor concorrente observou o arquivo');
  assert.ok(observed.every((n) => n >= 0 && n <= 12));
  assert.equal(observed[observed.length - 1], 12);
});

test('state.json corrompido ou inválido → start falha com erro claro, sem sobrescrever o arquivo', async (t) => {
  const cases = [
    ['JSON quebrado', '{"version":1,"devices":[', /state: JSON inválido/],
    ['versão desconhecida', JSON.stringify({ version: 2, devices: [] }), /versão não suportada/],
    ['devices ausente', JSON.stringify({ version: 1 }), /array "devices"/],
    ['device sem tokenHash', JSON.stringify({ version: 1, devices: [{ id: 'dev_1', name: 'x', platform: 'ios', createdAt: 1, lastSeenAt: 1 }] }), /tokenHash/],
    ['tokenHash inválido', JSON.stringify({ version: 1, devices: [{ id: 'dev_1', name: 'x', platform: 'ios', createdAt: 1, lastSeenAt: 1, tokenHash: 'zz' }] }), /tokenHash/],
    ['tokenHash duplicado', JSON.stringify({ version: 1, devices: [
      { id: 'dev_1', name: 'a', platform: 'ios', createdAt: 1, lastSeenAt: 1, tokenHash: 'a'.repeat(64) },
      { id: 'dev_2', name: 'b', platform: 'ios', createdAt: 1, lastSeenAt: 1, tokenHash: 'a'.repeat(64) },
    ] }), /duplicado/],
    ['não é objeto', '[]', /objeto JSON/],
  ];
  for (const [label, content, pattern] of cases) {
    const dir = tmpDir('zerith-gw-badstate-');
    const stateFile = path.join(dir, 'state.json');
    fs.writeFileSync(stateFile, content);
    try {
      let error = null;
      try {
        await setupGateway(t, { stateFile }, { tmpDir: dir, keepTmp: true });
      } catch (caught) {
        error = caught;
      }
      assert.ok(error, `${label}: start deveria falhar`);
      assert.match(error.message, pattern, `${label}: ${error.message}`);
      assert.equal(fs.readFileSync(stateFile, 'utf8'), content, `${label}: arquivo original não pode ser sobrescrito`);
    } finally {
      await removeDir(dir);
    }
  }
});

test('state.json com permissão frouxa é corrigido para 0600 no carregamento (POSIX)', async (t) => {
  if (process.platform === 'win32') { t.skip('permissões POSIX não se aplicam ao Windows'); return; }
  const dir = tmpDir();
  t.after(() => removeDir(dir));
  const first = await setupGateway(t, {}, { tmpDir: dir, keepTmp: true });
  await pairDevice(first.base);
  await first.cleanup();
  fs.chmodSync(first.config.stateFile, 0o644);
  assert.equal(fs.statSync(first.config.stateFile).mode & 0o777, 0o644);
  const second = await setupGateway(t, {}, { tmpDir: dir, logLevel: 'warn' });
  assert.equal(fs.statSync(second.config.stateFile).mode & 0o777, 0o600, 'gateway corrige permissão para 0600');
  assert.ok(logText(second.logs).includes('state_permissions_hardened'));
  assert.equal((await request(second.base, '/v1/ping')).status, 200);
});

test('falha ao gravar estado durante pareamento: código não é consumido, token não é entregue e o gateway segue íntegro', async (t) => {
  const dir = tmpDir();
  t.after(() => removeDir(dir));
  const dataDir = path.join(dir, 'dados');
  const ctx = await setupGateway(t, { stateFile: path.join(dataDir, 'state.json') }, { logLevel: 'error' });
  assert.equal((await request(ctx.base, '/v1/ping')).status, 200);

  // Depois do start, bloqueia o diretório de estado: troca o diretório por um ARQUIVO.
  fs.rmdirSync(dataDir);
  fs.writeFileSync(dataDir, 'bloqueio proposital');
  const code = await createPairingCode(ctx.base);
  const res = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: code.code, deviceName: 'iPhone', platform: 'ios' } });
  assert.equal(res.status, 500);
  assert.equal(res.json.code, 'internal_error');
  assert.ok(!res.text.includes('deviceToken'), 'token não pode ser entregue se o dispositivo não foi persistido');
  assert.equal(ctx.gw.store.count, 0, 'dispositivo não fica em memória se não pôde ser persistido');

  // O código foi devolvido e continua utilizável quando o disco volta a funcionar (sem reiniciar).
  fs.rmSync(dataDir, { recursive: true, force: true });
  const retry = await request(ctx.base, '/v1/pair', { method: 'POST', body: { code: code.code, deviceName: 'iPhone', platform: 'ios' } });
  assert.equal(retry.status, 200);
  assert.equal((await request(ctx.base, '/v1/me', { token: retry.json.deviceToken })).status, 200);
  assert.equal(ctx.gw.store.count, 1);
  const state = JSON.parse(fs.readFileSync(ctx.config.stateFile, 'utf8'));
  assert.equal(state.devices.length, 1);
});
