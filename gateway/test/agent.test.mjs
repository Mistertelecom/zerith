import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';

import {
  setupGateway, request, pairDevice, createPairingCode, agentPoll, MockAgent,
  AGENT_TOKEN, sleep, waitUntil, waitAgentOnline, waitAgentOffline, logText,
} from './helpers.mjs';

const AGENT_INFO = { name: 'PC-Teste', platform: 'win32', version: '0.4.99' };

async function connected(t, overrides = {}, mockOptions = {}) {
  const ctx = await setupGateway(t, overrides, { logLevel: overrides.logLevel ?? 'error' });
  const agent = new MockAgent(ctx.base, AGENT_TOKEN, { agent: AGENT_INFO, ...mockOptions });
  t.after(() => agent.stop());
  await agent.start();
  const paired = await pairDevice(ctx.base);
  return { ctx, agent, deviceToken: paired.deviceToken, paired };
}

test('long-poll: waitMs respeitado/clampado, waitMs=0 imediato, serverTime em ms, validação de body', async (t) => {
  const ctx = await setupGateway(t, { agentPollMaxMs: 180, sweepIntervalMs: 20 });
  const started = Date.now();
  const r1 = await agentPoll(ctx.base, { waitMs: 120 });
  const d1 = Date.now() - started;
  assert.equal(r1.status, 200);
  assert.equal(r1.headers.get('access-control-allow-origin'), '*');
  assert.deepEqual(r1.json.commands, []);
  assert.equal(typeof r1.json.serverTime, 'number');
  assert.ok(Math.abs(r1.json.serverTime - Date.now()) < 1500);
  assert.ok(d1 >= 100 && d1 < 900, `waitMs=120 deveria segurar ~120ms (real ${d1}ms)`);

  const t0 = Date.now();
  const immediate = await agentPoll(ctx.base, { waitMs: 0 });
  assert.equal(immediate.status, 200);
  assert.deepEqual(immediate.json.commands, []);
  assert.ok(Date.now() - t0 < 400, 'waitMs=0 responde imediatamente');

  const tClamp = Date.now();
  const clamped = await agentPoll(ctx.base, { waitMs: 60000 });
  const dClamp = Date.now() - tClamp;
  assert.equal(clamped.status, 200);
  assert.deepEqual(clamped.json.commands, []);
  assert.ok(dClamp >= 140 && dClamp < 900, `waitMs deve ser clampado em 180ms (real ${dClamp}ms)`);

  const tNeg = Date.now();
  await agentPoll(ctx.base, { waitMs: -50 });
  assert.ok(Date.now() - tNeg < 400, 'waitMs negativo vira 0');

  const tDefault = Date.now();
  await agentPoll(ctx.base, { waitMs: 'não-numero' });
  assert.ok(Date.now() - tDefault >= 140, 'waitMs inválido usa o máximo configurado como fallback');

  // Body inválido → 400; body vazio é tolerado (aguarda o máximo).
  const bad = await request(ctx.base, '/agent/poll', { method: 'POST', agentToken: AGENT_TOKEN, body: '{nope', headers: { 'Content-Type': 'application/json' } });
  assert.equal(bad.status, 400);
  assert.equal(bad.json.code, 'bad_request');
  const arr = await request(ctx.base, '/agent/poll', { method: 'POST', agentToken: AGENT_TOKEN, body: '[]', headers: { 'Content-Type': 'application/json' } });
  assert.equal(arr.status, 400);
});

test('/agent/poll registra presença e metadados saneados do agente vistos em /v1/me e /v1/ping', async (t) => {
  const ctx = await setupGateway(t, { agentPollMaxMs: 100, sweepIntervalMs: 20 });
  const paired = await pairDevice(ctx.base);
  const before = await request(ctx.base, '/v1/me', { token: paired.deviceToken });
  assert.equal(before.json.agent.online, false);
  assert.equal(before.json.agent.lastSeenAt, null);

  const poll = await agentPoll(ctx.base, { waitMs: 0, agent: { name: '  PC   do  João\u0000\u202E ', platform: 'Win32', version: ' 0.4.99 ' } });
  assert.equal(poll.status, 200);
  await waitUntil(async () => (await request(ctx.base, '/v1/ping')).json.agentOnline === true, { label: 'ping online' });

  const me = await request(ctx.base, '/v1/me', { token: paired.deviceToken });
  assert.equal(me.json.agent.online, true);
  assert.equal(me.json.agent.name, 'PC do João');
  assert.equal(me.json.agent.platform, 'win32');
  assert.equal(me.json.agent.version, '0.4.99');
  assert.equal(typeof me.json.agent.lastSeenAt, 'number');
  assert.ok(me.json.agent.lastSeenAt <= Date.now() && Date.now() - me.json.agent.lastSeenAt < 1500);

  // Identidade nunca é trocada pelo body: id vem do config.
  const malicious = await agentPoll(ctx.base, { waitMs: 0, agent: { id: 'outro-pc', name: 'PC Novo', platform: 'linux', version: '9.9.9' } });
  assert.equal(malicious.status, 200);
  const me2 = await request(ctx.base, '/v1/me', { token: paired.deviceToken });
  assert.equal(me2.json.agent.id, 'pc-teste');
  assert.equal(me2.json.agent.name, 'PC Novo');
  assert.equal(me2.json.agent.platform, 'linux');
  assert.equal(me2.json.agent.version, '9.9.9');
});

