// Helpers compartilhados pelos testes (não é um arquivo de teste: não casa com *.test.mjs).
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import net from 'node:net';
import { execFileSync } from 'node:child_process';
import { X509Certificate } from 'node:crypto';
import { fileURLToPath } from 'node:url';

import { loadConfig } from '../src/config.mjs';
import { createGateway } from '../src/gateway.mjs';

export const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
export const GATEWAY_DIR = path.resolve(TEST_DIR, '..');
export const FIXTURES_DIR = path.join(TEST_DIR, 'fixtures');
export const AGENT_TOKEN = 'agent-token-de-teste-0123456789abcdefghijklmnopqrstuvwxyz';

export function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export async function waitUntil(fn, { timeout = 3000, interval = 10, label = 'condição' } = {}) {
  const deadline = Date.now() + timeout;
  let lastError = null;
  for (;;) {
    try {
      const value = await fn();
      if (value) return value;
      lastError = null;
    } catch (error) {
      lastError = error;
    }
    if (Date.now() >= deadline) {
      throw new Error(`timeout aguardando ${label}${lastError ? ` (${lastError.message})` : ''}`);
    }
    await sleep(interval);
  }
}

export function tmpDir(prefix = 'zerith-gw-') {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

export async function removeDir(dir) {
  await fsp.rm(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 30 });
}

/** Localiza o CLI openssl (OPENSSL_BIN, PATH, caminhos comuns). Retorna null se ausente. */
export function findOpenssl() {
  const candidates = [
    process.env.OPENSSL_BIN,
    'openssl',
    'C:\\Program Files\\Git\\usr\\bin\\openssl.exe',
    'C:\\Program Files\\Git\\mingw64\\bin\\openssl.exe',
    '/usr/bin/openssl',
    '/usr/local/bin/openssl',
    '/opt/homebrew/bin/openssl',
  ].filter(Boolean);
  for (const candidate of candidates) {
    try {
      execFileSync(candidate, ['version'], { stdio: 'ignore', timeout: 5000 });
      return candidate;
    } catch { /* tenta o próximo */ }
  }
  return null;
}

/**
 * Gera um par certificado/chave autoassinado descartável em os.tmpdir() com o
 * CLI openssl (RSA 2048, 10 anos, SAN localhost/127.0.0.1). Nenhuma chave é
 * versionada no repositório. Retorna {crt, key, dir, fingerprint256} ou null
 * se o openssl não estiver disponível.
 */
export function generateSelfSignedCert(name = 'test') {
  const openssl = findOpenssl();
  if (!openssl) return null;
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'zerith-gw-cert-'));
  const crt = path.join(dir, `tls-${name}.crt`);
  const key = path.join(dir, `tls-${name}.key`);
  try {
    execFileSync(openssl, [
      'req', '-x509', '-newkey', 'rsa:2048', '-nodes',
      '-keyout', key, '-out', crt, '-days', '3650',
      '-subj', `/CN=zerith-gateway-${name}`,
      '-addext', 'subjectAltName=DNS:localhost,IP:127.0.0.1',
    ], { stdio: 'ignore', timeout: 60000 });
    const fingerprint256 = new X509Certificate(fs.readFileSync(crt)).fingerprint256;
    process.once('exit', () => { try { fs.rmSync(dir, { recursive: true, force: true }); } catch { /* ignore */ } });
    return { crt, key, dir, fingerprint256 };
  } catch {
    try { fs.rmSync(dir, { recursive: true, force: true }); } catch { /* ignore */ }
    return null;
  }
}

export async function getFreePort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.unref();
    srv.on('error', reject);
    srv.listen(0, '127.0.0.1', () => {
      const { port } = srv.address();
      srv.close(() => resolve(port));
    });
  });
}

/**
 * Sobe um gateway em porta efêmera com config temporária.
 * Registra limpeza em t.after. Retorna {gw, base, port, tmpDir, config, configPath, logs}.
 */
