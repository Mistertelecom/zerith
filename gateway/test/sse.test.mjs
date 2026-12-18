import test from 'node:test';
import assert from 'node:assert/strict';

import {
  setupGateway, request, pairDevice, openSse, MockAgent, AGENT_TOKEN, sleep, waitUntil,
} from './helpers.mjs';

async function base(t, overrides = {}) {
  const ctx = await setupGateway(t, overrides, { logLevel: overrides.logLevel ?? 'error' });
  const first = await pairDevice(ctx.base, { deviceName: 'iPhone 1' });
  const second = await pairDevice(ctx.base, { deviceName: 'iPhone 2' });
  return { ctx, token: first.deviceToken, token2: second.deviceToken };
}

async function sendEvent(ctx, turnId, type, data, { expect = 202 } = {}) {
  const res = await request(ctx.base, '/agent/events', { method: 'POST', agentToken: AGENT_TOKEN, body: { turnId, type, data } });
  assert.equal(res.status, expect, `event ${type} → ${res.status} ${res.text}`);
  return res;
}

const SSE_PATH = (turnId, after) => `/v1/turns/${encodeURIComponent(turnId)}/events${after === undefined ? '' : `?after=${after}`}`;

test('SSE replay completo: formato id/event/data, ordem, headers exigidos e after explícito', async (t) => {
  const { ctx, token } = await base(t);
  const turnId = 'a1b2c3d4e5f6a7b8c9d0e1f2';
  const sent = [
    ['delta', { text: 'Olá' }],
    ['reasoning', { text: 'pensando…' }],
    ['step', { n: 1 }],
    ['tool_call', { id: 'call_1', name: 'read_file', args: '{"path":"a.txt"}' }],
    ['delta', { text: ' mundo 😀' }],
  ];
  for (let i = 0; i < sent.length; i += 1) {
    const res = await sendEvent(ctx, turnId, sent[i][0], sent[i][1]);
    assert.equal(res.headers.get('access-control-allow-origin'), '*');
    assert.deepEqual(res.json, { ok: true, seq: i + 1 }, 'seq começa em 1 e é crescente por stream');
  }

  const sse = await openSse(ctx.base, SSE_PATH(turnId), { token });
  assert.equal(sse.status, 200);
  assert.equal(sse.headers.get('content-type'), 'text/event-stream; charset=utf-8');
  assert.equal(sse.headers.get('cache-control'), 'no-cache');
  assert.equal(sse.headers.get('connection'), 'keep-alive');
  assert.equal(sse.headers.get('x-accel-buffering'), 'no');
  assert.equal(sse.headers.get('access-control-allow-origin'), '*');
  await sse.waitForEvents(5, { timeout: 3000 });
  assert.deepEqual(sse.events.map((e) => e.id), ['1', '2', '3', '4', '5']);
  assert.deepEqual(sse.events.map((e) => e.seq), [1, 2, 3, 4, 5]);
  for (let i = 0; i < sent.length; i += 1) {
    assert.equal(sse.events[i].event, sent[i][0], 'event: <type>');
    assert.deepEqual(sse.events[i].data, sent[i][1], 'data é o JSON de data');
    assert.equal(sse.events[i].dataText, JSON.stringify(sent[i][1]));
  }
  await sse.close();

  // after=2 → somente seq 3,4,5.
  const from2 = await openSse(ctx.base, SSE_PATH(turnId, 2), { token });
  await from2.waitForEvents(3);
  assert.deepEqual(from2.events.map((e) => e.id), ['3', '4', '5']);
  assert.deepEqual(from2.events.map((e) => e.seq), [3, 4, 5]);
  await from2.close();

  // after=5 (== último seq) → espera novos; o próximo evento chega.
  const fromLast = await openSse(ctx.base, SSE_PATH(turnId, 5), { token });
  await sleep(70);
  assert.equal(fromLast.events.length, 0, 'after == lastSeq não reenvia nada');
  assert.equal(fromLast.closed, false);
  await sendEvent(ctx, turnId, 'delta', { text: '!' });
  const evt6 = await fromLast.waitForEvent((e) => e.id === '6');
  assert.deepEqual(evt6.data, { text: '!' });
  assert.deepEqual(fromLast.events.map((e) => e.seq), [6]);
  await fromLast.close();

  // after=0 explícito → replay completo.
  const from0 = await openSse(ctx.base, SSE_PATH(turnId, 0), { token });
  await from0.waitForEvents(6);
  assert.deepEqual(from0.events.map((e) => e.seq), [1, 2, 3, 4, 5, 6]);
  await from0.close();

  await waitUntil(() => ctx.gw.streams.get(turnId).listeners.size === 0, { label: 'listeners limpos' });
});

