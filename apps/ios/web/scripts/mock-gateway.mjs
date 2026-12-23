#!/usr/bin/env node
/**
 * Mock LOCAL do gateway Zerith (docs/mobile-protocol.md) para testar o
 * GatewayClient real sem o backend Rust. Implementa: pareamento, /v1/me,
 * /v1/bootstrap, sessões (list/get/create/patch/delete), turnos (POST, GET,
 * cancel, approvals, questions, steer) e SSE com replay por after /
 * Last-Event-ID, heartbeat, stream_not_found e queda da 1ª conexão.
 *
 * Uso standalone: node scripts/mock-gateway.mjs [--port 8796]
 * Uso nos testes: import { createMockGateway } from './mock-gateway.mjs'
 *
 * Código de pareamento: K7M4-P9QX · token: dev-token-e2e-123
 */
import http from 'node:http';
import { fileURLToPath } from 'node:url';

export const MOCK_TOKEN = 'dev-token-e2e-123';
export const MOCK_PAIR_CODE = 'K7M4-P9QX';
export const MOCK_PORT = 8796;

const CORS = {
  'Access-Control-Allow-Origin': '*',
  'Access-Control-Allow-Headers': 'Authorization, Content-Type, Last-Event-ID, Accept',
  'Access-Control-Allow-Methods': 'GET,POST,PATCH,DELETE,OPTIONS',
  'Access-Control-Expose-Headers': 'Content-Type',
};

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const WORKSPACES = [
  { path: 'D:\\NOC\\runbooks', name: 'runbooks' },
  { path: 'D:\\Projetos\\gateway', name: 'gateway' },
];
const MODELS = [
  { id: 'claude:claude-opus-5-5', label: 'Claude Opus 5.5', provider: 'Anthropic', accountId: 'claude', isDefault: true },
  { id: 'openai:gpt-5.3-codex', label: 'GPT-5.3 Codex', provider: 'OpenAI', accountId: 'openai' },
  { id: 'google:gemini-3.1-pro', label: 'Gemini 3.1 Pro', provider: 'Google', accountId: 'google' },
];

function modelMeta(modelId) {
  const m = MODELS.find((x) => x.id === modelId) || MODELS[0];
  return { id: m.id, label: m.label, provider: m.provider.toLowerCase(), accountId: m.accountId || m.provider.toLowerCase() };
}