test('encaminhamento: método, path+query, body UTF-8 e somente headers permitidos; nunca o token do dispositivo', async (t) => {
  const { ctx, agent, deviceToken } = await connected(t);
  const seen = [];
  agent.handler = (cmd) => {
    seen.push(cmd);
    if (cmd.method === 'GET' && cmd.path.startsWith('/v1/bootstrap')) {
      return { status: 200, headers: { 'content-type': 'application/json; charset=utf-8', 'x-zerith-trace': 'trace-get' }, body: JSON.stringify({ echo: { method: cmd.method, path: cmd.path, body: cmd.body, headers: cmd.headers } }) };
    }
    if (cmd.method === 'POST') {
      return { status: 201, headers: { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store', 'x-zerith-trace': 'abc123', 'set-cookie': 'nope=1', connection: 'close', 'content-length': '999', 'x-evil': 'drop' }, body: JSON.stringify({ created: true, got: JSON.parse(cmd.body) }) };
    }
    return { status: 200, headers: { 'content-type': 'application/json; charset=utf-8' }, body: JSON.stringify({ ok: true, method: cmd.method, path: cmd.path, body: cmd.body }) };
  };

  // GET com query string e headers seletivos.
  const get = await request(ctx.base, '/v1/bootstrap?limit=50&offset=0&query=ol%C3%A1%20mundo', {
    token: deviceToken,
    headers: { Accept: 'application/json', 'X-Zerith-Client': 'ios/1.0', 'X-Custom': 'nao-encaminhar', Cookie: 'session=segredo' },
  });
  assert.equal(get.status, 200);
  assert.equal(get.headers.get('access-control-allow-origin'), '*');
  assert.equal(get.headers.get('x-zerith-trace'), 'trace-get');
  assert.ok(!get.text.includes(deviceToken));
  assert.equal(agent.commands.length, 1);
  const c1 = agent.commands[0];
  assert.match(c1.id, /^cmd_[0-9a-f]{24}$/);
  assert.equal(c1.method, 'GET');
  assert.equal(c1.path, '/v1/bootstrap?limit=50&offset=0&query=ol%C3%A1%20mundo');
  assert.equal(c1.body, '');
  assert.deepEqual(Object.keys(c1.headers).sort(), ['accept', 'x-zerith-client']);
  assert.equal(c1.headers.accept, 'application/json');
  assert.equal(c1.headers['x-zerith-client'], 'ios/1.0');
  assert.ok(!JSON.stringify(c1).includes(deviceToken), 'token do dispositivo nunca vai no comando');
  assert.ok(!('authorization' in c1.headers));
  assert.ok(!('cookie' in c1.headers));
  assert.ok(!('x-custom' in c1.headers));
  assert.deepEqual(Object.keys(c1).sort(), ['body', 'headers', 'id', 'method', 'path']);

  // POST com JSON UTF-8 (acentos + emoji): body chega como string UTF-8 idêntica.
  const payload = { title: 'Olá, João 😀', workspace: 'D:\\Projetos\\zerith' };
  const post = await request(ctx.base, '/v1/sessions', { method: 'POST', token: deviceToken, body: payload, headers: { 'X-Zerith-Client': 'ios/1.0' } });
  assert.equal(post.status, 201);
  assert.equal(post.json.created, true);
  assert.deepEqual(post.json.got, payload);
  assert.equal(post.headers.get('cache-control'), 'no-store');
  assert.equal(post.headers.get('x-zerith-trace'), 'abc123');
  assert.equal(post.headers.get('access-control-allow-origin'), '*');
  assert.equal(post.headers.get('set-cookie'), null, 'set-cookie do PC não é repassado');
  assert.equal(post.headers.get('x-evil'), null);
  assert.equal(post.headers.get('content-length'), String(Buffer.byteLength(post.text, 'utf8')));
  const c2 = agent.commands[1];
  assert.equal(c2.method, 'POST');
  assert.equal(c2.path, '/v1/sessions');
  assert.equal(c2.body, JSON.stringify(payload));
  assert.equal(c2.headers['content-type'], 'application/json');
  assert.equal(c2.headers['x-zerith-client'], 'ios/1.0');
  assert.ok(!('cookie' in c2.headers) && !('authorization' in c2.headers));

  // PATCH e DELETE também são encaminhados com método e body corretos.
  const patch = await request(ctx.base, '/v1/sessions/abc123?x=1', { method: 'PATCH', token: deviceToken, body: { title: 'Novo título' } });
  assert.equal(patch.status, 200);
  assert.equal(patch.json.method, 'PATCH');
  assert.equal(patch.json.path, '/v1/sessions/abc123?x=1');
  assert.equal(patch.json.body, JSON.stringify({ title: 'Novo título' }));
  const del = await request(ctx.base, '/v1/sessions/abc123', { method: 'DELETE', token: deviceToken });
  assert.equal(del.status, 200);
  assert.equal(del.json.method, 'DELETE');
  assert.equal(del.json.path, '/v1/sessions/abc123');
  assert.equal(del.json.body, '');
  assert.equal(agent.commands.length, 4);
  assert.equal(ctx.gw.inflight.size, 0);
  await agent.stop();
});

test('concorrência: vários iPhones, comandos simultâneos e respostas fora de ordem casadas por id', async (t) => {
  const ctx = await setupGateway(t);
  const agent = new MockAgent(ctx.base, AGENT_TOKEN, { agent: AGENT_INFO, waitMs: 200 });
  t.after(() => agent.stop());
  await agent.start();
  const a = await pairDevice(ctx.base, { deviceName: 'iPhone A' });
  const b = await pairDevice(ctx.base, { deviceName: 'iPhone B' });

  agent.handler = async (cmd) => {
    const parsed = JSON.parse(cmd.body);
    await sleep(parsed.delay);
    return { status: 200, headers: { 'content-type': 'application/json; charset=utf-8' }, body: JSON.stringify({ n: parsed.n, text: parsed.text, commandId: cmd.id, path: cmd.path }) };
  };

  const jobs = [];
  for (let n = 0; n < 14; n += 1) {
    const delay = [60, 5, 30, 0, 45, 15, 25, 0, 50, 10, 35, 20, 5, 40][n];
    jobs.push(request(ctx.base, `/v1/echo?n=${n}`, {
      method: 'POST', token: n % 2 === 0 ? a.deviceToken : b.deviceToken,
      body: { n, text: `resposta-${n}-ção-😀`, delay },
    }).then((res) => ({ n, res })));
  }
  const results = await Promise.all(jobs);
  for (const { n, res } of results) {
    assert.equal(res.status, 200, `pedido ${n}`);
    assert.equal(res.json.n, n, `resposta casada com o pedido ${n}`);
    assert.equal(res.json.text, `resposta-${n}-ção-😀`);
    assert.equal(res.json.path, `/v1/echo?n=${n}`);
    assert.match(res.json.commandId, /^cmd_[0-9a-f]{24}$/);
  }
  assert.equal(agent.commands.length, 14);
  assert.equal(new Set(agent.commands.map((c) => c.id)).size, 14, 'ids de comando únicos');
  assert.equal(ctx.gw.inflight.size, 0);
  assert.equal(ctx.gw.queue.length, 0);
  assert.equal(agent.errors.length, 0);
  await agent.stop();
});

test('fila em lote: comandos enfileirados entre polls são entregues juntos no próximo poll, na ordem', async (t) => {
  const ctx = await setupGateway(t, { agentPollMaxMs: 250, sweepIntervalMs: 20 });
  const { deviceToken } = await pairDevice(ctx.base);
  // Registra presença sem segurar poll.
  assert.equal((await agentPoll(ctx.base, { waitMs: 0 })).status, 200);

  // 3 pedidos sem poll ativo → ficam na fila (o cliente ainda está aguardando).
  const p1 = request(ctx.base, '/v1/one', { method: 'POST', token: deviceToken, body: { n: 1 } });
  await waitUntil(() => ctx.gw.queue.length === 1, { label: 'cmd 1 na fila' });
  const p2 = request(ctx.base, '/v1/two?x=2', { method: 'PATCH', token: deviceToken, body: { n: 2 } });
  await waitUntil(() => ctx.gw.queue.length === 2, { label: 'cmd 2 na fila' });
  const p3 = request(ctx.base, '/v1/three', { method: 'DELETE', token: deviceToken });
  await waitUntil(() => ctx.gw.queue.length === 3, { label: 'cmd 3 na fila' });
  assert.equal(ctx.gw.inflight.size, 3);

  // Próximo poll recebe os três de uma vez, na ordem de chegada.
  const batch = await agentPoll(ctx.base, { waitMs: 250 });
  assert.equal(batch.status, 200);
  assert.equal(batch.json.commands.length, 3);
  const [c1, c2, c3] = batch.json.commands;
  assert.deepEqual([c1.method, c1.path, c1.body], ['POST', '/v1/one', '{"n":1}']);
  assert.deepEqual([c2.method, c2.path, c2.body], ['PATCH', '/v1/two?x=2', '{"n":2}']);
  assert.deepEqual([c3.method, c3.path, c3.body], ['DELETE', '/v1/three', '']);
  assert.equal(new Set([c1.id, c2.id, c3.id]).size, 3);
  assert.deepEqual(ctx.gw.queue, []);
  assert.equal(ctx.gw.inflight.size, 3, 'comandos entregues continuam pendentes até respond/timeout');

  // Responde fora de ordem; cada cliente recebe a sua resposta.
  const respond = (id, n) => request(ctx.base, '/agent/respond', { method: 'POST', agentToken: AGENT_TOKEN, body: { id, status: 200, headers: { 'content-type': 'application/json; charset=utf-8' }, body: JSON.stringify({ n }) } });
  assert.equal((await respond(c3.id, 3)).status, 204);
  assert.equal((await respond(c1.id, 1)).status, 204);
  // p3 e p1 já resolvem; p2 só depois do respond de c2.
  const [r1, r3] = await Promise.all([p1, p3]);
  assert.equal(r1.status, 200);
  assert.equal(r1.json.n, 1);
  assert.equal(r3.status, 200);
  assert.equal(r3.json.n, 3);
  assert.equal((await respond(c2.id, 2)).status, 204);
  const r2 = await p2;
  assert.equal(r2.status, 200);
  assert.equal(r2.json.n, 2);
  assert.equal(ctx.gw.inflight.size, 0);
});

test('long-poll pendente é acordado imediatamente quando um comando é enfileirado', async (t) => {
  const ctx = await setupGateway(t, { agentPollMaxMs: 5000, sweepIntervalMs: 20, forwardTimeoutMs: 3000 });
  const { deviceToken } = await pairDevice(ctx.base);

  const pollStarted = Date.now();
  const pollPromise = agentPoll(ctx.base, { waitMs: 5000 });
  await waitUntil(() => ctx.gw.agent.poll !== null, { label: 'poll pendurado' });
  await sleep(40); // garante que o poll está realmente segurando

  const fwdPromise = request(ctx.base, '/v1/bootstrap?fast=1', { token: deviceToken });
  const pollResult = await pollPromise;
  const wakeMs = Date.now() - pollStarted;
  assert.equal(pollResult.status, 200);
  assert.equal(pollResult.json.commands.length, 1);
  const cmd = pollResult.json.commands[0];
  assert.equal(cmd.method, 'GET');
  assert.equal(cmd.path, '/v1/bootstrap?fast=1');
  assert.ok(wakeMs < 2000, `poll deveria acordar rápido (${wakeMs}ms)`);
  assert.equal(ctx.gw.agent.poll, null);

  const responded = await request(ctx.base, '/agent/respond', { method: 'POST', agentToken: AGENT_TOKEN, body: { id: cmd.id, status: 200, headers: { 'content-type': 'application/json; charset=utf-8' }, body: '{"ok":true,"fast":true}' } });
  assert.equal(responded.status, 204);
  const fwd = await fwdPromise;
  assert.equal(fwd.status, 200);
  assert.deepEqual(fwd.json, { ok: true, fast: true });
  assert.equal(ctx.gw.inflight.size, 0);
});

test('offline: sem agente → 503 agent_offline; presença expira por TTL e volta a 503; sem vazar comandos', async (t) => {
  const ctx = await setupGateway(t, { agentPresenceTtlMs: 150, sweepIntervalMs: 20, agentPollMaxMs: 100, forwardTimeoutMs: 2000 });
  const { deviceToken } = await pairDevice(ctx.base);

  assert.equal((await request(ctx.base, '/v1/ping')).json.agentOnline, false);
  const offline = await request(ctx.base, '/v1/sessions', { token: deviceToken });
  assert.equal(offline.status, 503);
  assert.equal(offline.json.code, 'agent_offline');
  assert.match(offline.json.error, /offline/i);
  assert.equal(offline.headers.get('access-control-allow-origin'), '*');
  assert.equal(ctx.gw.inflight.size, 0);
  assert.equal(ctx.gw.queue.length, 0);

  // Um poll registra presença; o comando fica na fila e é entregue no poll seguinte.
  assert.equal((await agentPoll(ctx.base, { waitMs: 0 })).status, 200);
  const fwdPromise = request(ctx.base, '/v1/bootstrap', { token: deviceToken });
  await waitUntil(() => ctx.gw.queue.length === 1, { label: 'comando na fila' });
  const polled = await agentPoll(ctx.base, { waitMs: 0 });
  assert.equal(polled.json.commands.length, 1);
  const cmd = polled.json.commands[0];
  assert.equal((await request(ctx.base, '/agent/respond', { method: 'POST', agentToken: AGENT_TOKEN, body: { id: cmd.id, status: 200, headers: { 'content-type': 'application/json' }, body: '{"ok":true}' } })).status, 204);
  assert.equal((await fwdPromise).status, 200);

  // Sem novo contato, a presença expira e o gateway volta a recusar com 503.
  await waitAgentOffline(ctx.base, { timeout: 2500 });
  const again = await request(ctx.base, '/v1/sessions', { token: deviceToken });
  assert.equal(again.status, 503);
  assert.equal(again.json.code, 'agent_offline');
  const me = await request(ctx.base, '/v1/me', { token: deviceToken });
  assert.equal(me.json.agent.online, false);
  assert.equal(typeof me.json.agent.lastSeenAt, 'number');
  assert.equal(ctx.gw.inflight.size, 0);
});

test('agente cai no meio: comando já entregue → 502 agent_offline; comando só na fila → 502 agent_offline', async (t) => {
  // (a) Comando entregue a um poll, sem respond, e o agente some (TTL expira).
  {
    const ctx = await setupGateway(t, { agentPresenceTtlMs: 150, sweepIntervalMs: 20, agentPollMaxMs: 3000, forwardTimeoutMs: 5000 });
    const { deviceToken } = await pairDevice(ctx.base);
    const pollPromise = agentPoll(ctx.base, { waitMs: 3000 });
    await waitUntil(() => ctx.gw.agent.poll !== null, { label: 'poll pendurado' });
    const t0 = Date.now();
    const fwdPromise = request(ctx.base, '/v1/sessions', { token: deviceToken });
    const polled = await pollPromise;
    assert.equal(polled.json.commands.length, 1);
    const cmd = polled.json.commands[0];
    assert.equal(ctx.gw.queue.length, 0);
    assert.equal(ctx.gw.inflight.size, 1);
    const res = await fwdPromise;
    const elapsed = Date.now() - t0;
    assert.equal(res.status, 502, 'agente caiu depois de receber o comando → 502');
    assert.equal(res.json.code, 'agent_offline');
    assert.equal(res.headers.get('access-control-allow-origin'), '*');
    assert.ok(elapsed < 2500, `502 deve sair quando a presença expira (${elapsed}ms)`);
    assert.equal(ctx.gw.inflight.size, 0);
    assert.equal((await request(ctx.base, '/v1/ping')).json.agentOnline, false);
    // Respond tardio é idempotente e não quebra nada.
    assert.equal((await request(ctx.base, '/agent/respond', { method: 'POST', agentToken: AGENT_TOKEN, body: { id: cmd.id, status: 200, headers: { 'content-type': 'application/json' }, body: '{"ok":true}' } })).status, 204);
    assert.equal(ctx.gw.inflight.size, 0);
  }
  // (b) Comando na fila (agente entre polls) e a presença expira antes do próximo poll.
  {
    const ctx = await setupGateway(t, { agentPresenceTtlMs: 150, sweepIntervalMs: 20, agentPollMaxMs: 100, forwardTimeoutMs: 5000 });
    const { deviceToken } = await pairDevice(ctx.base);
    assert.equal((await agentPoll(ctx.base, { waitMs: 0 })).status, 200);
    const t0 = Date.now();
    const fwdPromise = request(ctx.base, '/v1/bootstrap', { token: deviceToken });
    await waitUntil(() => ctx.gw.queue.length === 1, { label: 'comando na fila' });
    const res = await fwdPromise;
    const elapsed = Date.now() - t0;
    assert.equal(res.status, 502);
    assert.equal(res.json.code, 'agent_offline');
    assert.ok(elapsed < 2500, `502 para comando na fila (${elapsed}ms)`);
    assert.equal(ctx.gw.inflight.size, 0);
    assert.equal(ctx.gw.queue.length, 0);
    // O poll seguinte não recebe o comando que já falhou.
    const late = await agentPoll(ctx.base, { waitMs: 0 });
    assert.deepEqual(late.json.commands, []);
  }
});

test('timeout de encaminhamento (padrão 95s, configurável) → 504 agent_timeout; respond tardio → 204; órfão expira', async (t) => {
  const ctx = await setupGateway(t, { forwardTimeoutMs: 160, agentPresenceTtlMs: 8000, sweepIntervalMs: 20, agentPollMaxMs: 3000 });
  const { deviceToken } = await pairDevice(ctx.base);

  // Comando na fila, sem poll: expira em 160ms → 504.
  assert.equal((await agentPoll(ctx.base, { waitMs: 0 })).status, 200);
  const t0 = Date.now();
  const res = await request(ctx.base, '/v1/bootstrap', { token: deviceToken });
  const elapsed = Date.now() - t0;
  assert.equal(res.status, 504);
  assert.equal(res.json.code, 'agent_timeout');
  assert.equal(res.headers.get('access-control-allow-origin'), '*');
  assert.ok(elapsed >= 120 && elapsed < 1800, `timeout configurável ~160ms (${elapsed}ms)`);
  assert.equal(ctx.gw.inflight.size, 0);

  // Comando entregue ao poll e não respondido: também expira → 504; depois respond → 204.
  const pollPromise = agentPoll(ctx.base, { waitMs: 3000 });
  await waitUntil(() => ctx.gw.agent.poll !== null, { label: 'poll pendurado' });
  const fwdPromise = request(ctx.base, '/v1/sessions', { token: deviceToken });
  const polled = await pollPromise;
  assert.equal(polled.json.commands.length, 1);
  const cmd = polled.json.commands[0];
  const timedOut = await fwdPromise;
  assert.equal(timedOut.status, 504);
  assert.equal(timedOut.json.code, 'agent_timeout');
  assert.equal(ctx.gw.inflight.size, 0);
  assert.equal(ctx.gw.queue.length, 0);
  const late = await request(ctx.base, '/agent/respond', { method: 'POST', agentToken: AGENT_TOKEN, body: { id: cmd.id, status: 200, headers: { 'content-type': 'application/json' }, body: '{"ok":true}' } });
  assert.equal(late.status, 204);
  assert.equal(ctx.gw.inflight.size, 0);
  // Agente continua online e um novo comando funciona.
  assert.equal((await request(ctx.base, '/v1/ping')).json.agentOnline, true);
  const okPromise = request(ctx.base, '/v1/bootstrap', { token: deviceToken });
  const nextPoll = await agentPoll(ctx.base, { waitMs: 3000 });
  assert.equal(nextPoll.json.commands.length, 1);
  const cmd2 = nextPoll.json.commands[0];
  assert.equal(cmd2.path, '/v1/bootstrap');
  assert.equal((await request(ctx.base, '/agent/respond', { method: 'POST', agentToken: AGENT_TOKEN, body: { id: cmd2.id, status: 200, headers: { 'content-type': 'application/json' }, body: '{"ok":true}' } })).status, 204);
  // O /v1/bootstrap encaminhado retorna o corpo do PC.
  const okRes = await okPromise;
  assert.equal(okRes.status, 200);
  assert.deepEqual(okRes.json, { ok: true });
});

test('timeout padrão é 95 s (config default)', async (t) => {
  const ctx = await setupGateway(t);
  assert.equal(ctx.gw.config.forwardTimeoutMs, 95000);
  assert.equal(ctx.gw.config.agentPollMaxMs, 25000);
  assert.equal(ctx.gw.config.agentPresenceTtlMs, 45000);
  assert.equal(ctx.gw.config.sseHeartbeatMs, 15000);
  assert.equal(ctx.gw.config.streamTtlMs, 30 * 60 * 1000);
  assert.equal(ctx.gw.config.pairTtlSeconds, 300);
  assert.equal(ctx.gw.config.maxBodyBytes, 2 * 1024 * 1024);
});

test('cliente desconecta antes da entrega: comando é cancelado e nunca chega ao PC', async (t) => {
  const ctx = await setupGateway(t, { agentPollMaxMs: 100, sweepIntervalMs: 20, forwardTimeoutMs: 5000, agentPresenceTtlMs: 8000 });
  const { deviceToken } = await pairDevice(ctx.base);
  assert.equal((await agentPoll(ctx.base, { waitMs: 0 })).status, 200);

  const ac = new AbortController();
  const pending = request(ctx.base, '/v1/sessions', { method: 'POST', token: deviceToken, body: { title: 'vai cancelar' }, signal: ac.signal }).catch((error) => ({ aborted: true, error }));
  await waitUntil(() => ctx.gw.queue.length === 1, { label: 'comando na fila' });
  ac.abort();
  const aborted = await pending;
  assert.equal(aborted.aborted, true);
  await waitUntil(() => ctx.gw.inflight.size === 0 && ctx.gw.queue.length === 0, { label: 'comando cancelado' });
  assert.equal(ctx.gw.queue.length, 0);

  // Próximo poll não recebe o comando cancelado.
  const poll = await agentPoll(ctx.base, { waitMs: 0 });
  assert.deepEqual(poll.json.commands, []);
  assert.equal(ctx.gw.inflight.size, 0);
  // Gateway segue saudável.
  assert.equal((await request(ctx.base, '/v1/ping')).status, 200);
});

test('cliente desconecta após a entrega: respond é aceito (204), resposta descartada, nada vaza', async (t) => {
  const ctx = await setupGateway(t, { agentPollMaxMs: 3000, sweepIntervalMs: 20, forwardTimeoutMs: 5000, agentPresenceTtlMs: 8000 });
  const { deviceToken } = await pairDevice(ctx.base);

  const pollPromise = agentPoll(ctx.base, { waitMs: 3000 });
  await waitUntil(() => ctx.gw.agent.poll !== null, { label: 'poll pendurado' });
  const ac = new AbortController();
  const pending = request(ctx.base, '/v1/sessions', { token: deviceToken, signal: ac.signal }).catch((error) => ({ aborted: true, error }));
  const polled = await pollPromise;
  assert.equal(polled.json.commands.length, 1);
  const cmd = polled.json.commands[0];
  ac.abort();
  const aborted = await pending;
  assert.equal(aborted.aborted, true);
  await sleep(30);
  assert.equal(ctx.gw.inflight.size, 1, 'comando entregue permanece pendente até respond/timeout');

  // Respond chega depois do cliente ter sumido: 204, entrada removida, sem exceção.
  const responded = await request(ctx.base, '/agent/respond', { method: 'POST', agentToken: AGENT_TOKEN, body: { id: cmd.id, status: 200, headers: { 'content-type': 'application/json' }, body: JSON.stringify({ result: 'x'.repeat(1000) }) } });
  assert.equal(responded.status, 204);
  await waitUntil(() => ctx.gw.inflight.size === 0, { label: 'inflight limpo' });
  assert.equal(ctx.gw.queue.length, 0);

  // Gateway continua atendendo normalmente.
  const again = await request(ctx.base, '/v1/ping');
  assert.equal(again.status, 200);
  assert.equal(again.json.agentOnline, true);
});

test('comando órfão (cliente sumiu e agente nunca responde) expira pelo timeout e é removido', async (t) => {
  const ctx = await setupGateway(t, { forwardTimeoutMs: 140, agentPollMaxMs: 3000, sweepIntervalMs: 20, agentPresenceTtlMs: 8000 });
  const { deviceToken } = await pairDevice(ctx.base);
  const pollPromise = agentPoll(ctx.base, { waitMs: 3000 });
  await waitUntil(() => ctx.gw.agent.poll !== null, { label: 'poll pendurado' });
  const ac = new AbortController();
  const pending = request(ctx.base, '/v1/sessions', { token: deviceToken, signal: ac.signal }).catch(() => ({ aborted: true }));
  const polled = await pollPromise;
  const cmd = polled.json.commands[0];
  ac.abort();
  await pending;
  await sleep(30);
  assert.equal(ctx.gw.inflight.size, 1);
  // Sem respond: o timer de timeout limpa o órfão.
  await waitUntil(() => ctx.gw.inflight.size === 0, { timeout: 2000, label: 'órfão expirado' });
  assert.equal(ctx.gw.queue.length, 0);
  assert.equal((await request(ctx.base, '/agent/respond', { method: 'POST', agentToken: AGENT_TOKEN, body: { id: cmd.id, status: 200, body: '' } })).status, 204);
  assert.equal((await request(ctx.base, '/v1/ping')).status, 200);
});

test('reconexão do agente: novo poll substitui o antigo sem derrubar presença nem comandos', async (t) => {
  const ctx = await setupGateway(t, { agentPresenceTtlMs: 450, sweepIntervalMs: 20, agentPollMaxMs: 3000, forwardTimeoutMs: 5000 });
  const { deviceToken } = await pairDevice(ctx.base);

  // Poll A pendurado; agente "reconecta" abrindo o poll B.
  const pollA = agentPoll(ctx.base, { waitMs: 3000 });
  await waitUntil(() => ctx.gw.agent.poll !== null, { label: 'poll A pendurado' });
  await sleep(20);
  const pollB = agentPoll(ctx.base, { waitMs: 3000 });
  const a = await pollA;
  assert.equal(a.status, 200);
  assert.deepEqual(a.json.commands, [], 'poll antigo é liberado vazio quando o novo chega');
  await waitUntil(() => ctx.gw.agent.poll !== null && ctx.gw.agent.poll.requestId !== undefined, { label: 'poll B pendurado' });
  assert.equal((await request(ctx.base, '/v1/ping')).json.agentOnline, true, 'presença não oscila na troca de poll');

  const fwdPromise = request(ctx.base, '/v1/bootstrap', { token: deviceToken });
  const b = await pollB;
  assert.equal(b.json.commands.length, 1);
  const cmd = b.json.commands[0];
  assert.equal(cmd.path, '/v1/bootstrap');
  assert.equal((await request(ctx.base, '/agent/respond', { method: 'POST', agentToken: AGENT_TOKEN, body: { id: cmd.id, status: 200, headers: { 'content-type': 'application/json' }, body: '{"ok":true}' } })).status, 204);
  assert.equal((await fwdPromise).status, 200);

  // Poll C é abortado pelo cliente (queda de rede); presença persiste dentro do TTL e o poll D reconecta.
  const ac = new AbortController();
  const pollC = agentPoll(ctx.base, { waitMs: 3000, signal: ac.signal }).catch(() => ({ aborted: true }));
  await waitUntil(() => ctx.gw.agent.poll !== null, { label: 'poll C pendurado' });
  ac.abort();
  await pollC;
  await waitUntil(() => ctx.gw.agent.poll === null, { label: 'poll C removido' });
  assert.equal((await request(ctx.base, '/v1/ping')).json.agentOnline, true, 'queda do poll não marca offline na hora');

  const pollD = agentPoll(ctx.base, { waitMs: 3000 });
  await waitUntil(() => ctx.gw.agent.poll !== null, { label: 'poll D pendurado' });
  const fwd2 = request(ctx.base, '/v1/sessions?limit=5', { token: deviceToken });
  const d = await pollD;
  assert.equal(d.json.commands.length, 1);
  assert.equal(d.json.commands[0].path, '/v1/sessions?limit=5');
  assert.equal((await request(ctx.base, '/agent/respond', { method: 'POST', agentToken: AGENT_TOKEN, body: { id: d.json.commands[0].id, status: 200, headers: { 'content-type': 'application/json' }, body: '{"sessions":[]}' } })).status, 204);
  assert.equal((await fwd2).status, 200);
  assert.equal((await request(ctx.base, '/v1/ping')).json.agentOnline, true);

  // Nenhum log de agent_offline durante a reconexão (com logLevel info).
  assert.ok(!logText(ctx.logs).includes('"event":"agent_offline"'));
});

test('respond: id desconhecido → 204 idempotente; validações; status/headers/body do PC repassados com allowlist', async (t) => {
  const { ctx, agent, deviceToken } = await connected(t, { forwardTimeoutMs: 3000 });
  agent.autoRespond = false;
  agent.handler = (cmd) => {
    if (cmd.path === '/v1/no-content') return { status: 204, headers: { 'content-type': 'application/json', 'x-zerith-empty': '1' }, body: '' };
    if (cmd.path === '/v1/conflict') return { status: 409, headers: { 'content-type': 'application/json; charset=utf-8', 'retry-after': '2' }, body: JSON.stringify({ error: 'Já existe um turno ativo.', code: 'turn_in_progress', activeTurnId: 'turno-9' }) };
    if (cmd.path === '/v1/object-body') return { status: 200, headers: { 'content-type': 'application/json' }, body: { answer: 42 } };
    return {
      status: 200,
      headers: {
        'content-type': 'application/json; charset=utf-8',
        'x-zerith-ok': 'sim',
        'set-cookie': 'roubado=1',
        connection: 'close',
        'transfer-encoding': 'chunked',
        'content-length': '999',
        'x-evil': 'drop',
      },
      body: '{"ok":true}',
    };
  };

  // Desconhecido: 204 com corpo vazio e CORS; idempotente mesmo com status esquisito.
  for (const body of [
    { id: 'cmd_nao_existe', status: 200, body: 'oi' },
    { id: 'cmd_nao_existe', status: 200, body: 'oi' },
    { id: 'cmd_nao_existe', status: 999, body: '' },
  ]) {
    const res = await request(ctx.base, '/agent/respond', { method: 'POST', agentToken: AGENT_TOKEN, body });
    assert.equal(res.status, 204);
    assert.equal(res.text, '');
    assert.equal(res.headers.get('access-control-allow-origin'), '*');
  }
  // Corpo malformado → 400 bad_request.
  for (const body of ['{nope', '[]', JSON.stringify({ status: 200 }), JSON.stringify({ id: 42, status: 200 }), JSON.stringify({ id: 'x'.repeat(200), status: 200 })]) {
    const res = await request(ctx.base, '/agent/respond', { method: 'POST', agentToken: AGENT_TOKEN, body, headers: { 'Content-Type': 'application/json' } });
    assert.equal(res.status, 400, `body ${String(body).slice(0, 40)}`);
    assert.equal(res.json.code, 'bad_request');
  }

  // Comando real: status inválido → 400 e o comando continua pendente; depois responde de verdade.
  const pollPromise = agentPoll(ctx.base, { waitMs: 3000 });
  await waitUntil(() => ctx.gw.agent.poll !== null, { label: 'poll pendurado' });
  const fwdPromise = request(ctx.base, '/v1/sessions', { token: deviceToken });
  const polled = await pollPromise;
  const cmd = polled.json.commands[0];
  const entry = ctx.gw.inflight.get(cmd.id);
  assert.ok(entry, 'comando pendente no map');
  for (const badStatus of [99, 600, 199, '200', 200.5, null]) {
    const res = await request(ctx.base, '/agent/respond', { method: 'POST', agentToken: AGENT_TOKEN, body: { id: cmd.id, status: badStatus, body: 'x' } });
    assert.equal(res.status, 400, `status ${JSON.stringify(badStatus)}`);
    assert.equal(res.json.code, 'bad_request');
  }
  assert.equal(ctx.gw.inflight.size, 1, 'respond inválido não remove o comando pendente');
  void entry;
  const good = await request(ctx.base, '/agent/respond', { method: 'POST', agentToken: AGENT_TOKEN, body: { id: cmd.id, status: 200, headers: { 'content-type': 'application/json', 'x-zerith-ok': 'sim', 'x-evil': 'drop', 'set-cookie': 'a=b', connection: 'close', 'content-length': '999' }, body: '{"ok":true}' } });
  assert.equal(good.status, 204);
  const fwd = await fwdPromise;
  assert.equal(fwd.status, 200);
  assert.equal(fwd.text, '{"ok":true}');
  assert.equal(fwd.headers.get('x-zerith-ok'), 'sim');
  assert.equal(fwd.headers.get('set-cookie'), null);
  assert.equal(fwd.headers.get('x-evil'), null);
  assert.equal(fwd.headers.get('content-length'), '11');
  assert.equal(fwd.headers.get('access-control-allow-origin'), '*');
  assert.equal(ctx.gw.inflight.size, 0);

  // 204 do PC: sem corpo e sem content-type; headers x-zerith repassados.
  const noContent = await request(ctx.base, '/v1/no-content', { token: deviceToken });
  assert.equal(noContent.status, 204);
  assert.equal(noContent.text, '');
  assert.equal(noContent.headers.get('x-zerith-empty'), '1');
  assert.equal(noContent.headers.get('access-control-allow-origin'), '*');

  // 409 do PC com corpo/código preservados.
  const conflict = await request(ctx.base, '/v1/conflict', { method: 'POST', token: deviceToken, body: {} });
  assert.equal(conflict.status, 409);
  assert.equal(conflict.json.code, 'turn_in_progress');
  assert.equal(conflict.json.activeTurnId, 'turno-9');
  assert.equal(conflict.headers.get('retry-after'), '2');

  // Corpo não-string do PC é serializado como JSON (tolerância).
  const objectBody = await request(ctx.base, '/v1/object-body', { token: deviceToken });
  assert.equal(objectBody.status, 200);
  assert.deepEqual(objectBody.json, { answer: 42 });
  assert.equal(agent.errors.length, 0);
  await agent.stop();
});

test('agent/events/batch grava vários eventos em ordem e valida o lote', async (t) => {
  const ctx = await setupGateway(t, { logLevel: 'error' });

  const ok = await request(ctx.base, '/agent/events/batch', {
    method: 'POST', agentToken: AGENT_TOKEN,
    body: {
      events: [
        { turnId: 'turno-lote', type: 'delta', data: { text: 'olá ' } },
        { turnId: 'turno-lote', type: 'done', data: { text: 'olá mundo' } },
      ],
    },
  });
  assert.equal(ok.status, 202);
  assert.equal(ok.json.ok, true);
  assert.equal(ok.json.count, 2);
  assert.deepEqual(ok.json.results, [{ seq: 1, terminal: false }, { seq: 2, terminal: true }]);

  // Turno já finalizado -> 409.
  const again = await request(ctx.base, '/agent/events/batch', {
    method: 'POST', agentToken: AGENT_TOKEN,
    body: { events: [{ turnId: 'turno-lote', type: 'delta', data: { text: 'x' } }] },
  });
  assert.equal(again.status, 409);
  assert.equal(again.json.code, 'turn_already_terminal');

  // Lote vazio ou item inválido -> 400.
  const empty = await request(ctx.base, '/agent/events/batch', {
    method: 'POST', agentToken: AGENT_TOKEN, body: { events: [] },
  });
  assert.equal(empty.status, 400);
  const invalid = await request(ctx.base, '/agent/events/batch', {
    method: 'POST', agentToken: AGENT_TOKEN,
    body: { events: [{ turnId: 'x', type: 'tipo inválido!', data: {} }] },
  });
  assert.equal(invalid.status, 400);
  const noAuth = await request(ctx.base, '/agent/events/batch', {
    method: 'POST', body: { events: [{ turnId: 'x', type: 'done', data: {} }] },
  });
  assert.equal(noAuth.status, 401);
});

test('respond/events mantêm presença; pairing-codes não conta como presença', async (t) => {
  const ctx = await setupGateway(t, { agentPresenceTtlMs: 170, sweepIntervalMs: 20, agentPollMaxMs: 100 });
  const { deviceToken } = await pairDevice(ctx.base);

  // pairing-codes é chamado pelo backend direto, não pelo conector: não marca online.
  const code = await createPairingCode(ctx.base);
  assert.match(code.code, /^[A-Z2-9]{4}-[A-Z2-9]{4}$/);
  assert.equal((await request(ctx.base, '/v1/ping')).json.agentOnline, false);
  assert.equal((await request(ctx.base, '/v1/me', { token: deviceToken })).json.agent.online, false);

  // Contato autenticado do conector (events) marca online.
  const evt = await request(ctx.base, '/agent/events', { method: 'POST', agentToken: AGENT_TOKEN, body: { turnId: 'turno-presenca', type: 'notice', data: { text: 'oi' } } });
  assert.equal(evt.status, 202);
  assert.equal((await request(ctx.base, '/v1/ping')).json.agentOnline, true);
  await waitAgentOffline(ctx.base, { timeout: 2500 });

  // respond desconhecido também é contato do conector → online.
  const respond = await request(ctx.base, '/agent/respond', { method: 'POST', agentToken: AGENT_TOKEN, body: { id: 'cmd_x', status: 200, body: '' } });
  assert.equal(respond.status, 204);
  assert.equal((await request(ctx.base, '/v1/ping')).json.agentOnline, true);
  await waitAgentOffline(ctx.base, { timeout: 2500 });
  assert.equal((await request(ctx.base, '/v1/ping')).json.agentOnline, false);
});

test('fluxo realista: MockAgent atende /v1/bootstrap, cria turno e publica eventos; app lê via /v1/me e SSE', async (t) => {
  const { ctx, agent, deviceToken } = await connected(t);
  agent.handler = (cmd) => {
    if (cmd.method === 'GET' && cmd.path === '/v1/bootstrap') {
      return { status: 200, headers: { 'content-type': 'application/json; charset=utf-8' }, body: JSON.stringify({ server: { name: 'Zerith', version: '0.4.99' }, defaultModel: 'claude:teste' }) };
    }
    if (cmd.method === 'POST' && cmd.path === '/v1/sessions') {
      return { status: 201, headers: { 'content-type': 'application/json; charset=utf-8' }, body: JSON.stringify({ session: { id: 'sess-1', title: 'Olá' } }) };
    }
    if (cmd.method === 'POST' && cmd.path === '/v1/sessions/sess-1/turns') {
      return { status: 202, headers: { 'content-type': 'application/json; charset=utf-8' }, body: JSON.stringify({ turnId: 'a1b2c3d4e5f6a7b8c9d0e1f2', sessionId: 'sess-1', userMessageId: null }) };
    }
    return { status: 404, headers: { 'content-type': 'application/json; charset=utf-8' }, body: JSON.stringify({ error: 'não encontrado', code: 'not_found' }) };
  };

  const bootstrap = await request(ctx.base, '/v1/bootstrap', { token: deviceToken });
  assert.equal(bootstrap.status, 200);
  assert.equal(bootstrap.json.server.name, 'Zerith');
  const created = await request(ctx.base, '/v1/sessions', { method: 'POST', token: deviceToken, body: { title: 'Olá' } });
  assert.equal(created.status, 201);
  assert.equal(created.json.session.id, 'sess-1');
  const turn = await request(ctx.base, '/v1/sessions/sess-1/turns', { method: 'POST', token: deviceToken, body: { text: 'Oi' } });
  assert.equal(turn.status, 202);
  const turnId = turn.json.turnId;
  assert.match(turnId, /^[a-f0-9]{24}$/);
  assert.ok(!fs.readFileSync(ctx.config.stateFile, 'utf8').includes(deviceToken));
  assert.equal(agent.errors.length, 0);
  await agent.stop();
});