test('Last-Event-ID: replay a partir do header; header tem precedência sobre ?after; valores inválidos', async (t) => {
  const { ctx, token } = await base(t);
  const turnId = 'turno-last-event-id';
  for (let n = 1; n <= 4; n += 1) await sendEvent(ctx, turnId, 'delta', { text: `p${n}` });

  // Só header.
  const onlyHeader = await openSse(ctx.base, SSE_PATH(turnId), { token, headers: { 'Last-Event-ID': '2' } });
  await onlyHeader.waitForEvents(2);
  assert.deepEqual(onlyHeader.events.map((e) => e.seq), [3, 4]);
  await onlyHeader.close();

  // Header (3) vence ?after=0 → não reenvia 1..3, só o 4.
  const precedence = await openSse(ctx.base, SSE_PATH(turnId, 0), { token, headers: { 'Last-Event-ID': '3' } });
  await precedence.waitForEvents(1);
  await sleep(50);
  assert.deepEqual(precedence.events.map((e) => e.seq), [4]);
  await precedence.close();

  // Só query.
  const onlyQuery = await openSse(ctx.base, SSE_PATH(turnId, 1), { token });
  await onlyQuery.waitForEvents(3);
  assert.deepEqual(onlyQuery.events.map((e) => e.seq), [2, 3, 4]);
  await onlyQuery.close();

  // Header inválido → ignora e usa ?after=1.
  const invalidHeader = await openSse(ctx.base, SSE_PATH(turnId, 1), { token, headers: { 'Last-Event-ID': 'abc' } });
  await invalidHeader.waitForEvents(3);
  assert.deepEqual(invalidHeader.events.map((e) => e.seq), [2, 3, 4]);
  await invalidHeader.close();

  // ?after= vazio = 0 (replay completo).
  const emptyAfter = await openSse(ctx.base, `/v1/turns/${turnId}/events?after=`, { token });
  await emptyAfter.waitForEvents(4);
  assert.deepEqual(emptyAfter.events.map((e) => e.seq), [1, 2, 3, 4]);
  await emptyAfter.close();

  // Header com espaços é tolerado.
  const spaced = await openSse(ctx.base, SSE_PATH(turnId), { token, headers: { 'Last-Event-ID': '  3  ' } });
  await spaced.waitForEvents(1);
  assert.deepEqual(spaced.events.map((e) => e.seq), [4]);
  await spaced.close();
});

test('after inválido → 400 bad_request JSON; stream inexistente → 404 stream_not_found JSON', async (t) => {
  const { ctx, token } = await base(t);
  await sendEvent(ctx, 'turno-x', 'delta', { text: 'x' });

  for (const bad of ['abc', '-1', '1.5', '1e2', '0x1', 'NaN', 'Infinity', '99999999999999999999', '1%20']) {
    const res = await openSse(ctx.base, `/v1/turns/turno-x/events?after=${bad}`, { token });
    assert.equal(res.status, 400, `after=${bad}`);
    assert.match(res.headers.get('content-type'), /^application\/json/);
    assert.equal(res.json.code, 'bad_request');
    assert.equal(res.headers.get('access-control-allow-origin'), '*');
  }

  const unknown = await openSse(ctx.base, SSE_PATH('turno-que-nao-existe'), { token });
  assert.equal(unknown.status, 404);
  assert.match(unknown.headers.get('content-type'), /^application\/json/);
  assert.equal(unknown.json.code, 'stream_not_found');
  assert.equal(unknown.headers.get('access-control-allow-origin'), '*');
  assert.equal(unknown.events.length, 0);

  const badTurn = await openSse(ctx.base, '/v1/turns/a%2Fb/events', { token });
  assert.equal(badTurn.status, 404);
  assert.equal(badTurn.json.code, 'stream_not_found');

  // after é validado antes de consultar o stream.
  const invalidUnknown = await openSse(ctx.base, '/v1/turns/inexistente/events?after=-5', { token });
  assert.equal(invalidUnknown.status, 400);
});

test('after maior que o último seq espera novos eventos (e não entrega os que ficaram para trás)', async (t) => {
  const { ctx, token } = await base(t);
  const turnId = 'turno-after-futuro';
  await sendEvent(ctx, turnId, 'delta', { text: 'a' });
  await sendEvent(ctx, turnId, 'delta', { text: 'b' });

  const sse = await openSse(ctx.base, SSE_PATH(turnId, 5), { token });
  assert.equal(sse.status, 200);
  await sleep(70);
  assert.equal(sse.events.length, 0);
  // Novos eventos 3,4,5 ainda são <= after → não entregues (o cliente disse já ter até o 5).
  await sendEvent(ctx, turnId, 'delta', { text: 'c' });
  await sendEvent(ctx, turnId, 'delta', { text: 'd' });
  await sendEvent(ctx, turnId, 'delta', { text: 'e' });
  await sleep(80);
  assert.equal(ctx.gw.streams.get(turnId).lastSeq, 5);
  assert.deepEqual(sse.events, [], 'eventos com seq <= after são ignorados');
  // seq 6 > after → entregue.
  const six = await sendEvent(ctx, turnId, 'delta', { text: 'f' });
  assert.equal(six.json.seq, 6);
  const evt = await sse.waitForEvent((e) => e.id === '6');
  assert.deepEqual(evt.data, { text: 'f' });
  // Terminal chega depois normalmente.
  const done = await sendEvent(ctx, turnId, 'done', { turnId, sessionId: 's', text: 'fim' });
  assert.equal(done.json.seq, 7);
  const doneEvt = await sse.waitForEvent((e) => e.event === 'done');
  assert.equal(doneEvt.id, '7');
  assert.deepEqual(sse.events.map((e) => e.seq), [6, 7]);
  await sse.close();
});