export async function createMockGateway({ port = MOCK_PORT, host = '127.0.0.1' } = {}) {
  const now = Date.now();
  const state = {
    agentOnline: true,
    invalidToken: false,
    deviceName: 'iPhone de Teste',
    deviceCreated: now - 3 * 86400000,
    requests: [],
    patches: [],
    deletes: [],
    sseLog: [],
    openSse: 0,
    turnLog: [],
    sessions: [],
    messages: {},
    turns: new Map(),
    activeBySession: new Map(),
    nextSession: 1,
    nextMsg: 1000,
    nextTurn: 0,
    failUsed: false,
  };

  const seed = [
    {
      id: 's-live-bgp',
      title: 'Diagnóstico de BGP em produção',
      source: 'native',
      createdAt: now - 22 * 60000,
      updatedAt: now - 3 * 60000,
      archived: false,
      model: 'claude:claude-opus-5-5',
      provider: 'anthropic',
      workspace: 'D:\\NOC\\runbooks',
      preview: 'Sessão normalizada após o hold-time de 90 s; monitor de flap ativo por 24 h.',
      messages: [
        { role: 'user', createdAt: now - 21 * 60000, content: 'A sessão BGP com a operadora caiu no PoP Norte depois das 14h. Consegue diagnosticar?' },
        {
          role: 'assistant',
          createdAt: now - 18 * 60000,
          reasoning: 'Vou comparar o estado dos peers e o hold-time configurado antes de sugerir qualquer alteração.',
          content: [
            'A sessão com a **AS 64512** está em `Idle` desde as **14:07**; os outros dois peers seguem `Established`.',
            '',
            '| Peer | AS | Estado | Prefixos |',
            '| --- | --- | --- | --- |',
            '| `203.0.113.42` | 64512 | Idle | 0 |',
            '| `203.0.113.46` | 64513 | Established | 512 |',
            '| `203.0.113.50` | 64514 | Established | 204 |',
            '',
            '```bash',
            'show bgp summary vrf INTERNET | include 64512',
            '```',
            '',
            'Posso aplicar o hold-time de **90 s** apenas nesse peer — é reversível em um comando.',
          ].join('\n'),
          tokenCount: 180,
        },
      ],
    },
    {
      id: 's-live-otim',
      title: 'Revisão do PR #91 — coletor SNMP',
      source: 'native',
      createdAt: now - 4 * 3600000,
      updatedAt: now - 45 * 60000,
      archived: false,
      model: 'openai:gpt-5.3-codex',
      provider: 'openai',
      workspace: 'D:\\Projetos\\gateway',
      preview: 'O pool de conexões precisa de timeout maior antes do merge.',
      messages: [
        { role: 'user', createdAt: now - 46 * 60000, content: 'Revisa o PR #91 do coletor SNMP?' },
        { role: 'assistant', createdAt: now - 45 * 60000, content: 'O pool precisa de timeout de 5 s e retry 2 antes do merge.' },
      ],
    },
    {
      id: 's-live-old',
      title: 'Inventário de circuitos — agosto',
      source: 'native',
      createdAt: now - 20 * 86400000,
      updatedAt: now - 12 * 86400000,
      archived: true,
      model: 'google:gemini-3.1-pro',
      provider: 'google',
      workspace: 'D:\\NOC\\runbooks',
      preview: 'Consolidado o inventário dos 42 circuitos ativos.',
      messages: [
        { role: 'user', createdAt: now - 12 * 86400000 - 60000, content: 'Consolida o inventário de circuitos de agosto.' },
        { role: 'assistant', createdAt: now - 12 * 86400000, content: 'Inventário consolidado: **42 circuitos ativos**, 3 em implantação.' },
      ],
    },
  ];
  let msgId = state.nextMsg;
  for (const s of seed) {
    state.sessions.push({
      id: s.id,
      title: s.title,
      source: s.source,
      createdAt: s.createdAt,
      updatedAt: s.updatedAt,
      archived: s.archived,
      model: s.model,
      provider: s.provider,
      workspace: s.workspace,
      preview: s.preview,
      messageCount: s.messages.length,
      running: false,
    });
    state.messages[s.id] = s.messages.map((m) => ({ ...m, id: ++msgId, reasoning: m.reasoning ?? null, toolName: null, toolCalls: null, tokenCount: m.tokenCount ?? null }));
  }
  state.nextMsg = msgId + 1;
  state.deviceCreated = now - 3 * 86400000;

  function getSession(id) {
    return state.sessions.find((s) => s.id === id);
  }

  function json(res, status, body) {
    const payload = body === undefined ? '' : JSON.stringify(body);
    res.writeHead(status, { ...CORS, 'Content-Type': 'application/json; charset=utf-8', 'Cache-Control': 'no-store' });
    res.end(payload);
  }

  function readBody(req) {
    return new Promise((resolve) => {
      let raw = '';
      req.on('data', (c) => {
        raw += c;
        if (raw.length > 4 * 1024 * 1024) req.destroy();
      });
      req.on('end', () => {
        if (!raw) return resolve({});
        try {
          resolve(JSON.parse(raw));
        } catch {
          resolve({});
        }
      });
      req.on('error', () => resolve({}));
    });
  }

  function writeSse(res, ev) {
    if (res.writableEnded || res.destroyed) return;
    try {
      res.write(`id: ${ev.seq}\nevent: ${ev.type}\ndata: ${JSON.stringify(ev.data)}\n\n`);
    } catch {
      /* socket fechado */
    }
  }

  function emit(turn, type, data) {
    if (turn.state !== 'running') return;
    const ev = { seq: turn.events.length + 1, type, data };
    turn.events.push(ev);
    if (type === 'delta' && typeof data?.text === 'string') turn.partial += data.text;
    if (type === 'reasoning' && typeof data?.text === 'string') turn.reasoning += data.text;
    if (type === 'usage') turn.lastUsage = data;
    const terminal = type === 'done' || type === 'failed' || type === 'cancelled';
    if (terminal) {
      turn.state = type;
      turn.endedAt = Date.now();
      if (type === 'done') turn.report = data;
      if (type === 'failed') turn.error = data?.message || 'Falha no turno.';
    }
    for (const res of [...turn.waiters]) writeSse(res, ev);
    if (terminal) persistTurn(turn, type);
  }

  function persistTurn(turn, type) {
    const session = getSession(turn.sessionId);
    if (!session) return;
    const list = state.messages[session.id] || (state.messages[session.id] = []);
    if (type === 'done') {
      list.push({
        id: turn.assistantId,
        role: 'assistant',
        content: turn.report?.text || turn.partial,
        createdAt: turn.endedAt,
        reasoning: turn.reasoning || null,
        toolName: null,
        toolCalls: null,
        tokenCount: turn.lastUsage?.output ?? null,
      });
      session.preview = (turn.report?.text || '').replace(/[#>*_`]/g, '').replace(/\s+/g, ' ').trim().slice(0, 160);
    } else if (type === 'cancelled' && turn.partial.trim()) {
      list.push({ id: turn.assistantId, role: 'assistant', content: turn.partial.trim(), createdAt: turn.endedAt, reasoning: turn.reasoning || null, toolName: null, toolCalls: null, tokenCount: null });
    }
    session.running = false;
    session.updatedAt = Date.now();
    session.messageCount = list.length;
    if (state.activeBySession.get(session.id) === turn.id) state.activeBySession.delete(session.id);
  }

  function doneData(turn, text) {
    const u = turn.lastUsage || {};
    return {
      turnId: turn.id,
      sessionId: turn.sessionId,
      messageId: turn.assistantId,
      userMessageId: turn.userMessageId,
      text,
      promptTokens: u.input ?? 0,
      completionTokens: u.output ?? 0,
      cacheReadTokens: u.cacheRead ?? 0,
      cacheWriteTokens: u.cacheWrite ?? 0,
      savedTokens: 0,
      modelUsed: turn.modelId,
      accountId: turn.accountId,
      stopReason: 'end_turn',
    };
  }

  function waitForApproval(turn, payload) {
    return new Promise((resolve) => {
      turn.pendingApproval = { id: payload.id, resolve };
      emit(turn, 'approval', payload);
    });
  }

  function waitForQuestion(turn, payload) {
    return new Promise((resolve) => {
      turn.pendingQuestion = { id: payload.id, resolve };
      emit(turn, 'question', payload);
    });
  }

  async function runScript(turn, rawText) {
    const text = rawText.toLowerCase();
    try {
      if (/fallback|stream_not_found|stream ausente/.test(text)) {
        turn.sseNotFound = true;
        await sleep(60);
        emit(turn, 'reasoning', { text: 'Vou consultar o estado do turno diretamente no PC. ' });
        await sleep(220);
        emit(turn, 'reasoning', { text: 'O stream do gateway expirou; recuperando o resultado.' });
        await sleep(900);
        const finalText = 'Recuperado via GET turn.';
        emit(turn, 'delta', { text: finalText });
        await sleep(80);
        turn.lastUsage = { input: 200, output: 12, cacheRead: 0, cacheWrite: 0, ttftMs: 90, window: 200000 };
        emit(turn, 'done', doneData(turn, finalText));
        return;
      }

      if (/recone[cx]/.test(text)) {
        turn.dropFirst = true;
        emit(turn, 'reasoning', { text: 'Vou testar a reconexão do stream. ' });
        await sleep(80);
        emit(turn, 'delta', { text: 'Parte ' });
        await sleep(700);
        emit(turn, 'delta', { text: 'um. ' });
        await sleep(170);
        emit(turn, 'delta', { text: 'Parte ' });
        await sleep(170);
        emit(turn, 'delta', { text: 'dois. ' });
        await sleep(170);
        emit(turn, 'delta', { text: 'Fim.' });
        emit(turn, 'usage', { input: 300, output: 14, cacheRead: 0, cacheWrite: 0, ttftMs: 80, window: 200000 });
        await sleep(100);
        emit(turn, 'done', doneData(turn, 'Parte um. Parte dois. Fim.'));
        return;
      }

      if (/cancelar/.test(text)) {
        emit(turn, 'reasoning', { text: 'Iniciando um diagnóstico longo do enlace… ' });
        for (let i = 0; i < 90 && turn.state === 'running'; i += 1) {
          emit(turn, 'delta', { text: `Analisando o enlace ${i + 1}… ` });
          await sleep(170);
        }
        if (turn.state === 'running') {
          emit(turn, 'delta', { text: 'Concluído.' });
          emit(turn, 'done', doneData(turn, turn.partial.trim()));
        }
        return;
      }

      if (/pergunt|qual op|escolher/.test(text)) {
        emit(turn, 'reasoning', { text: 'Preciso confirmar uma decisão com o operador. ' });
        await sleep(160);
        emit(turn, 'step', { n: 1 });
        const answers = await waitForQuestion(turn, {
          id: 88,
          questions: [
            {
              header: 'Opção de correção',
              question: 'Qual opção devo aplicar no peer?',
              multiSelect: false,
              options: [
                { label: 'Alfa', description: 'Aplica o hold-time de 90 s e reinicia o monitor.' },
                { label: 'Beta', description: 'Aplica o hold-time de 120 s sem reiniciar o monitor.' },
              ],
            },
          ],
        });
        if (turn.state !== 'running') return;
        await sleep(140);
        const finalText = `Você escolheu: ${answers.join(', ')}`;
        emit(turn, 'delta', { text: finalText });
        await sleep(100);
        emit(turn, 'usage', { input: 260, output: 12, cacheRead: 0, cacheWrite: 0, ttftMs: 70, window: 200000 });
        emit(turn, 'done', doneData(turn, finalText));
        return;
      }

      if (/orient|steer/.test(text)) {
        emit(turn, 'reasoning', { text: 'Vou detalhar o diagnóstico passo a passo. ' });
        for (let i = 1; i <= 14 && turn.state === 'running'; i += 1) {
          emit(turn, 'delta', { text: `Passo ${i}. ` });
          await sleep(250);
        }
        if (turn.state === 'running') {
          emit(turn, 'usage', { input: 320, output: turn.partial.length, cacheRead: 0, cacheWrite: 0, ttftMs: 70, window: 200000 });
          emit(turn, 'done', doneData(turn, turn.partial.trim()));
        }
        return;
      }

      if (/falha|erro/.test(text)) {
        emit(turn, 'reasoning', { text: 'Vou consultar o provedor para responder. ' });
        await sleep(160);
        if (!state.failUsed) {
          state.failUsed = true;
          emit(turn, 'failed', { turnId: turn.id, sessionId: turn.sessionId, message: 'Falha simulada do provedor.' });
          return;
        }
        emit(turn, 'delta', { text: 'Recuperado após nova tentativa.' });
        await sleep(90);
        emit(turn, 'usage', { input: 310, output: 8, cacheRead: 0, cacheWrite: 0, ttftMs: 60, window: 200000 });
        emit(turn, 'done', doneData(turn, 'Recuperado após nova tentativa.'));
        return;
      }

      // ── Roteiro padrão: raciocínio → ferramenta → aprovação → continuação ──
      emit(turn, 'reasoning', { text: 'Vou ' });
      await sleep(70);
      emit(turn, 'reasoning', { text: 'investigar o peer e aplicar a mudança.' });
      await sleep(80);
      emit(turn, 'step', { n: 1 });
      emit(turn, 'tool_call', { id: 'tc1', name: 'exec', args: JSON.stringify({ command: 'show bgp summary' }) });
      await sleep(110);
      emit(turn, 'tool_progress', { toolCallId: 'tc1', tool: 'exec', chunk: 'coletando saída do peer…\n' });
      await sleep(170);
      emit(turn, 'tool_result', { id: 'tc1', name: 'exec', ok: true, preview: 'peer 203.0.113.42 Established\nhold-time 180s' });
      await sleep(140);
      emit(turn, 'step', { n: 2 });
      const decision = await waitForApproval(turn, {
        id: 77,
        tool: 'exec',
        summary: 'Aplicar mudança de teste no peer 203.0.113.42',
        always: 'network-change',
      });
      if (turn.state !== 'running') return;
      if (decision === 'deny') {
        await sleep(100);
        const finalText = 'Ação negada, nada foi alterado.';
        emit(turn, 'notice', { text: 'Ação negada. Nada foi alterado.' });
        emit(turn, 'delta', { text: finalText });
        await sleep(90);
        emit(turn, 'usage', { input: 280, output: 9, cacheRead: 0, cacheWrite: 0, ttftMs: 60, window: 200000 });
        emit(turn, 'done', doneData(turn, finalText));
        return;
      }
      emit(turn, 'notice', { text: 'Aplicando a mudança aprovada…' });
      await sleep(90);
      emit(turn, 'tool_call', { id: 'tc2', name: 'exec', args: JSON.stringify({ command: 'apply bgp hold-time 90' }) });
      await sleep(90);
      emit(turn, 'tool_progress', { toolCallId: 'tc2', tool: 'exec', chunk: 'aplicando…\n' });
      await sleep(170);
      emit(turn, 'tool_result', { id: 'tc2', name: 'exec', ok: true, preview: 'hold-time 180s → 90s\npeer Established' });
      await sleep(110);
      emit(turn, 'delta', { text: 'Olá ' });
      await sleep(80);
      emit(turn, 'delta', { text: 'mundo! ' });
      await sleep(80);
      emit(turn, 'delta', { text: 'Fim.' });
      await sleep(100);
      emit(turn, 'tasks', {
        items: [
          { id: 't1', sessionId: turn.sessionId, subject: 'Coletar estado do peer', status: 'completed' },
          { id: 't2', sessionId: turn.sessionId, subject: 'Aplicar hold-time de 90 s', status: 'completed' },
        ],
      });
      emit(turn, 'usage', { input: 1200, output: 42, cacheRead: 0, cacheWrite: 0, ttftMs: 120, window: 200000 });
      emit(turn, 'route', { accountId: turn.accountId, provider: turn.provider, model: turn.modelId, attempts: 1 });
      await sleep(60);
      emit(turn, 'done', doneData(turn, 'Olá mundo! Fim.'));
    } catch (err) {
      if (turn.state === 'running') emit(turn, 'failed', { turnId: turn.id, sessionId: turn.sessionId, message: `Erro interno do mock: ${err?.message || err}` });
    }
  }

  function launchTurn(session, text, modelId) {
    const meta = modelMeta(modelId);
    const t = Date.now();
    const userMessageId = state.nextMsg++;
    const assistantId = state.nextMsg++;
    const list = state.messages[session.id] || (state.messages[session.id] = []);
    list.push({ id: userMessageId, role: 'user', content: text, createdAt: t, reasoning: null, toolName: null, toolCalls: null, tokenCount: null });
    if (list.filter((m) => m.role === 'user').length === 1 && /^(nova conversa|untitled)?$/i.test(session.title.trim())) {
      const first = text.split(/\r?\n/).map((l) => l.trim()).find(Boolean) || 'Nova conversa';
      session.title = first.length > 60 ? `${first.slice(0, 59).trimEnd()}…` : first;
    }
    session.model = meta.id;
    session.provider = meta.provider;
    session.preview = text.replace(/\s+/g, ' ').trim().slice(0, 160);
    session.running = true;
    session.updatedAt = t;
    session.messageCount = list.length;
    state.nextTurn += 1;
    const turnId = `turn${state.nextTurn.toString(16).padStart(6, '0')}${Math.random().toString(16).slice(2, 8)}`;
    const turn = {
      id: turnId,
      sessionId: session.id,
      state: 'running',
      startedAt: t,
      endedAt: null,
      events: [],
      partial: '',
      reasoning: '',
      report: null,
      error: null,
      waiters: new Set(),
      pendingApproval: null,
      pendingQuestion: null,
      userMessageId,
      assistantId,
      modelId: meta.id,
      provider: meta.provider,
      accountId: meta.accountId,
      lastUsage: null,
      dropFirst: false,
      droppedFirst: false,
      sseNotFound: false,
    };
    state.turns.set(turnId, turn);
    state.activeBySession.set(session.id, turnId);
    state.turnLog.push({ id: turnId, sessionId: session.id, text, model: meta.id });
    void runScript(turn, text);
    return turn;
  }

  // ── SSE ────────────────────────────────────────────────────────────────────
  async function handleSse(req, res, turn, url) {
    const lei = req.headers['last-event-id'];
    const afterRaw = lei !== undefined ? String(lei) : url.searchParams.get('after');
    let after = Number.parseInt(afterRaw ?? '0', 10);
    if (!Number.isFinite(after) || after < 0) after = 0;
    const logEntry = { turnId: turn?.id || url.pathname.split('/')[3], after, lastEventId: lei !== undefined ? String(lei) : null, at: Date.now() };
    state.sseLog.push(logEntry);
    if (!turn || turn.sseNotFound) {
      logEntry.notFound = true;
      json(res, 404, { error: 'Stream não encontrado.', code: 'stream_not_found' });
      return;
    }
    res.writeHead(200, {
      ...CORS,
      'Content-Type': 'text/event-stream; charset=utf-8',
      'Cache-Control': 'no-cache',
      Connection: 'keep-alive',
      'X-Accel-Buffering': 'no',
    });
    res.flushHeaders?.();

    // primeira conexão do roteiro de reconexão: entrega só até seq 2 e derruba
    if (turn.dropFirst && !turn.droppedFirst) {
      turn.droppedFirst = true;
      logEntry.dropped = true;
      const deadline = Date.now() + 2500;
      while (turn.events.length < 2 && turn.state === 'running' && Date.now() < deadline) await sleep(15);
      for (const ev of turn.events) if (ev.seq <= 2) writeSse(res, ev);
      await sleep(60);
      try {
        res.end();
      } catch {}
      return;
    }

    state.openSse += 1;
    let closed = false;
    const cleanup = () => {
      if (closed) return;
      closed = true;
      clearInterval(hb);
      turn.waiters.delete(res);
      state.openSse = Math.max(0, state.openSse - 1);
    };
    const hb = setInterval(() => {
      try {
        if (!res.writableEnded) res.write(': ping\n\n');
      } catch {
        cleanup();
      }
    }, 1500);
    req.on('close', cleanup);
    res.on('close', cleanup);
    res.on('error', cleanup);
    for (const ev of turn.events) if (ev.seq > after) writeSse(res, ev);
    turn.waiters.add(res);
    // se o turno já terminou e nada foi enviado (after >= último seq), o gateway
    // mantém o stream aberto com heartbeats (o app fecha após o replay terminal).
  }

  // ── Router ─────────────────────────────────────────────────────────────────
  const server = http.createServer(async (req, res) => {
    try {
      if (req.method === 'OPTIONS') {
        res.writeHead(204, CORS);
        res.end();
        return;
      }
      const url = new URL(req.url || '/', `http://${req.headers.host || `${host}:${port}`}`);
      const pathname = url.pathname;
      const method = req.method || 'GET';
      const authHeader = req.headers.authorization || '';
      const tokenOk = !state.invalidToken && authHeader === `Bearer ${MOCK_TOKEN}`;

      // controle do teste (fora de /v1)
      if (pathname === '/__control' && method === 'POST') {
        const body = await readBody(req);
        if (typeof body.agentOnline === 'boolean') state.agentOnline = body.agentOnline;
        if (typeof body.invalidToken === 'boolean') state.invalidToken = body.invalidToken;
        json(res, 200, { ok: true, agentOnline: state.agentOnline, invalidToken: state.invalidToken });
        return;
      }
      if (pathname === '/__state' && method === 'GET') {
        json(res, 200, {
          agentOnline: state.agentOnline,
          invalidToken: state.invalidToken,
          openSse: state.openSse,
          sseLog: state.sseLog,
          requests: state.requests,
          patches: state.patches,
          deletes: state.deletes,
          sessions: state.sessions.map((s) => ({ id: s.id, title: s.title, running: s.running, messageCount: s.messageCount })),
          turns: [...state.turns.values()].map((t) => ({ id: t.id, sessionId: t.sessionId, state: t.state })),
        });
        return;
      }

      // pareamento (público)
      if (pathname === '/v1/pair' && method === 'POST') {
        const body = await readBody(req);
        state.requests.push({ method, path: pathname, auth: Boolean(authHeader), at: Date.now() });
        const code = String(body.code || '').toUpperCase().replace(/[^A-Z0-9]/g, '');
        state.deviceName = body.deviceName || 'iPhone';
        if (code === MOCK_PAIR_CODE.replace('-', '')) {
          json(res, 200, {
            deviceToken: MOCK_TOKEN,
            device: { id: 'dev-1', name: state.deviceName, platform: 'ios', createdAt: state.deviceCreated },
            agent: { id: 'agent-1', name: 'PC-Teste', platform: 'windows', version: '0.4.99', online: state.agentOnline },
            gateway: { url: `http://${req.headers.host || `${host}:${port}`}` },
          });
          return;
        }
        if (code === 'EXPR1234') {
          json(res, 410, { error: 'Código expirado.', code: 'pair_expired' });
          return;
        }
        json(res, 401, { error: 'Código de pareamento inválido.', code: 'pair_invalid' });
        return;
      }

      // ping público
      if (pathname === '/v1/ping' && method === 'GET') {
        json(res, 200, { ok: true, service: 'zerith-gateway-mock', version: '1.0.0-mock', protocol: 1, time: new Date().toISOString(), agentOnline: state.agentOnline });
        return;
      }

      state.requests.push({ method, path: pathname + url.search, auth: Boolean(authHeader), at: Date.now() });

      // autenticação das demais rotas /v1/*
      if (pathname.startsWith('/v1/')) {
        if (!tokenOk) {
          json(res, 401, { error: 'Token do dispositivo ausente ou inválido.', code: 'unauthorized' });
          return;
        }
      }

      // SSE de turno
      const sseMatch = pathname.match(/^\/v1\/turns\/([^/]+)\/events$/);
      if (sseMatch && method === 'GET') {
        const turn = state.turns.get(decodeURIComponent(sseMatch[1]));
        await handleSse(req, res, turn, url);
        return;
      }

      if (pathname === '/v1/me' && method === 'GET') {
        json(res, 200, {
          device: { id: 'dev-1', name: state.deviceName, platform: 'ios', createdAt: state.deviceCreated },
          agent: {
            id: 'agent-1',
            name: 'PC-Teste',
            platform: 'windows',
            version: '0.4.99',
            online: state.agentOnline,
            lastSeenAt: state.agentOnline ? Date.now() - 600 : Date.now() - 4 * 60000,
            workspace: 'D:\\NOC\\runbooks',
          },
          gateway: { url: `http://${req.headers.host || `${host}:${port}`}`, version: '1.0.0-mock', time: new Date().toISOString() },
        });
        return;
      }

      if (pathname === '/v1/bootstrap' && method === 'GET') {
        if (!state.agentOnline) {
          json(res, 503, { error: 'Computador offline. Verifique se o agente está conectado.', code: 'agent_offline' });
          return;
        }
        json(res, 200, {
          server: { name: 'Zerith', version: '0.4.99', hostname: 'PC-TESTE', os: 'windows', arch: 'x86_64' },
          agent: { name: 'PC-Teste', workspace: 'D:\\NOC\\runbooks' },
          defaultWorkspace: WORKSPACES[0].path,
          workspaces: WORKSPACES,
          models: MODELS,
          defaultModel: MODELS[0].id,
          capabilities: { tools: true, approvals: true, questions: true, steer: true, attachments: false },
        });
        return;
      }

      if (pathname === '/v1/sessions' && method === 'GET') {
        if (!state.agentOnline) {
          json(res, 503, { error: 'Computador offline. Verifique se o agente está conectado.', code: 'agent_offline' });
          return;
        }
        const q = (url.searchParams.get('query') || '').trim().toLowerCase();
        let list = [...state.sessions].sort((a, b) => b.updatedAt - a.updatedAt);
        if (q) list = list.filter((s) => [s.title, s.preview, s.workspace || '', s.model || ''].some((f) => f.toLowerCase().includes(q)));
        const total = list.length;
        const offset = Number(url.searchParams.get('offset') || 0) || 0;
        const limit = Number(url.searchParams.get('limit') || 50) || 50;
        json(res, 200, { sessions: list.slice(offset, offset + limit), total });
        return;
      }

      if (pathname === '/v1/sessions' && method === 'POST') {
        if (!state.agentOnline) {
          json(res, 503, { error: 'Computador offline.', code: 'agent_offline' });
          return;
        }
        const body = await readBody(req);
        if (body.workspace && !WORKSPACES.some((w) => w.path === body.workspace)) {
          json(res, 400, { error: 'Workspace inexistente.', code: 'bad_request' });
          return;
        }
        const meta = modelMeta(body.model || MODELS[0].id);
        const t = Date.now();
        const session = {
          id: `s-mock-${state.nextSession++}`,
          title: (body.title || '').trim().slice(0, 120) || 'Nova conversa',
          source: 'native',
          createdAt: t,
          updatedAt: t,
          archived: false,
          model: meta.id,
          provider: meta.provider,
          workspace: body.workspace || WORKSPACES[0].path,
          preview: '',
          messageCount: 0,
          running: false,
        };
        state.sessions.unshift(session);
        state.messages[session.id] = [];
        json(res, 201, { session });
        return;
      }

      const sessionMatch = pathname.match(/^\/v1\/sessions\/([^/]+)$/);
      if (sessionMatch) {
        const id = decodeURIComponent(sessionMatch[1]);
        const session = getSession(id);
        if (method === 'GET') {
          if (!session) {
            json(res, 404, { error: 'Sessão não encontrada.', code: 'not_found' });
            return;
          }
          if (!state.agentOnline) {
            json(res, 503, { error: 'Computador offline.', code: 'agent_offline' });
            return;
          }
          const messages = state.messages[id] || [];
          const rev = `${session.updatedAt}.${messages.length}.${session.running}`;
          if (url.searchParams.get('rev') === rev) json(res, 200, { unchanged: true, rev });
          else json(res, 200, { session, messages, rev });
          return;
        }
        if (method === 'PATCH') {
          if (!session) {
            json(res, 404, { error: 'Sessão não encontrada.', code: 'not_found' });
            return;
          }
          const body = await readBody(req);
          state.patches.push({ id, body });
          if (typeof body.title === 'string' && body.title.trim()) session.title = body.title.trim().slice(0, 120);
          if (typeof body.model === 'string' && body.model.trim()) {
            const meta = modelMeta(body.model.trim());
            session.model = meta.id;
            session.provider = meta.provider;
          }
          session.updatedAt = Date.now();
          json(res, 200, { session });
          return;
        }
        if (method === 'DELETE') {
          if (!session) {
            json(res, 404, { error: 'Sessão não encontrada.', code: 'not_found' });
            return;
          }
          const activeId = state.activeBySession.get(id);
          const active = activeId ? state.turns.get(activeId) : null;
          if (active && active.state === 'running') {
            json(res, 409, { error: 'Há um turno em andamento nesta sessão.', code: 'turn_in_progress', activeTurnId: active.id });
            return;
          }
          state.deletes.push({ id });
          state.sessions = state.sessions.filter((s) => s.id !== id);
          delete state.messages[id];
          json(res, 200, { ok: true });
          return;
        }
      }

      const turnsMatch = pathname.match(/^\/v1\/sessions\/([^/]+)\/turns$/);
      if (turnsMatch && method === 'POST') {
        if (!state.agentOnline) {
          json(res, 503, { error: 'Computador offline.', code: 'agent_offline' });
          return;
        }
        const session = getSession(decodeURIComponent(turnsMatch[1]));
        if (!session) {
          json(res, 404, { error: 'Sessão não encontrada.', code: 'not_found' });
          return;
        }
        const body = await readBody(req);
        const text = typeof body.text === 'string' ? body.text : '';
        if (!text.trim()) {
          json(res, 400, { error: 'Texto obrigatório.', code: 'bad_request' });
          return;
        }
        const activeId = state.activeBySession.get(session.id);
        const active = activeId ? state.turns.get(activeId) : null;
        if (active && active.state === 'running') {
          json(res, 409, { error: 'Já existe um turno em andamento nesta sessão.', code: 'turn_in_progress', activeTurnId: active.id });
          return;
        }
        const turn = launchTurn(session, text, body.model || session.model || MODELS[0].id);
        json(res, 202, { turnId: turn.id, sessionId: session.id, userMessageId: turn.userMessageId });
        return;
      }

      const cancelMatch = pathname.match(/^\/v1\/turns\/([^/]+)\/cancel$/);
      if (cancelMatch && method === 'POST') {
        const turn = state.turns.get(decodeURIComponent(cancelMatch[1]));
        if (!turn) {
          json(res, 404, { error: 'Turno não encontrado.', code: 'not_found' });
          return;
        }
        if (turn.state === 'running') {
          if (turn.pendingApproval) {
            const p = turn.pendingApproval;
            turn.pendingApproval = null;
            p.resolve('deny');
          }
          if (turn.pendingQuestion) {
            const q = turn.pendingQuestion;
            turn.pendingQuestion = null;
            q.resolve([]);
          }
          emit(turn, 'cancelled', { turnId: turn.id, sessionId: turn.sessionId });
        }
        json(res, 200, { ok: true, state: turn.state });
        return;
      }

      const approvalsMatch = pathname.match(/^\/v1\/turns\/([^/]+)\/approvals$/);
      if (approvalsMatch && method === 'POST') {
        const turn = state.turns.get(decodeURIComponent(approvalsMatch[1]));
        if (!turn) {
          json(res, 404, { error: 'Turno não encontrado.', code: 'not_found' });
          return;
        }
        const body = await readBody(req);
        const pending = turn.pendingApproval;
        if (turn.state !== 'running' || !pending || pending.id !== body.approvalId) {
          json(res, 200, { ok: false });
          return;
        }
        turn.pendingApproval = null;
        turn.lastDecision = body.decision;
        json(res, 200, { ok: true });
        await sleep(120);
        pending.resolve(body.decision);
        return;
      }

      const questionsMatch = pathname.match(/^\/v1\/turns\/([^/]+)\/questions$/);
      if (questionsMatch && method === 'POST') {
        const turn = state.turns.get(decodeURIComponent(questionsMatch[1]));
        if (!turn) {
          json(res, 404, { error: 'Turno não encontrado.', code: 'not_found' });
          return;
        }
        const body = await readBody(req);
        const pending = turn.pendingQuestion;
        if (turn.state !== 'running' || !pending || pending.id !== body.questionId) {
          json(res, 200, { ok: false });
          return;
        }
        turn.pendingQuestion = null;
        json(res, 200, { ok: true });
        await sleep(90);
        pending.resolve(Array.isArray(body.answers) ? body.answers.map(String) : []);
        return;
      }

      const steerMatch = pathname.match(/^\/v1\/turns\/([^/]+)\/steer$/);
      if (steerMatch && method === 'POST') {
        const turn = state.turns.get(decodeURIComponent(steerMatch[1]));
        if (!turn) {
          json(res, 404, { error: 'Turno não encontrado.', code: 'not_found' });
          return;
        }
        const body = await readBody(req);
        if (turn.state !== 'running' || !body.text) {
          json(res, 202, { ok: false });
          return;
        }
        turn.steered = true;
        emit(turn, 'steered', { text: String(body.text) });
        json(res, 202, { ok: true });
        return;
      }

      const turnMatch = pathname.match(/^\/v1\/turns\/([^/]+)$/);
      if (turnMatch && method === 'GET') {
        const turn = state.turns.get(decodeURIComponent(turnMatch[1]));
        if (!turn) {
          json(res, 404, { error: 'Turno não encontrado.', code: 'not_found' });
          return;
        }
        json(res, 200, {
          turnId: turn.id,
          sessionId: turn.sessionId,
          state: turn.state,
          startedAt: turn.startedAt,
          endedAt: turn.endedAt,
          report: turn.report,
          error: turn.error,
        });
        return;
      }

      json(res, 404, { error: 'Rota não encontrada.', code: 'not_found' });
    } catch (err) {
      try {
        json(res, 500, { error: `Erro interno do mock: ${err?.message || err}`, code: 'gateway_unavailable' });
      } catch {}
    }
  });

  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(port, host, () => resolve());
  });

  return {
    port,
    host,
    state,
    url: `http://${host}:${port}`,
    setOnline(v) {
      state.agentOnline = Boolean(v);
    },
    setInvalidToken(v) {
      state.invalidToken = Boolean(v);
    },
    close() {
      return new Promise((resolve) => {
        for (const turn of state.turns.values()) {
          for (const res of turn.waiters) {
            try {
              res.end();
            } catch {}
          }
          turn.waiters.clear();
        }
        server.close(() => resolve());
        server.closeAllConnections?.();
      });
    },
  };
}

// execução standalone
if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  const i = process.argv.indexOf('--port');
  const port = i !== -1 && process.argv[i + 1] ? Number(process.argv[i + 1]) : MOCK_PORT;
  const mock = await createMockGateway({ port });
  console.log(`[mock-gateway] ouvindo em ${mock.url}`);
  console.log(`[mock-gateway] código de pareamento: ${MOCK_PAIR_CODE} · token: ${MOCK_TOKEN}`);
  process.on('SIGINT', async () => {
    await mock.close();
    process.exit(0);
  });
}