export async function setupGateway(t, overrides = {}, options = {}) {
  const dir = options.tmpDir ?? tmpDir();
  const logs = [];
  const forward = options.forwardLogs;
  const sink = (line) => {
    logs.push(line);
    if (forward) { try { forward(line); } catch { /* ignore */ } }
  };
  const protocol = options.protocol ?? 'http';
  const raw = {
    bind: '127.0.0.1',
    port: 0,
    publicUrl: `${protocol}://127.0.0.1:1`,
    agentId: 'pc-teste',
    agentToken: AGENT_TOKEN,
    stateFile: path.join(dir, 'state.json'),
    logLevel: options.logLevel ?? 'error',
    ...overrides,
  };
  if (raw.stateFile && !path.isAbsolute(raw.stateFile)) raw.stateFile = path.join(dir, raw.stateFile);
  const configPath = path.join(dir, 'config.json');
  fs.writeFileSync(configPath, JSON.stringify(raw, null, 2));
  const loaded = loadConfig(configPath, { env: options.env ?? {} });
  const gw = createGateway(loaded.config, { logSink: sink });
  try {
    await gw.start();
  } catch (error) {
    if (!options.keepTmp) await removeDir(dir);
    throw error;
  }
  const address = gw.address();
  const base = `${protocol}://127.0.0.1:${address.port}`;
  gw.setPublicUrl(base);
  const ctx = {
    gw, config: loaded.config, configPath, tmpDir: dir, logs, port: address.port, base,
    async cleanup() {
      await gw.stop();
      if (!options.keepTmp) await removeDir(dir);
    },
  };
  t.after(async () => { await ctx.cleanup(); });
  return ctx;
}

export async function request(base, pathname, { method = 'GET', token, agentToken, body, headers = {}, signal, duplex } = {}) {
  const h = { ...headers };
  if (token !== undefined) h.Authorization = `Bearer ${token}`;
  if (agentToken !== undefined) h.Authorization = `Bearer ${agentToken}`;
  let payload;
  if (body !== undefined) {
    if (typeof body === 'string' || body instanceof Uint8Array || Buffer.isBuffer(body)) {
      payload = body;
    } else if (typeof body === 'object' && typeof body.getReader === 'function') {
      payload = body; // ReadableStream (corpo chunked)
    } else {
      payload = JSON.stringify(body);
      if (!Object.keys(h).some((k) => k.toLowerCase() === 'content-type')) h['Content-Type'] = 'application/json';
    }
  }
  const init = { method, headers: h, body: payload, signal };
  if (duplex) init.duplex = duplex;
  const res = await fetch(base + pathname, init);
  const text = await res.text();
  let json = null;
  if (text.length > 0) { try { json = JSON.parse(text); } catch { json = null; } }
  return { status: res.status, headers: res.headers, text, json };
}

export const postJson = (base, pathname, body, opts = {}) => request(base, pathname, { method: 'POST', body, ...opts });

export async function createPairingCode(base, agentToken = AGENT_TOKEN) {
  const res = await request(base, '/v1/pairing-codes', { method: 'POST', agentToken, body: {} });
  if (res.status !== 200) throw new Error(`pairing-codes falhou: ${res.status} ${res.text}`);
  return res.json;
}

export async function pairDevice(base, { agentToken = AGENT_TOKEN, deviceName = 'iPhone de Teste', platform = 'ios', code } = {}) {
  const resolvedCode = code ?? (await createPairingCode(base, agentToken)).code;
  const res = await request(base, '/v1/pair', { method: 'POST', body: { code: resolvedCode, deviceName, platform } });
  if (res.status !== 200) throw new Error(`pair falhou: ${res.status} ${res.text}`);
  return { ...res.json, code: resolvedCode };
}

export async function waitAgentOnline(base, { timeout = 3000 } = {}) {
  await waitUntil(async () => {
    const res = await request(base, '/v1/ping');
    return res.status === 200 && res.json && res.json.agentOnline === true;
  }, { timeout, label: 'agente online' });
}

export async function waitAgentOffline(base, { timeout = 3000 } = {}) {
  await waitUntil(async () => {
    const res = await request(base, '/v1/ping');
    return res.status === 200 && res.json && res.json.agentOnline === false;
  }, { timeout, label: 'agente offline' });
}

/** Poll avulso do agente (sem loop). */
export function agentPoll(base, { agentToken = AGENT_TOKEN, waitMs = 0, agent = { name: 'PC-Teste', platform: 'win32', version: '0.4.99' }, signal } = {}) {
  return request(base, '/agent/poll', { method: 'POST', agentToken, body: { agent, waitMs }, signal });
}