test('fan-out: dois iPhones e várias conexões recebem os mesmos eventos em ordem; turnos são isolados', async (t) => {
  const { ctx, token, token2 } = await base(t);
  const turnA = 'turno-A';
  const turnB = 'turno-B';
  await sendEvent(ctx, turnA, 'delta', { text: 'A1' });
  await sendEvent(ctx, turnA, 'delta', { text: 'A2' });
  await sendEvent(ctx, turnB, 'delta', { text: 'B1' });

  const a1 = await openSse(ctx.base, SSE_PATH(turnA), { token });
  const a2 = await openSse(ctx.base, SSE_PATH(turnA), { token: token2 });
  const b1 = await openSse(ctx.base, SSE_PATH(turnB), { token });
  await Promise.all([a1.waitForEvents(2), a2.waitForEvents(2), b1.waitForEvents(1)]);
  assert.equal(ctx.gw.streams.get(turnA).listeners.size, 2);
  assert.equal(ctx.gw.streams.get(turnB).listeners.size, 1);

  // Intercala eventos de A e B.
  await sendEvent(ctx, turnA, 'delta', { text: 'A3' });
  await sendEvent(ctx, turnB, 'delta', { text: 'B2' });
  await sendEvent(ctx, turnA, 'tool_call', { id: 'c1', name: 'x', args: '{}' });
  await sendEvent(ctx, turnA, 'done', { turnId: turnA, sessionId: 's', text: 'A fim' });
  await sendEvent(ctx, turnB, 'done', { turnId: turnB, sessionId: 's', text: 'B fim' });

  await Promise.all([a1.waitForEvents(5), a2.waitForEvents(5), b1.waitForEvents(3)]);
  for (const s of [a1, a2]) {
    assert.deepEqual(s.events.map((e) => e.seq), [1, 2, 3, 4, 5]);
    assert.deepEqual(s.events.map((e) => e.event), ['delta', 'delta', 'delta', 'tool_call', 'done']);
    assert.equal(s.events[0].data.text, 'A1');
    assert.equal(s.events[2].data.text, 'A3');
    assert.equal(s.events[4].data.text, 'A fim');
  }
  assert.deepEqual(b1.events.map((e) => e.seq), [1, 2, 3]);
  assert.deepEqual(b1.events.map((e) => e.event), ['delta', 'delta', 'done']);
  assert.deepEqual(b1.events.map((e) => e.data.text), ['B1', 'B2', 'B fim']);

  // Um cliente novo (outro iPhone) faz replay completo de A, mesmo com os dois conectados.
  const a3 = await openSse(ctx.base, SSE_PATH(turnA), { token: token2 });
  await a3.waitForEvents(5);
  assert.deepEqual(a3.events.map((e) => e.seq), [1, 2, 3, 4, 5]);
  assert.equal(ctx.gw.streams.get(turnA).listeners.size, 3);

  await Promise.all([a1.close(), a2.close(), a3.close(), b1.close()]);
  await waitUntil(() => ctx.gw.streams.get(turnA).listeners.size === 0 && ctx.gw.streams.get(turnB).listeners.size === 0, { label: 'listeners removidos' });
});

test('heartbeat ": ping" a cada sseHeartbeatMs sem poluir eventos nem ids', async (t) => {
  const { ctx, token } = await base(t, { sseHeartbeatMs: 40, streamTtlMs: 60000, streamGcIntervalMs: 50 });
  const turnId = 'turno-heartbeat';
  await sendEvent(ctx, turnId, 'delta', { text: 'oi' });

  const sse = await openSse(ctx.base, SSE_PATH(turnId), { token });
  await sse.waitForEvents(1);
  await sse.waitForComment('ping', { timeout: 1000 });
  // Vários heartbeats em sequência.
  await waitUntil(() => sse.comments.filter((c) => c === 'ping').length >= 3, { timeout: 1500, label: '3 heartbeats' });
  assert.ok(sse.comments.every((c) => c === 'ping'), 'heartbeat é exatamente ": ping"');
  assert.equal(sse.events.length, 1, 'heartbeat não vira evento');
  assert.equal(sse.events[0].id, '1');

  // Eventos continuam chegando depois dos heartbeats.
  await sendEvent(ctx, turnId, 'delta', { text: 'ainda vivo' });
  const evt = await sse.waitForEvent((e) => e.id === '2');
  assert.deepEqual(evt.data, { text: 'ainda vivo' });
  assert.equal(sse.closed, false);
  await sse.close();
});

test('terminal: done/failed/cancelled; evento após terminal → 409; replay retido; conexão segue aberta por padrão; GC após TTL', async (t) => {
  const { ctx, token } = await base(t, { sseHeartbeatMs: 30, streamTtlMs: 450, streamGcIntervalMs: 25 });

  // --- done, ao vivo ---
  const turnId = 'turno-terminal-done';
  await sendEvent(ctx, turnId, 'delta', { text: 'Olá' });
  const live = await openSse(ctx.base, SSE_PATH(turnId), { token });
  await live.waitForEvents(1);
  const done = await sendEvent(ctx, turnId, 'done', { turnId, sessionId: 's1', messageId: 7, text: 'Olá!', stopReason: 'end_turn' });
  assert.deepEqual(done.json, { ok: true, seq: 2 });
  const doneEvt = await live.waitForEvent((e) => e.event === 'done');
  assert.equal(doneEvt.id, '2');
  assert.deepEqual(doneEvt.data, { turnId, sessionId: 's1', messageId: 7, text: 'Olá!', stopReason: 'end_turn' });

  // Exatamente um terminal: qualquer evento depois → 409 turn_already_terminal, sem consumir seq.
  for (const [type, data] of [['delta', { text: 'tarde' }], ['done', { turnId }], ['failed', { turnId, message: 'x' }], ['cancelled', { turnId }]]) {
    const late = await sendEvent(ctx, turnId, type, data, { expect: 409 });
    assert.equal(late.json.code, 'turn_already_terminal');
    assert.equal(late.headers.get('access-control-allow-origin'), '*');
  }
  assert.equal(ctx.gw.streams.get(turnId).lastSeq, 2);
  assert.equal(ctx.gw.streams.get(turnId).events.length, 2);

  // Por padrão a conexão SSE permanece aberta após o terminal, com heartbeat.
  await live.waitForComment('ping', { timeout: 1000 });
  assert.equal(live.closed, false);
  assert.deepEqual(live.events.map((e) => e.seq), [1, 2]);
  await live.close();

  // Replay do stream terminal dentro do TTL.
  const from1 = await openSse(ctx.base, SSE_PATH(turnId, 1), { token });
  await from1.waitForEvents(1);
  assert.deepEqual(from1.events.map((e) => [e.id, e.event]), [['2', 'done']]);
  await from1.close();

  const fromEnd = await openSse(ctx.base, SSE_PATH(turnId, 2), { token });
  await fromEnd.waitForComment('ping', { timeout: 1000 });
  assert.equal(fromEnd.events.length, 0, 'after == último seq de stream terminal não reenvia nada');
  assert.equal(fromEnd.closed, false);
  await fromEnd.close();

  // Depois do TTL o stream terminal é coletado (GC): replay → 404.
  await waitUntil(() => ctx.gw.streams.get(turnId) === null, { timeout: 3000, label: 'GC do stream terminal' });
  const gone = await openSse(ctx.base, SSE_PATH(turnId), { token });
  assert.equal(gone.status, 404);
  assert.equal(gone.json.code, 'stream_not_found');
  // Tombstone lembra que o turno terminou: evento tardio continua 409 (não recria seq 1).
  const afterGc = await sendEvent(ctx, turnId, 'delta', { text: 'zumbi' }, { expect: 409 });
  assert.equal(afterGc.json.code, 'turn_already_terminal');

  // --- failed e cancelled (replay) ---
  for (const [tId, terminalType, terminalData] of [
    ['turno-failed', 'failed', { turnId: 'turno-failed', sessionId: 's2', message: 'Provedor indisponível' }],
    ['turno-cancelled', 'cancelled', { turnId: 'turno-cancelled', sessionId: 's3' }],
  ]) {
    await sendEvent(ctx, tId, 'delta', { text: 'parcial' });
    await sendEvent(ctx, tId, terminalType, terminalData);
    const replay = await openSse(ctx.base, SSE_PATH(tId), { token });
    await replay.waitForEvents(2);
    assert.deepEqual(replay.events.map((e) => e.event), ['delta', terminalType]);
    assert.deepEqual(replay.events[1].data, terminalData);
    await replay.close();
    const late = await sendEvent(ctx, tId, 'notice', { text: 'depois' }, { expect: 409 });
    assert.equal(late.json.code, 'turn_already_terminal');
  }
});