/** Mock do conector do PC: long-poll contínuo + respostas automáticas. */
export class MockAgent {
  constructor(base, agentToken = AGENT_TOKEN, { agent = { name: 'PC-Teste', platform: 'win32', version: '0.4.99' }, waitMs = 5000, autoRespond = true } = {}) {
    this.base = base;
    this.agentToken = agentToken;
    this.agent = agent;
    this.waitMs = waitMs;
    this.autoRespond = autoRespond;
    this.commands = [];
    this.handler = null;
    this.errors = [];
    this._abort = new AbortController();
    this._loop = null;
    this._stopped = false;
    this._handling = new Set();
  }

  async start() {
    if (this._loop) return this;
    this._loop = this._run();
    await waitAgentOnline(this.base, { timeout: 3000 });
    return this;
  }

  async _run() {
    while (!this._stopped) {
      let res;
      try {
        res = await fetch(this.base + '/agent/poll', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${this.agentToken}` },
          body: JSON.stringify({ agent: this.agent, waitMs: this.waitMs }),
          signal: this._abort.signal,
        });
      } catch (error) {
        if (this._stopped) break;
        this.errors.push(error);
        await sleep(20);
        continue;
      }
      if (this._stopped) break;
      if (res.status !== 200) {
        this.errors.push(new Error(`poll status ${res.status}`));
        try { await res.text(); } catch { /* ignore */ }
        await sleep(25);
        continue;
      }
      let payload;
      try { payload = await res.json(); } catch (error) { this.errors.push(error); continue; }
      for (const command of payload.commands || []) {
        this.commands.push(command);
        this._dispatch(command);
      }
    }
  }

  _dispatch(command) {
    const task = (async () => {
      try {
        let result;
        if (this.handler) {
          result = await this.handler(command);
        } else if (this.autoRespond) {
          result = {
            status: 200,
            headers: { 'content-type': 'application/json; charset=utf-8' },
            body: JSON.stringify({ echo: { method: command.method, path: command.path, body: command.body, headers: command.headers } }),
          };
        }
        if (result !== undefined && result !== null) await this.respond(command.id, result);
      } catch (error) {
        if (!this._stopped) this.errors.push(error);
      }
    })();
    this._handling.add(task);
    task.finally(() => this._handling.delete(task));
  }

  async respond(id, { status = 200, headers, body } = {}) {
    let payloadBody;
    if (body === undefined || body === null) payloadBody = '';
    else if (typeof body === 'string') payloadBody = body;
    else payloadBody = JSON.stringify(body);
    const res = await fetch(this.base + '/agent/respond', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', Authorization: `Bearer ${this.agentToken}` },
      body: JSON.stringify({ id, status, headers, body: payloadBody }),
      signal: this._abort.signal,
    });
    try { await res.text(); } catch { /* ignore */ }
    return res.status;
  }

  async sendEvent(turnId, type, data) {
    const res = await request(this.base, '/agent/events', { method: 'POST', agentToken: this.agentToken, body: { turnId, type, data } });
    return res;
  }

  async stop() {
    this._stopped = true;
    try { this._abort.abort(); } catch { /* ignore */ }
    try { await this._loop; } catch { /* ignore */ }
    try { await Promise.allSettled([...this._handling]); } catch { /* ignore */ }
  }
}

/**
 * Abre um stream SSE via fetch e acumula eventos/comentários (heartbeats).
 * Retorna helpers waitForEvent/waitForEvents/waitForComment/waitForEnd/close.
 */
export async function openSse(base, pathname, { token, headers = {}, signal } = {}) {
  const controller = new AbortController();
  const onOuterAbort = () => controller.abort();
  if (signal) {
    if (signal.aborted) controller.abort();
    else signal.addEventListener('abort', onOuterAbort, { once: true });
  }
  const h = { Accept: 'text/event-stream', ...headers };
  if (token !== undefined) h.Authorization = `Bearer ${token}`;
  const res = await fetch(base + pathname, { headers: h, signal: controller.signal });
  const contentType = res.headers.get('content-type') || '';
  if (!contentType.startsWith('text/event-stream')) {
    const text = await res.text();
    let json = null; try { json = JSON.parse(text); } catch { /* ignore */ }
    return {
      res, status: res.status, headers: res.headers, events: [], comments: [], json, text, closed: true,
      async waitForEvent() { throw new Error('resposta não é SSE'); },
      async waitForEvents() { throw new Error('resposta não é SSE'); },
      async waitForComment() { throw new Error('resposta não é SSE'); },
      async waitForEnd() { throw new Error('resposta não é SSE'); },
      async close() { if (signal) signal.removeEventListener('abort', onOuterAbort); },
    };
  }
  const events = [];
  const comments = [];
  const waiters = new Set();
  let ended = false;
  let error = null;
  let buf = '';
  const notify = () => { for (const wake of [...waiters]) wake(); };
  const reader = res.body.getReader();
  const decoder = new TextDecoder();
  const pump = (async () => {
    try {
      for (;;) {
        const { value, done } = await reader.read();
        if (done) break;
        buf += decoder.decode(value, { stream: true });
        let idx;
        while ((idx = buf.indexOf('\n\n')) >= 0) {
          const rawBlock = buf.slice(0, idx);
          buf = buf.slice(idx + 2);
          const lines = rawBlock.split('\n');
          const dataLines = [];
          let id = null;
          let event = 'message';
          let isComment = true;
          for (const line of lines) {
            if (line === '' || line.startsWith(':')) continue;
            isComment = false;
            const colon = line.indexOf(':');
            const field = colon < 0 ? line : line.slice(0, colon);
            let val = colon < 0 ? '' : line.slice(colon + 1);
            if (val.startsWith(' ')) val = val.slice(1);
            if (field === 'id') id = val;
            else if (field === 'event') event = val;
            else if (field === 'data') dataLines.push(val);
          }
          if (isComment) {
            for (const line of lines) if (line.startsWith(':')) comments.push(line.slice(1).trim());
          } else {
            const dataText = dataLines.join('\n');
            let data = dataText;
            try { data = JSON.parse(dataText); } catch { /* mantém texto */ }
            events.push({ id, seq: id === null ? null : Number(id), event, data, dataText });
          }
          notify();
        }
      }
      ended = true;
    } catch (err) {
      if (err?.name !== 'AbortError') error = err;
      ended = true;
    } finally {
      notify();
    }
  })();

  const state = () => ({ ended, error });
  const waitFor = (predicate, { timeout = 3000, label = 'condição SSE' } = {}) => new Promise((resolve, reject) => {
    let timer = null;
    const cleanup = () => { clearTimeout(timer); waiters.delete(onWake); };
    const check = () => {
      const hit = predicate(events, comments, state());
      if (hit) { cleanup(); resolve(hit); return true; }
      return false;
    };
    const onWake = () => {
      if (check()) return;
      if (ended) {
        cleanup();
        reject(new Error(`SSE encerrou sem ${label} (error=${error?.message ?? 'none'}; events=${events.length})`));
      }
    };
    timer = setTimeout(() => {
      cleanup();
      reject(new Error(`timeout aguardando ${label}; events=${JSON.stringify(events.map((e) => e.event))}; comments=${comments.length}`));
    }, timeout);
    waiters.add(onWake);
    check();
  });
  const api = {
    res, status: res.status, headers: res.headers, events, comments,
    get closed() { return ended; },
    waitForEvent: (predicate, opts = {}) => waitFor((evts) => evts.find(predicate), { label: 'evento', ...opts }),
    waitForEvents: (count, opts = {}) => waitFor((evts) => (evts.length >= count ? evts : null), { label: `${count} eventos`, ...opts }),
    waitForComment: (text = 'ping', opts = {}) => waitFor((evts, cmts) => (cmts.filter((c) => c.includes(text)).length > 0 ? cmts : null), { label: `heartbeat "${text}"`, ...opts }),
    waitForEnd: (opts = {}) => waitFor((evts, cmts, st) => (st.ended ? st : null), { label: 'fim do stream', ...opts }),
    async close() {
      try { controller.abort(); } catch { /* ignore */ }
      try { await reader.cancel(); } catch { /* ignore */ }
      try { await pump; } catch { /* ignore */ }
      if (signal) signal.removeEventListener('abort', onOuterAbort);
    },
  };
  return api;
}

export function parseLogLines(logs) {
  return logs.map((line) => { try { return JSON.parse(line); } catch { return { raw: line }; } });
}

export function logText(logs) {
  return logs.join('\n');
}