test('sseCloseOnTerminal=true: o gateway encerra o SSE (EOF) após entregar o terminal; replay terminal também encerra', async (t) => {
  const { ctx, token } = await base(t, { sseCloseOnTerminal: true, sseHeartbeatMs: 40, streamTtlMs: 60000 });
  const turnId = 'turno-close-on-terminal';
  await sendEvent(ctx, turnId, 'delta', { text: 'a' });

  const live = await openSse(ctx.base, SSE_PATH(turnId), { token });
  await live.waitForEvents(1);
  assert.equal(live.closed, false);
  await sendEvent(ctx, turnId, 'done', { turnId, sessionId: 's', text: 'a' });
  await live.waitForEvent((e) => e.event === 'done');
  const endState = await live.waitForEnd({ timeout: 1500 });
  assert.equal(endState.ended, true);
  assert.equal(live.events.length, 2);
  await live.close();

  // Replay de stream terminal: entrega tudo e encerra (EOF), sem heartbeat pendurado.
  const replay = await openSse(ctx.base, SSE_PATH(turnId), { token });
  await replay.waitForEvents(2);
  await replay.waitForEnd({ timeout: 1500 });
  assert.deepEqual(replay.events.map((e) => e.seq), [1, 2]);
  await replay.close();

  // Replay a partir do terminal: nada a entregar → encerra imediatamente.
  const fromTerminal = await openSse(ctx.base, SSE_PATH(turnId, 2), { token });
  await fromTerminal.waitForEnd({ timeout: 1500 });
  assert.equal(fromTerminal.events.length, 0);
  await fromTerminal.close();

  // Stream não-terminal continua aberto até o terminal.
  const turn2 = 'turno-close-on-terminal-2';
  await sendEvent(ctx, turn2, 'delta', { text: 'x' });
  const open = await openSse(ctx.base, SSE_PATH(turn2), { token });
  await open.waitForEvents(1);
  await sleep(80);
  assert.equal(open.closed, false, 'stream não-terminal não é encerrado');
  await sendEvent(ctx, turn2, 'cancelled', { turnId: turn2, sessionId: 's' });
  await open.waitForEvent((e) => e.event === 'cancelled');
  await open.waitForEnd({ timeout: 1500 });
  assert.deepEqual(open.events.map((e) => e.event), ['delta', 'cancelled']);
  await open.close();
});

test('desconexão do cliente remove o listener; reconexão com Last-Event-ID/after recebe o que perdeu', async (t) => {
  const { ctx, token, token2 } = await base(t, { sseHeartbeatMs: 40, streamTtlMs: 60000 });
  const turnId = 'turno-reconexao';
  await sendEvent(ctx, turnId, 'delta', { text: '1' });
  await sendEvent(ctx, turnId, 'delta', { text: '2' });

  const a = await openSse(ctx.base, SSE_PATH(turnId), { token });
  const b = await openSse(ctx.base, SSE_PATH(turnId), { token: token2 });
  await Promise.all([a.waitForEvents(2), b.waitForEvents(2)]);
  assert.equal(ctx.gw.streams.get(turnId).listeners.size, 2);

  // Aborta A; listener removido, B continua recebendo.
  await a.close();
  await waitUntil(() => ctx.gw.streams.get(turnId).listeners.size === 1, { label: 'listener de A removido' });
  await sendEvent(ctx, turnId, 'delta', { text: '3' });
  await b.waitForEvents(3);
  assert.equal(b.events[2].id, '3');

  // Aborta B; nenhum listener restante e eventos posteriores não quebram nada.
  await b.close();
  await waitUntil(() => ctx.gw.streams.get(turnId).listeners.size === 0, { label: 'listeners removidos' });
  await sendEvent(ctx, turnId, 'tool_call', { id: 'c', name: 'x', args: '{}' });
  await sendEvent(ctx, turnId, 'delta', { text: '4' });
  await sleep(60);
  assert.equal(ctx.gw.streams.get(turnId).listeners.size, 0);
  assert.equal(ctx.gw.streams.get(turnId).events.length, 5);
  assert.equal(ctx.gw.streams.get(turnId).listeners.size, 0);

  // Reconecta com after=3 → recebe só 4 e 5 (o que perdeu).
  const c = await openSse(ctx.base, SSE_PATH(turnId, 3), { token });
  await c.waitForEvents(2);
  assert.deepEqual(c.events.map((e) => e.seq), [4, 5]);
  assert.deepEqual(c.events.map((e) => e.event), ['tool_call', 'delta']);
  await c.close();

  // Reconecta usando somente Last-Event-ID: 4 → recebe 5.
  const d = await openSse(ctx.base, SSE_PATH(turnId), { token: token2, headers: { 'Last-Event-ID': '4' } });
  await d.waitForEvents(1);
  await sleep(40);
  assert.deepEqual(d.events.map((e) => e.seq), [5]);
  await d.close();
  await waitUntil(() => ctx.gw.streams.get(turnId).listeners.size === 0, { label: 'listeners zerados' });
});

test('buffer por stream: maxEventsPerStream trunca os mais antigos; replay com buraco → 404; after=firstSeq-1 funciona', async (t) => {
  const { ctx, token } = await base(t, { maxEventsPerStream: 5, maxStreamBytes: 10 * 1024 * 1024, streamTtlMs: 60000 });
  const turnId = 'turno-buffer';
  for (let n = 1; n <= 8; n += 1) await sendEvent(ctx, turnId, 'notice', { n });
  const stream = ctx.gw.streams.get(turnId);
  assert.equal(stream.lastSeq, 8);
  assert.equal(stream.firstSeq, 4, 'somente os 5 últimos eventos ficam no buffer');
  assert.deepEqual(stream.events.map((e) => e.seq), [4, 5, 6, 7, 8]);

  // after=0 e after=2 pedem eventos já descartados → 404 stream_not_found (sem buraco silencioso).
  for (const after of [0, 1, 2]) {
    const res = await openSse(ctx.base, SSE_PATH(turnId, after), { token });
    assert.equal(res.status, 404, `after=${after}`);
    assert.equal(res.json.code, 'stream_not_found');
  }
  // after=3 (= firstSeq-1) → entrega 4..8 sem buraco.
  const ok = await openSse(ctx.base, SSE_PATH(turnId, 3), { token });
  await ok.waitForEvents(5);
  assert.deepEqual(ok.events.map((e) => e.seq), [4, 5, 6, 7, 8]);
  await ok.close();

  // after=8 espera; o próximo evento (9, terminal) chega normalmente.
  const waiting = await openSse(ctx.base, SSE_PATH(turnId, 8), { token });
  await sleep(60);
  assert.equal(waiting.events.length, 0);
  await sendEvent(ctx, turnId, 'done', { turnId, sessionId: 's', text: 'fim' });
  const last = await waiting.waitForEvent((e) => e.event === 'done');
  assert.equal(last.id, '9');
  await waiting.close();
});

test('buffer por stream: maxStreamBytes também limita e preserva o evento mais recente', async (t) => {
  const { ctx, token } = await base(t, { maxEventsPerStream: 1000, maxStreamBytes: 420, streamTtlMs: 60000 });
  const turnId = 'turno-bytes';
  for (let n = 1; n <= 5; n += 1) await sendEvent(ctx, turnId, 'delta', { text: `${n}:` + 'x'.repeat(160) });
  const stream = ctx.gw.streams.get(turnId);
  assert.equal(stream.lastSeq, 5);
  assert.ok(stream.firstSeq > 1, 'eventos antigos foram descartados por bytes');
  assert.ok(stream.bytes <= 420, `bytes do buffer (${stream.bytes}) <= maxStreamBytes`);
  assert.equal(stream.events[stream.events.length - 1].seq, 5, 'evento mais recente sempre preservado');
  const gap = await openSse(ctx.base, SSE_PATH(turnId, 0), { token });
  assert.equal(gap.status, 404);
  const ok = await openSse(ctx.base, SSE_PATH(turnId, stream.firstSeq - 1), { token });
  await ok.waitForEvents(stream.events.length);
  assert.equal(ok.events[0].seq, stream.firstSeq);
  assert.equal(ok.events[ok.events.length - 1].seq, 5);
  await ok.close();
});

test('TTL: stream não-terminal sem listeners é coletado; com listener conectado permanece vivo; tombstone continua a numeração', async (t) => {
  const { ctx, token } = await base(t, { streamTtlMs: 130, streamGcIntervalMs: 20, sseHeartbeatMs: 30 });
  const turnId = 'turno-ttl-vivo';
  await sendEvent(ctx, turnId, 'delta', { text: '1' });
  await sendEvent(ctx, turnId, 'delta', { text: '2' });

  // App conectado segura o stream não-terminal além do TTL (turno aguardando aprovação, por exemplo).
  const live = await openSse(ctx.base, SSE_PATH(turnId, 2), { token });
  await sleep(260);
  assert.ok(ctx.gw.streams.get(turnId), 'stream não-terminal com listener não é coletado');
  await sendEvent(ctx, turnId, 'delta', { text: '3' });
  const evt3 = await live.waitForEvent((e) => e.id === '3');
  assert.deepEqual(evt3.data, { text: '3' });
  await live.close();
  await waitUntil(() => ctx.gw.streams.get(turnId) === null, { timeout: 2000, label: 'GC após o listener sair' });

  // Stream expirado virou tombstone: novo evento continua a numeração (seq 4) em vez de reiniciar.
  const cont = await sendEvent(ctx, turnId, 'delta', { text: '4' });
  assert.deepEqual(cont.json, { ok: true, seq: 4 }, 'seq continua após o tombstone');
  const stream = ctx.gw.streams.get(turnId);
  assert.equal(stream.lastSeq, 4);
  assert.equal(stream.firstSeq, 4);
  assert.deepEqual(stream.events.map((e) => e.seq), [4]);
  // after=3 retoma sem buraco; after=0/1/2 não têm mais o histórico → 404.
  const resume = await openSse(ctx.base, SSE_PATH(turnId, 3), { token });
  await resume.waitForEvents(1);
  assert.deepEqual(resume.events.map((e) => e.seq), [4]);
  await resume.close();
  for (const after of [0, 1, 2]) {
    const old = await openSse(ctx.base, SSE_PATH(turnId, after), { token });
    assert.equal(old.status, 404, `after=${after} após tombstone`);
  }

  // TTL também vale para stream não-terminal sem nenhum listener.
  const idleTurn = 'turno-ttl-ocioso';
  await sendEvent(ctx, idleTurn, 'delta', { text: 'x' });
  await waitUntil(() => ctx.gw.streams.get(idleTurn) === null, { timeout: 2000, label: 'GC de stream ocioso' });
  const gone = await openSse(ctx.base, SSE_PATH(idleTurn), { token });
  assert.equal(gone.status, 404);
  assert.equal(gone.json.code, 'stream_not_found');

  // Depois de terminar e ser coletado, o tombstone terminal bloqueia novos eventos (409).
  const done = await sendEvent(ctx, turnId, 'done', { turnId, sessionId: 's', text: 'fim' });
  assert.equal(done.json.seq, 5);
  await waitUntil(() => ctx.gw.streams.get(turnId) === null, { timeout: 2000, label: 'GC do terminal' });
  const zombie = await sendEvent(ctx, turnId, 'delta', { text: 'tarde' }, { expect: 409 });
  assert.equal(zombie.json.code, 'turn_already_terminal');
});

test('validação de /agent/events: turnId/type, data preservado, data ausente vira null, 409 sem consumir seq; não é encaminhado ao PC', async (t) => {
  const { ctx, token } = await base(t);
  const bad = [
    { turnId: '', type: 'delta', data: {} },
    { turnId: '../etc', type: 'delta', data: {} },
    { turnId: 'a/b', type: 'delta', data: {} },
    { turnId: 'a b', type: 'delta', data: {} },
    { turnId: 'a'.repeat(129), type: 'delta', data: {} },
    { turnId: 123, type: 'delta', data: {} },
    { turnId: 'ok1', type: 'Delta', data: {} },
    { turnId: 'ok1', type: 'tool-call', data: {} },
    { turnId: 'ok1', type: '', data: {} },
    { turnId: 'ok1', type: 'a'.repeat(65), data: {} },
    { turnId: 'ok1', type: 42, data: {} },
    { turnId: 'ok1', type: 'done\nid: 9', data: {} },
  ];
  for (const body of bad) {
    const res = await request(ctx.base, '/agent/events', { method: 'POST', agentToken: AGENT_TOKEN, body });
    assert.equal(res.status, 400, JSON.stringify(body).slice(0, 80));
    assert.equal(res.json.code, 'bad_request');
  }
  assert.equal(ctx.gw.streams.stats().streams, 0, 'eventos inválidos não criam stream nem consomem seq');
  const missing = await request(ctx.base, '/agent/events', { method: 'POST', agentToken: AGENT_TOKEN, body: { type: 'delta', data: {} } });
  assert.equal(missing.status, 400);

  // Tipos e ids válidos (inclui caracteres permitidos e todos os tipos do contrato).
  const turnId = 'Ab_1.2-3';
  const data = { nested: { a: [1, 2, { b: null }], emoji: '😀', acento: 'ção' }, flag: true, count: 0, neg: -1.5 };
  const first = await sendEvent(ctx, turnId, 'tool_call', data);
  assert.equal(first.status, 202);
  assert.deepEqual(first.json, { ok: true, seq: 1 });
  // data ausente → null.
  const noData = await request(ctx.base, '/agent/events', { method: 'POST', agentToken: AGENT_TOKEN, body: { turnId, type: 'notice' } });
  assert.equal(noData.status, 202);
  assert.deepEqual(noData.json, { ok: true, seq: 2 });
  // data null explícito.
  const nullData = await sendEvent(ctx, turnId, 'usage', null);
  assert.equal(nullData.json.seq, 3);
  // data string/array/número são JSON válidos.
  assert.equal((await sendEvent(ctx, turnId, 'steered', 'texto')).json.seq, 4);
  assert.equal((await sendEvent(ctx, turnId, 'skills_loaded', ['a', 'b'])).json.seq, 5);

  const sse = await openSse(ctx.base, SSE_PATH(turnId), { token });
  await sse.waitForEvents(5);
  assert.deepEqual(sse.events.map((e) => e.event), ['tool_call', 'notice', 'usage', 'steered', 'skills_loaded']);
  assert.deepEqual(sse.events[0].data, data);
  assert.equal(sse.events[1].data, null);
  assert.equal(sse.events[2].data, null);
  assert.equal(sse.events[3].data, 'texto');
  assert.deepEqual(sse.events[4].data, ['a', 'b']);
  await sse.close();

  // Eventos e SSE não são encaminhados ao PC.
  const agent = new MockAgent(ctx.base);
  t.after(() => agent.stop());
  await agent.start();
  await sendEvent(ctx, 'turno-nao-encaminhado', 'delta', { text: 'só gateway' });
  const stream = await openSse(ctx.base, SSE_PATH('turno-nao-encaminhado'), { token });
  await stream.waitForEvents(1);
  await stream.close();
  await sleep(80);
  assert.equal(agent.commands.length, 0, '/agent/events e /v1/turns/:id/events são servidos pelo gateway, não pelo PC');
  await agent.stop();
});

test('maxStreams: sem capacidade para novo stream → 503 gateway_unavailable; stream ocioso mais antigo é liberado', async (t) => {
  const { ctx, token } = await base(t, { maxStreams: 1, streamTtlMs: 60000, streamGcIntervalMs: 60000 });
  await sendEvent(ctx, 'turno-A', 'delta', { text: 'a' });
  assert.equal(ctx.gw.streams.stats().streams, 1);

  // A tem listener → não pode ser despejado; evento para B falha com 503 e não cria stream.
  const listenerA = await openSse(ctx.base, SSE_PATH('turno-A'), { token });
  await listenerA.waitForEvents(1);
  const rejected = await sendEvent(ctx, 'turno-B', 'delta', { text: 'b' }, { expect: 503 });
  assert.equal(rejected.json.code, 'gateway_unavailable');
  assert.equal(rejected.headers.get('access-control-allow-origin'), '*');
  assert.equal(ctx.gw.streams.get('turno-B'), null);
  assert.equal(ctx.gw.streams.get('turno-A').lastSeq, 1);

  // Sem listeners em A, o próximo evento para B despeja o stream ocioso mais antigo.
  await listenerA.close();
  await waitUntil(() => ctx.gw.streams.get('turno-A').listeners.size === 0, { label: 'listener de A removido' });
  const ok = await sendEvent(ctx, 'turno-B', 'delta', { text: 'b' });
  assert.equal(ok.status, 202);
  assert.deepEqual(ok.json, { ok: true, seq: 1 });
  assert.equal(ctx.gw.streams.get('turno-A'), null, 'stream A despejado');
  assert.equal(ctx.gw.streams.get('turno-B').lastSeq, 1);
  // A virou tombstone não-terminal: novo evento continua do seq 2 (em vez de reiniciar), mas o histórico antigo não existe mais.
  const gapA = await openSse(ctx.base, SSE_PATH('turno-A'), { token });
  assert.equal(gapA.status, 404);
  assert.equal(gapA.json.code, 'stream_not_found');
  const b = await openSse(ctx.base, SSE_PATH('turno-B'), { token });
  await b.waitForEvents(1);
  assert.deepEqual(b.events.map((e) => e.data), [{ text: 'b' }]);
  await b.close();
});

test('ordem por turno: 40 eventos sequenciais chegam em ordem; 20 appends concorrentes geram seqs únicos e SSE em ordem crescente', async (t) => {
  const { ctx, token } = await base(t);
  const turnId = 'turno-ordem';
  for (let n = 1; n <= 40; n += 1) {
    const evt = { delta: { text: `t${n}` }, notice: { n } }[n % 2 === 0 ? 'delta' : 'notice'];
    const res = await sendEvent(ctx, turnId, n % 2 === 0 ? 'delta' : 'notice', evt);
    assert.equal(res.json.seq, n);
  }
  const all = await openSse(ctx.base, SSE_PATH(turnId), { token });
  await all.waitForEvents(40);
  assert.deepEqual(all.events.map((e) => e.seq), Array.from({ length: 40 }, (_, i) => i + 1));
  for (let i = 0; i < 40; i += 1) {
    const expected = (i + 1) % 2 === 0 ? { text: `t${i + 1}` } : { n: i + 1 };
    assert.deepEqual(all.events[i].data, expected);
  }
  await all.close();

  // Appends concorrentes: cada um recebe um seq único; o SSE entrega em ordem crescente de seq.
  const live = await openSse(ctx.base, SSE_PATH(turnId, 40), { token });
  const posts = await Promise.all(Array.from({ length: 20 }, (_, i) => sendEvent(ctx, turnId, 'delta', { text: `c${i}` })));
  const seqs = posts.map((r) => r.json.seq).sort((a, b) => a - b);
  assert.deepEqual(seqs, Array.from({ length: 20 }, (_, i) => 41 + i), 'seqs únicos e contíguos');
  await live.waitForEvents(20);
  for (let i = 0; i < live.events.length; i += 1) {
    assert.equal(live.events[i].seq, 41 + i, 'SSE em ordem crescente de seq');
    assert.match(live.events[i].data.text, /^c\d+$/);
  }
  const texts = new Set(live.events.map((e) => e.data.text));
  assert.equal(texts.size, 20);
  assert.equal(ctx.gw.streams.get(turnId).lastSeq, 60);
  await live.close();
});
