// Núcleo do Zerith Gateway: HTTP/HTTPS, rotas do contrato, pareamento,
// presença/long-poll do agente, encaminhamento de comandos e SSE.
//
// Contrato: docs/mobile-protocol.md (fonte única). Decisões de compatibilidade
// e extensões estão documentadas em gateway/README.md.
import http from 'node:http';
import https from 'node:https';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import tls from 'node:tls';
import { X509Certificate } from 'node:crypto';

import { SERVICE, VERSION, PROTOCOL } from './version.mjs';
import { createLogger } from './logger.mjs';
import { DeviceStore } from './store.mjs';
import { StreamHub, StreamTerminalError, StreamCapacityError } from './streams.mjs';
import { CORS_HEADERS, securityHeadersFor, sendJson, sendEmpty, readBody } from './http.mjs';
import * as U from './util.mjs';

const TURN_EVENTS_RE = /^\/v1\/turns\/([^/]+)\/events$/;
const PAIR_CODE_EXPIRED_RETENTION_MS = 10 * 60 * 1000;
const MAX_PAIR_FAILURE_ENTRIES = 10000;

const ERR = {
  internal: { error: 'Erro interno do gateway.', code: 'internal_error' },
  gatewayStopping: { error: 'O gateway está encerrando. Tente novamente em instantes.', code: 'gateway_unavailable' },
  badRequest: (message = 'Requisição inválida.') => ({ error: message, code: 'bad_request' }),
  notFound: (message = 'Rota não encontrada.') => ({ error: message, code: 'not_found' }),
  streamNotFound: { error: 'Stream de eventos não encontrado ou expirado.', code: 'stream_not_found' },
};

/**
 * Lê e valida certificado/chave TLS (PEM). Lança Error com mensagem clara
 * (sem expor o conteúdo da chave). Retorna null se TLS não estiver configurado.
 */
export function loadTlsMaterial(config) {
  const { tlsCert, tlsKey } = config;
  if (!tlsCert) return null;
  let cert;
  let key;
  try { cert = fs.readFileSync(tlsCert); } catch (error) {
    throw new Error(`TLS: não foi possível ler o certificado ${tlsCert} (${error.code || error.message}).`);
  }
  try { key = fs.readFileSync(tlsKey); } catch (error) {
    throw new Error(`TLS: não foi possível ler a chave privada ${tlsKey} (${error.code || error.message}).`);
  }
  try { tls.createSecureContext({ cert, key }); } catch (error) {
    throw new Error(`TLS: certificado/chave inválidos ou não correspondentes (${error.message}).`);
  }
  let fingerprint256 = null;
  try { fingerprint256 = new X509Certificate(cert).fingerprint256; } catch { /* fingerprint é opcional */ }
  return { cert, key, fingerprint256 };
}

export class Gateway {
  constructor(config, { logger = null, logSink = null } = {}) {
    this.config = config;
    this.version = VERSION;
    this.service = SERVICE;
    this.logger = logger ?? createLogger({ level: config.logLevel, sink: logSink, secrets: [config.agentToken] });
    this.logger.addSecret?.(config.agentToken);
    this.publicUrl = config.publicUrl;

    this.store = null;
    this.server = null;
    this.streams = new StreamHub({
      ttlMs: config.streamTtlMs,
      gcIntervalMs: config.streamGcIntervalMs,
      heartbeatMs: config.sseHeartbeatMs,
      maxEventsPerStream: config.maxEventsPerStream,
      maxStreamBytes: config.maxStreamBytes,
      maxStreams: config.maxStreams,
      logger: this.logger,
    });

    // Agente único (agentId do config). Presença = poll em andamento ou contato
    // recente (<= agentPresenceTtlMs). lastSeenAt em ms; null = nunca visto.
    this.agent = {
      id: config.agentId,
      name: config.agentName || config.agentId,
      platform: '',
      version: '',
      lastSeenAt: null,
      poll: null,
    };
    this.wasOnline = false;

    // Comandos: fila (ainda não entregues) + map de todos os pendentes (entregues ou não).
    this.queue = [];
    this.inflight = new Map();
    // Códigos de pareamento ativos/expirados recentemente (em memória; não persistem).
    this.codes = new Map();
    // Rate-limit de falhas de pareamento por IP: Map ip -> {windowStart, count}.
    this.pairFailures = new Map();

    this.stopping = false;
    this._stopPromise = null;
    this._sweepTimer = null;
    this._tlsWatcher = null;
    this._tlsRetryTimer = null;
    this._tlsReloadPromise = null;
  }

  // ------------------------------------------------------------------ ciclo de vida

  async start() {
    if (this.server) throw new Error('gateway já iniciado');
    if (this._stopPromise) throw new Error('gateway já encerrado; crie outra instância');
    const { config } = this;

    // 1) Estado persistido (dispositivos). Falha aqui aborta o start sem sobrescrever o arquivo.
    const store = new DeviceStore({ stateFile: config.stateFile, logger: this.logger, persistDelayMs: config.statePersistDelayMs });
    await store.load();
    this.store = store;
    this.logger.info('state_loaded', { stateFile: config.stateFile, devices: store.count });

    // 2) TLS (opcional). Certificado/chave inválidos abortam o start.
    const material = this._loadTlsMaterialSync();
    const handler = (req, res) => this._dispatch(req, res);
    let server;
    if (material) {
      this.tls = { certPath: config.tlsCert, keyPath: config.tlsKey, ...material, failures: 0 };
      server = https.createServer({ cert: material.cert, key: material.key, minVersion: 'TLSv1.2' }, handler);
      this.logger.info('tls_loaded', { tlsCert: config.tlsCert, tlsKey: config.tlsKey, fingerprint256: material.fingerprint256 });
    } else {
      this.tls = null;
      server = http.createServer(handler);
    }
    server.requestTimeout = 300000;
    server.headersTimeout = 30000;
    server.keepAliveTimeout = 65000;
    this.server = server;

    // 3) Listen.
    try {
      await new Promise((resolve, reject) => {
        const onError = (error) => { server.removeListener('listening', onListening); reject(error); };
        const onListening = () => { server.removeListener('error', onError); resolve(); };
        server.once('error', onError);
        server.once('listening', onListening);
        server.listen(config.port, config.bind);
      });
    } catch (error) {
      this.server = null;
      try { server.close(); } catch { /* ignore */ }
      throw new Error(`não foi possível ouvir em ${config.bind}:${config.port} (${error.code || error.message})`);
    }
    this._attachRuntimeEvents(server);

    // 4) Timers e watcher de TLS.
    this.streams.start();
    this._sweepTimer = setInterval(() => this._sweep(), config.sweepIntervalMs);
    if (typeof this._sweepTimer.unref === 'function') this._sweepTimer.unref();
    if (material) this._startTlsWatch();

    const address = this.address();
    this.logger.info('gateway_started', {
      service: SERVICE,
      version: VERSION,
      protocol: PROTOCOL,
      bind: address?.host ?? config.bind,
      port: address?.port ?? config.port,
      publicUrl: this.publicUrl,
      tls: Boolean(material),
      agentId: config.agentId,
      stateFile: config.stateFile,
      devices: store.count,
      agentTokenSource: config.agentTokenSource,
      pairTtlSeconds: config.pairTtlSeconds,
      maxBodyBytes: config.maxBodyBytes,
      forwardTimeoutMs: config.forwardTimeoutMs,
      sseHeartbeatMs: config.sseHeartbeatMs,
      streamTtlMs: config.streamTtlMs,
      trustProxy: config.trustProxy,
    });
    return this;
  }

  async stop() {
    if (this._stopPromise) return this._stopPromise;
    this._stopPromise = this._doStop().catch((error) => {
      this.logger.error('gateway_stop_failed', { message: error?.message, stack: error?.stack });
    });
    return this._stopPromise;
  }

  async _doStop() {
    if (this.stopping) return;
    this.stopping = true;
    this.logger.info('gateway_stopping', { pendingRequests: this.inflight.size, queuedCommands: this.queue.length });
    if (this._sweepTimer) { clearInterval(this._sweepTimer); this._sweepTimer = null; }
    this._stopTlsWatch();
    this.streams.stop();

    // Requisições encaminhadas ainda pendentes recebem 503 gateway_unavailable.
    this._failAllInflight(503, 'gateway_unavailable', 'O gateway está encerrando. Tente novamente em instantes.', 'gateway_stopping');

    // Long-poll segurado recebe resposta vazia para o conector reconectar.
    const poll = this.agent.poll;
    if (poll && !poll.done) {
      poll.done = true;
      if (poll.timer) { clearTimeout(poll.timer); poll.timer = null; }
      this.agent.poll = null;
      this._sendPollCommands(poll, []);
    }

    const server = this.server;
    this.server = null;
    if (server) {
      await new Promise((resolve) => {
        let settled = false;
        let idleTimer = null;
        let forceTimer = null;
        const done = () => {
          if (settled) return;
          settled = true;
          if (idleTimer) clearTimeout(idleTimer);
          if (forceTimer) clearTimeout(forceTimer);
          resolve();
        };
        try { server.close(done); } catch { done(); }
        try { server.closeIdleConnections?.(); } catch { /* ignore */ }
        idleTimer = setTimeout(() => { try { server.closeIdleConnections?.(); } catch { /* ignore */ } }, 25);
        if (typeof idleTimer.unref === 'function') idleTimer.unref();
        forceTimer = setTimeout(() => { try { server.closeAllConnections?.(); } catch { /* ignore */ } done(); }, 1000);
        if (typeof forceTimer.unref === 'function') forceTimer.unref();
      });
    }
    if (this.store) await this.store.close();
    this.logger.info('gateway_stopped', {});
  }

  address() {
    const server = this.server;
    if (!server) return null;
    let address;
    try { address = server.address(); } catch { return null; }
    if (!address || typeof address === 'string') return null;
    return { host: address.address, port: address.port, family: address.family };
  }

  /** Ajusta a URL pública (útil em testes com porta efêmera e em proxy dinâmico). */
  setPublicUrl(url) {
    let parsed;
    try { parsed = new URL(String(url)); } catch { throw new Error('publicUrl inválida'); }
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') throw new Error('publicUrl deve usar http:// ou https://');
    this.publicUrl = parsed.origin;
    return this.publicUrl;
  }

  _attachRuntimeEvents(server) {
    server.on('error', (error) => {
      this.logger.error('server_error', { code: error?.code, message: error?.message });
    });
    server.on('clientError', (error, socket) => {
      this.logger.debug('http_client_error', { code: error?.code, message: error?.message });
      try {
        if (socket && socket.writable && !socket.destroyed) {
          // Resposta crua de erro de protocolo também leva os cabeçalhos de segurança.
          const security = Object.entries(securityHeadersFor(this.publicUrl))
            .map(([name, value]) => `${name}: ${value}\r\n`).join('');
          socket.end(`HTTP/1.1 400 Bad Request\r\nConnection: close\r\nContent-Length: 0\r\n${security}\r\n`);
        } else {
          socket?.destroy?.();
        }
      } catch { try { socket?.destroy?.(); } catch { /* ignore */ } }
    });
    server.on('tlsClientError', (error, socket) => {
      this.logger.debug('tls_client_error', { message: error?.message });
      try { socket?.destroy?.(); } catch { /* ignore */ }
    });
  }

  // ------------------------------------------------------------------ TLS / recarga de certificado

  _loadTlsMaterialSync() {
    return loadTlsMaterial(this.config);
  }

  _startTlsWatch() {
    if (!this.tls) return;
    const { tlsCert, tlsKey, tlsReloadIntervalMs } = this.config;
    this._tlsWatcher = () => { this.reloadTls('watch').catch(() => {}); };
    fs.watchFile(tlsCert, { interval: tlsReloadIntervalMs, persistent: false }, this._tlsWatcher);
    fs.watchFile(tlsKey, { interval: tlsReloadIntervalMs, persistent: false }, this._tlsWatcher);
    this.logger.info('tls_watch_started', { tlsCert, tlsKey, intervalMs: tlsReloadIntervalMs });
  }

  _stopTlsWatch() {
    if (this._tlsWatcher && this.config.tlsCert) {
      try { fs.unwatchFile(this.config.tlsCert, this._tlsWatcher); } catch { /* ignore */ }
      try { fs.unwatchFile(this.config.tlsKey, this._tlsWatcher); } catch { /* ignore */ }
    }
    this._tlsWatcher = null;
    if (this._tlsRetryTimer) { clearTimeout(this._tlsRetryTimer); this._tlsRetryTimer = null; }
  }

  /**
   * Recarrega certificado/chave dos arquivos configurados e aplica em novas
   * conexões via server.setSecureContext(). Em caso de erro (arquivo pela
   * metade, par inválido), mantém o certificado anterior e tenta de novo.
   * @returns {Promise<{ok:boolean, changed?:boolean, fingerprint256?:string|null, error?:string, failures?:number, reason?:string}>}
   */
  async reloadTls(trigger = 'manual') {
    if (!this.tls || !this.server) return { ok: false, reason: 'tls_disabled' };
    if (this._tlsReloadPromise) return this._tlsReloadPromise;
    this._tlsReloadPromise = this._doReloadTls(trigger).finally(() => { this._tlsReloadPromise = null; });
    return this._tlsReloadPromise;
  }

  async _doReloadTls(trigger) {
    const state = this.tls;
    const server = this.server;
    if (!state || !server) return { ok: false, reason: 'tls_disabled' };
    try {
      const [cert, key] = await Promise.all([fsp.readFile(state.certPath), fsp.readFile(state.keyPath)]);
      tls.createSecureContext({ cert, key }); // valida par antes de aplicar
      let fingerprint256 = null;
      try { fingerprint256 = new X509Certificate(cert).fingerprint256; } catch { /* opcional */ }
      if (this.stopping || this.server !== server) return { ok: false, reason: 'stopping' };
      server.setSecureContext({ cert, key });
      const changed = fingerprint256 !== state.fingerprint256;
      state.cert = cert;
      state.key = key;
      state.fingerprint256 = fingerprint256;
      state.failures = 0;
      if (this._tlsRetryTimer) { clearTimeout(this._tlsRetryTimer); this._tlsRetryTimer = null; }
      if (changed) this.logger.info('tls_reloaded', { trigger, fingerprint256 });
      else this.logger.debug('tls_reload_unchanged', { trigger, fingerprint256 });
      return { ok: true, changed, fingerprint256 };
    } catch (error) {
      state.failures += 1;
      const failures = state.failures;
      if (failures === 1 || failures % 12 === 0) {
        this.logger.warn('tls_reload_failed', { trigger, failures, message: error?.message, keepingPreviousCertificate: true });
      } else {
        this.logger.debug('tls_reload_failed', { trigger, failures, message: error?.message });
      }
      this._scheduleTlsRetry();
      return { ok: false, error: error?.message, failures };
    }
  }

  _scheduleTlsRetry() {
    if (this._tlsRetryTimer || this.stopping || !this.tls) return;
    this._tlsRetryTimer = setTimeout(() => {
      this._tlsRetryTimer = null;
      if (!this.stopping) this.reloadTls('retry').catch(() => {});
    }, this.config.tlsReloadIntervalMs);
    if (typeof this._tlsRetryTimer.unref === 'function') this._tlsRetryTimer.unref();
  }

  // ------------------------------------------------------------------ dispatch / acesso

  _dispatch(req, res) {
    this._handle(req, res).catch((error) => {
      this.logger.error('request_failed', { message: error?.message, stack: error?.stack });
      try {
        if (!res.headersSent && !res.writableEnded && !res.destroyed) sendJson(res, 500, ERR.internal);
        else res.destroy?.();
      } catch { /* ignore */ }
    });
  }

  async _handle(req, res) {
    const startedAt = Date.now();
    const requestId = U.randomId(8);
    const method = String(req.method || 'GET').toUpperCase();
    let url = null;
    try { url = new URL(req.url || '/', 'http://gateway.invalid'); } catch { url = null; }
    const pathname = url ? url.pathname : '/';
    const ip = U.clientIp(req, this.config.trustProxy);
    const ctx = { requestId, method, pathname, url, ip, startedAt, rawUrl: req.url || '/' };
    res.setHeader('X-Request-Id', requestId);
    // Cabeçalhos de segurança em TODAS as respostas (JSON, 204/OPTIONS, erros,
    // encaminhadas do PC e SSE): setHeader é mesclado aos headers de writeHead.
    // HSTS (Strict-Transport-Security) só quando publicUrl é https.
    for (const [name, value] of Object.entries(securityHeadersFor(this.publicUrl))) res.setHeader(name, value);
    res.on('error', () => { /* erros de socket são tratados no close */ });
    req.on('error', () => { /* idem */ });
    res.once('close', () => {
      const durationMs = Date.now() - ctx.startedAt;
      const quiet = pathname === '/healthz' || pathname === '/v1/ping' || method === 'OPTIONS';
      const fields = {
        requestId, method, path: pathname.slice(0, 160), status: res.statusCode,
        durationMs, aborted: !res.writableFinished, ip,
      };
      if (quiet) this.logger.debug('http_request', fields);
      else this.logger.info('http_request', fields);
    });
    try {
      if (this.stopping) { sendJson(res, 503, ERR.gatewayStopping, { Connection: 'close' }); return; }
      if (!url) { sendJson(res, 400, ERR.badRequest('URL inválida.')); return; }
      if (method === 'OPTIONS') { sendEmpty(res, 204, { 'Access-Control-Max-Age': '86400' }); return; }

      if (pathname === '/healthz') {
        if (method !== 'GET') { this._methodNotAllowed(res, ['GET']); return; }
        sendJson(res, 200, { ok: true, service: SERVICE, version: VERSION, time: Date.now() });
        return;
      }
      if (pathname === '/v1/ping') {
        if (method !== 'GET') { this._methodNotAllowed(res, ['GET']); return; }
        const now = Date.now();
        sendJson(res, 200, {
          ok: true, service: SERVICE, version: VERSION, protocol: PROTOCOL, time: now,
          agentOnline: this.isAgentOnline(now),
        });
        return;
      }
      if (pathname === '/v1/pair') {
        if (method !== 'POST') { this._methodNotAllowed(res, ['POST']); return; }
        await this._handlePair(req, res, ctx);
        return;
      }
      if (pathname === '/v1/pairing-codes') {
        if (method !== 'POST') { this._methodNotAllowed(res, ['POST']); return; }
        await this._handlePairingCodes(req, res, ctx);
        return;
      }
      if (pathname === '/v1/me') {
        if (method !== 'GET') { this._methodNotAllowed(res, ['GET']); return; }
        await this._handleMe(req, res, ctx);
        return;
      }
      // v1.2 — gestão de dispositivos pareados (atendida pelo gateway, nunca encaminhada).
      if (pathname === '/v1/devices') {
        if (method !== 'GET') { this._methodNotAllowed(res, ['GET']); return; }
        await this._handleDevicesList(req, res, ctx);
        return;
      }
      if (pathname === '/v1/devices/revoke-others') {
        if (method !== 'POST') { this._methodNotAllowed(res, ['POST']); return; }
        await this._handleDevicesRevokeOthers(req, res, ctx);
        return;
      }
      if (pathname.startsWith('/v1/devices/')) {
        // Namespace /v1/devices é do gateway: não encaminha nada daqui ao PC.
        const deviceMatch = /^\/v1\/devices\/([^/]+)$/.exec(pathname);
        if (!deviceMatch) { sendJson(res, 404, ERR.notFound()); return; }
        if (method !== 'DELETE') { this._methodNotAllowed(res, ['DELETE']); return; }
        await this._handleDeviceRevoke(req, res, ctx, deviceMatch[1]);
        return;
      }
      const sseMatch = TURN_EVENTS_RE.exec(pathname);
      if (sseMatch && method === 'GET') {
        await this._handleSse(req, res, ctx, sseMatch[1]);
        return;
      }
      if (pathname === '/agent/devices') {
        if (method !== 'GET') { this._methodNotAllowed(res, ['GET']); return; }
        if (!this._authAgent(req, res, ctx)) return;
        const devices = this.store.listPublicDevices(null).map(({ current: _c, ...rest }) => rest);
        sendJson(res, 200, { devices, supported: true });
        return;
      }
      if (pathname === '/agent/poll' || pathname === '/agent/respond' || pathname === '/agent/events' || pathname === '/agent/events/batch') {
        if (method !== 'POST') { this._methodNotAllowed(res, ['POST']); return; }
        if (pathname === '/agent/poll') await this._handleAgentPoll(req, res, ctx);
        else if (pathname === '/agent/respond') await this._handleAgentRespond(req, res, ctx);
        else if (pathname === '/agent/events/batch') await this._handleAgentEventsBatch(req, res, ctx);
        else await this._handleAgentEvents(req, res, ctx);
        return;
      }
      // Rotas exclusivas da API local do PC: o gateway NÃO encaminha.
      if (pathname === '/v1/health' || pathname === '/v1/pairing' || pathname === '/v1/paired-devices') {
        sendJson(res, 404, ERR.notFound('Esta rota existe apenas na API local do computador e não é encaminhada pelo gateway.'));
        return;
      }
      // Demais /v1/* → agente (PC).
      if (pathname.startsWith('/v1/')) {
        await this._handleForward(req, res, ctx);
        return;
      }
      sendJson(res, 404, ERR.notFound());
    } catch (error) {
      this.logger.error('request_failed', {
        requestId, method, path: pathname.slice(0, 160), message: error?.message, stack: error?.stack,
      });
      if (!res.headersSent && !res.writableEnded && !res.destroyed) sendJson(res, 500, ERR.internal);
      else { try { res.destroy(); } catch { /* ignore */ } }
    }
  }

  _methodNotAllowed(res, allow) {
    sendJson(res, 405, { error: 'Método não permitido para esta rota.', code: 'method_not_allowed' }, { Allow: allow.join(', ') });
  }

  _bodyFailure(req, res, read, ctx, limitBytes = this.config.maxBodyBytes) {
    const path = ctx.pathname.slice(0, 160);
    if (read.reason === 'aborted') {
      this.logger.debug('request_body_aborted', { requestId: ctx.requestId, method: ctx.method, path });
      return;
    }
    if (read.reason === 'too_large') {
      this.logger.warn('body_too_large', { requestId: ctx.requestId, method: ctx.method, path, limitBytes });
      sendJson(res, 413, {
        error: `Corpo da requisição excede o limite de ${limitBytes} bytes.`,
        code: 'payload_too_large',
      }, { Connection: 'close' });
      try { req.resume(); } catch { /* ignore */ }
      return;
    }
    if (read.reason === 'timeout') {
      this.logger.warn('body_timeout', { requestId: ctx.requestId, method: ctx.method, path, timeoutMs: this.config.bodyTimeoutMs });
      sendJson(res, 408, { error: 'Tempo esgotado ao receber o corpo da requisição.', code: 'request_timeout' }, { Connection: 'close' });
      try { req.resume(); } catch { /* ignore */ }
    }
  }

  async _readJsonObject(req, res, ctx, { allowEmpty = false, maxBytes } = {}) {
    const read = await readBody(req, { maxBytes: maxBytes ?? this.config.maxBodyBytes, timeoutMs: this.config.bodyTimeoutMs });
    if (!read.ok) { this._bodyFailure(req, res, read, ctx, maxBytes ?? this.config.maxBodyBytes); return null; }
    const text = read.buffer.toString('utf8');
    if (text.trim().length === 0) {
      if (allowEmpty) return {};
      sendJson(res, 400, ERR.badRequest('Corpo JSON obrigatório.'));
      return null;
    }
    let value;
    try { value = JSON.parse(text); } catch {
      sendJson(res, 400, ERR.badRequest('JSON inválido no corpo da requisição.'));
      return null;
    }
    if (!U.isPlainObject(value)) {
      sendJson(res, 400, ERR.badRequest('O corpo da requisição deve ser um objeto JSON.'));
      return null;
    }
    return value;
  }

  // ------------------------------------------------------------------ autenticação

  _authAgent(req, res, ctx) {
    const token = U.parseBearer(req.headers.authorization);
    if (!token || !U.safeEqualSecrets(token, this.config.agentToken)) {
      this.logger.warn('auth_failed', { requestId: ctx.requestId, scope: 'agent', method: ctx.method, path: ctx.pathname.slice(0, 160), ip: ctx.ip });
      sendJson(res, 401, { error: 'Token do agente inválido ou ausente. Envie Authorization: Bearer <agentToken>.', code: 'unauthorized' });
      try { req.resume(); } catch { /* drena corpo não lido para não sujar keep-alive */ }
      return false;
    }
    return true;
  }

  _authDevice(req, res, ctx) {
    const token = U.parseBearer(req.headers.authorization);
    const device = token ? this.store.findDeviceByToken(token) : null;
    if (!device) {
      this.logger.warn('auth_failed', { requestId: ctx.requestId, scope: 'device', method: ctx.method, path: ctx.pathname.slice(0, 160), ip: ctx.ip });
      sendJson(res, 401, { error: 'Token do dispositivo inválido ou ausente. Pareie o aplicativo novamente.', code: 'unauthorized' });
      try { req.resume(); } catch { /* idem */ }
      return null;
    }
    ctx.deviceId = device.id;
    this.store.touchDevice(device.id, Date.now());
    return device;
  }

  // ------------------------------------------------------------------ presença do agente

  isAgentOnline(now = Date.now()) {
    const agent = this.agent;
    if (agent.poll && !agent.poll.done) return true;
    return agent.lastSeenAt !== null && now - agent.lastSeenAt <= this.config.agentPresenceTtlMs;
  }

  _refreshPresence(now = Date.now()) {
    const online = this.isAgentOnline(now);
    if (online === this.wasOnline) return online;
    this.wasOnline = online;
    if (online) {
      this.logger.info('agent_online', {
        agentId: this.agent.id, name: this.agent.name, platform: this.agent.platform || null, version: this.agent.version || null,
      });
    } else {
      this.logger.warn('agent_offline', { agentId: this.agent.id, pendingRequests: this.inflight.size });
      this._failAllInflight(502, 'agent_offline', 'O computador ficou offline durante a solicitação. Verifique o Zerith no PC e tente novamente.', 'agent_lost');
    }
    return online;
  }

  _touchAgent(now = Date.now()) {
    this.agent.lastSeenAt = now;
    this._refreshPresence(now);
  }

  _updateAgentInfo(info) {
    if (!U.isPlainObject(info)) return;
    const agent = this.agent;
    if (info.name !== undefined) {
      const name = U.sanitizeText(info.name, { max: 64, fallback: '' });
      if (name) agent.name = name;
    }
    if (info.platform !== undefined) {
      const platform = U.sanitizeAgentPlatform(info.platform);
      if (platform) agent.platform = platform;
    }
    if (info.version !== undefined) {
      const version = U.sanitizeText(info.version, { max: 32, fallback: '' });
      if (version) agent.version = version;
    }
  }

  _agentPublic(now = Date.now()) {
    const agent = this.agent;
    return {
      id: agent.id,
      name: agent.name || this.config.agentName || this.config.agentId,
      platform: agent.platform || '',
      version: agent.version || '',
      online: this.isAgentOnline(now),
    };
  }

  _sweep() {
    if (this.stopping) return;
    try {
      const now = Date.now();
      this._refreshPresence(now);
      this._pruneCodes(now);
      this._prunePairLimits(now);
    } catch (error) {
      this.logger.error('sweep_failed', { message: error?.message, stack: error?.stack });
    }
  }

  // ------------------------------------------------------------------ pareamento

  _pairFailureState(ip, now) {
    const state = this.pairFailures.get(ip);
    if (!state) return null;
    if (now - state.windowStart >= this.config.pairRateLimitWindowMs) {
      this.pairFailures.delete(ip);
      return null;
    }
    return state;
  }

  _pairRateLimited(ip, now) {
    const state = this._pairFailureState(ip, now);
    if (!state || state.count < this.config.pairRateLimitMax) return { limited: false };
    const remainingMs = Math.max(0, state.windowStart + this.config.pairRateLimitWindowMs - now);
    return { limited: true, retryAfterSec: Math.max(1, Math.ceil(remainingMs / 1000)), remainingMs };
  }

  _recordPairFailure(ip, now) {
    let state = this._pairFailureState(ip, now);
    if (!state) {
      state = { windowStart: now, count: 0 };
      this.pairFailures.set(ip, state);
      while (this.pairFailures.size > MAX_PAIR_FAILURE_ENTRIES) {
        const oldest = this.pairFailures.keys().next().value;
        this.pairFailures.delete(oldest);
      }
    }
    state.count += 1;
    return state;
  }

  _prunePairLimits(now) {
    for (const [ip, state] of [...this.pairFailures]) {
      if (now - state.windowStart >= this.config.pairRateLimitWindowMs) this.pairFailures.delete(ip);
    }
  }

  _sendRateLimited(res, ctx, limited) {
    this.logger.warn('pair_rate_limited', { requestId: ctx.requestId, ip: ctx.ip, retryAfterSec: limited.retryAfterSec });
    sendJson(res, 429, { error: 'Muitas tentativas de pareamento. Aguarde um pouco e tente novamente.', code: 'rate_limited' }, { 'Retry-After': String(limited.retryAfterSec) });
  }

  _pairFail(ctx, now, status, code, message, reason) {
    this._recordPairFailure(ctx.ip, now);
    this.logger.warn('pair_failed', { requestId: ctx.requestId, ip: ctx.ip, reason, status });
    sendJson(ctx.res, status, { error: message, code });
  }

  async _handlePair(req, res, ctx) {
    // Rate-limit antes de ler o corpo: IP bloqueado nem chega a validar código.
    const early = this._pairRateLimited(ctx.ip, Date.now());
    if (early.limited) {
      this._sendRateLimited(res, ctx, early);
      try { req.resume(); } catch { /* drena corpo não lido */ }
      return;
    }

    const body = await this._readJsonObject(req, res, ctx);
    if (!body) return;
    const now = Date.now();
    const limited = this._pairRateLimited(ctx.ip, now);
    if (limited.limited) { this._sendRateLimited(res, ctx, limited); return; }

    if (typeof body.code !== 'string' || body.code.trim().length === 0) {
      sendJson(res, 400, ERR.badRequest('Informe o código de pareamento.'));
      return;
    }
    const raw = U.normalizePairCode(body.code);
    if (!raw) {
      this._pairFail({ ...ctx, res }, now, 401, 'pair_invalid', 'Código de pareamento inválido.', 'invalid_format');
      return;
    }
    const record = this.codes.get(raw);
    if (!record || record.agentId !== this.config.agentId || record.evictedAt || record.usedAt) {
      this._pairFail({ ...ctx, res }, now, 401, 'pair_invalid', 'Código de pareamento inválido ou já utilizado.', 'unknown_or_used');
      return;
    }
    if (now >= record.expiresAt) {
      this._pairFail({ ...ctx, res }, now, 410, 'pair_expired', 'Código de pareamento expirado. Gere um novo código no computador.', 'expired');
      return;
    }
    // Limite de dispositivos pareados (32 por padrão): com o limite cheio o
    // código NÃO é consumido, não conta como falha de rate-limit e o cliente
    // recebe 409 too_many_devices (revogue algum e tente de novo com o mesmo código).
    if (this.store.count >= this.config.maxDevices) {
      this.logger.warn('pair_rejected_device_limit', { requestId: ctx.requestId, count: this.store.count, maxDevices: this.config.maxDevices });
      sendJson(res, 409, {
        error: `Limite de ${this.config.maxDevices} dispositivos pareados atingido. Revogue algum dispositivo antes de parear outro.`,
        code: 'too_many_devices',
      });
      return;
    }

    // Consome o código de forma síncrona ANTES de qualquer await (uso único
    // mesmo com pareamentos concorrentes). Persistência falhou → devolve o código.
    record.usedAt = now;
    const name = U.sanitizeDeviceName(body.deviceName);
    const platform = U.sanitizePlatform(body.platform);
    const deviceToken = U.randomToken(32);
    const device = {
      id: `dev_${U.randomId(12)}`,
      name,
      platform,
      createdAt: now,
      lastSeenAt: now,
      tokenHash: U.sha256Hex(deviceToken),
    };
    try {
      // O store recheca o limite de forma atômica (protege contra pareamentos
      // concorrentes que passariam pela checagem acima ao mesmo tempo).
      await this.store.addDevice(device, { maxDevices: this.config.maxDevices });
    } catch (error) {
      record.usedAt = null;
      if (error?.code === 'too_many_devices') {
        this.logger.warn('pair_rejected_device_limit', { requestId: ctx.requestId, count: this.store.count, maxDevices: this.config.maxDevices });
        sendJson(res, 409, {
          error: `Limite de ${this.config.maxDevices} dispositivos pareados atingido. Revogue algum dispositivo antes de parear outro.`,
          code: 'too_many_devices',
        });
        return;
      }
      this.logger.error('state_save_failed', { requestId: ctx.requestId, message: error?.message });
      sendJson(res, 500, { error: 'Não foi possível salvar o dispositivo no gateway. Tente novamente.', code: 'internal_error' });
      return;
    }
    this.codes.delete(raw);
    this.logger.removeSecret(record.formatted);
    this.logger.removeSecret(raw);
    const now2 = Date.now();
    this.logger.info('pair_success', {
      requestId: ctx.requestId, deviceId: device.id, deviceName: device.name, platform: device.platform,
      agentId: this.config.agentId, agentOnline: this.isAgentOnline(now2),
    });
    sendJson(res, 200, {
      deviceToken,
      device: { id: device.id, name: device.name, platform: device.platform, createdAt: device.createdAt },
      agent: this._agentPublic(now2),
      gateway: { url: this.publicUrl },
    });
  }

  _activeCodes(agentId, now) {
    return [...this.codes.values()]
      .filter((record) => record.agentId === agentId && !record.usedAt && !record.evictedAt && record.expiresAt > now)
      .sort((a, b) => a.createdAt - b.createdAt);
  }

  _createPairingCode(now) {
    const agentId = this.config.agentId;
    const active = this._activeCodes(agentId, now);
    while (active.length >= this.config.maxActivePairingCodes) {
      const oldest = active.shift();
      oldest.evictedAt = now;
      this.codes.delete(oldest.raw);
      this.logger.removeSecret(oldest.formatted);
      this.logger.removeSecret(oldest.raw);
      this.logger.info('pairing_code_evicted', { agentId, maxActiveCodes: this.config.maxActivePairingCodes });
    }
    let raw = null;
    for (let attempt = 0; attempt < 32; attempt += 1) {
      const candidate = U.generatePairCodeRaw();
      if (!this.codes.has(candidate)) { raw = candidate; break; }
    }
    if (!raw) throw new Error('não foi possível gerar um código de pareamento único');
    const formatted = U.formatPairCode(raw);
    const ttlMs = Math.round(this.config.pairTtlSeconds * 1000);
    const expiresAt = now + ttlMs;
    const record = { raw, formatted, agentId, createdAt: now, expiresAt, usedAt: null, evictedAt: null };
    this.codes.set(raw, record);
    this.logger.addSecret(formatted);
    this.logger.addSecret(raw);
    return { code: formatted, expiresAt, expiresIn: this.config.pairTtlSeconds, gatewayUrl: this.publicUrl };
  }

  _pruneCodes(now) {
    for (const [raw, record] of [...this.codes]) {
      if (record.usedAt || record.evictedAt) {
        // usados/evictos são removidos na hora; limpeza defensiva
        this.codes.delete(raw);
        this.logger.removeSecret(record.formatted);
        this.logger.removeSecret(raw);
      } else if (record.expiresAt + PAIR_CODE_EXPIRED_RETENTION_MS <= now) {
        if (now - record.expiresAt > 1.5 * PAIR_CODE_EXPIRED_RETENTION_MS) {
          this.logger.debug('pairing_code_purged', { agentId: record.agentId, expiredForMs: now - record.expiresAt });
        }
        this.codes.delete(raw);
        this.logger.removeSecret(record.formatted);
        this.logger.removeSecret(raw);
      }
    }
  }

  async _handlePairingCodes(req, res, ctx) {
    if (!this._authAgent(req, res, ctx)) return;
    const body = await this._readJsonObject(req, res, ctx, { allowEmpty: true });
    if (!body) return;
    // Observação: esta chamada NÃO altera a presença do agente; presença é
    // definida apenas pelo conector (/agent/poll, /agent/respond, /agent/events).
    const now = Date.now();
    const result = this._createPairingCode(now);
    this.logger.info('pairing_code_created', {
      requestId: ctx.requestId, agentId: this.config.agentId, expiresAt: result.expiresAt,
      activeCodes: this._activeCodes(this.config.agentId, now).length,
    });
    sendJson(res, 200, result);
  }

  async _handleMe(req, res, ctx) {
    const device = this._authDevice(req, res, ctx);
    if (!device) return;
    const now = Date.now();
    const agentPublic = this._agentPublic(now);
    sendJson(res, 200, {
      device: { id: device.id, name: device.name, platform: device.platform, createdAt: device.createdAt },
      agent: { ...agentPublic, lastSeenAt: this.agent.lastSeenAt },
      gateway: { url: this.publicUrl, version: VERSION, time: now },
    });
  }

  // ------------------------------------------------------------------ dispositivos pareados (v1.2)

  /** GET /v1/devices — lista sem hashes/tokens; atual primeiro, depois lastSeenAt desc. */
  async _handleDevicesList(req, res, ctx) {
    const device = this._authDevice(req, res, ctx);
    if (!device) return;
    // _authDevice já atualizou lastSeenAt do atual em memória (persistência debounced).
    const devices = this.store.listPublicDevices(device.id);
    this.logger.debug('devices_listed', { requestId: ctx.requestId, actorDeviceId: device.id, count: devices.length });
    sendJson(res, 200, { devices, currentDeviceId: device.id });
  }

  /**
   * DELETE /v1/devices/:id — revoga o dispositivo alvo. O ator é sempre o
   * dispositivo do Bearer (nunca "em nome de outro"); qualquer dispositivo
   * pareado pode revogar outro ou a si mesmo. `revokedCurrent` é true somente
   * quando o alvo é o próprio ator. A remoção é persistida antes de responder;
   * falha de disco → rollback em memória + 500.
   */
  async _handleDeviceRevoke(req, res, ctx, rawId) {
    const device = this._authDevice(req, res, ctx);
    if (!device) return;
    try { req.resume(); } catch { /* drena corpo não lido, se houver */ }
    let id = null;
    try { id = decodeURIComponent(rawId); } catch { id = null; }
    if (!id) { sendJson(res, 404, ERR.notFound('Dispositivo não encontrado.')); return; }
    let removed;
    try {
      removed = await this.store.removeDevice(id);
    } catch (error) {
      this.logger.error('state_save_failed', { requestId: ctx.requestId, message: error?.message });
      sendJson(res, 500, { error: 'Não foi possível salvar o estado do gateway. Tente novamente.', code: 'internal_error' });
      return;
    }
    if (!removed) {
      this.logger.debug('device_revoke_not_found', { requestId: ctx.requestId, actorDeviceId: device.id, targetId: id.slice(0, 128) });
      sendJson(res, 404, ERR.notFound('Dispositivo não encontrado.'));
      return;
    }
    const revokedCurrent = removed.id === device.id;
    this.logger.info('device_revoked', {
      requestId: ctx.requestId, actorDeviceId: device.id, deviceId: removed.id, revokedCurrent,
    });
    sendJson(res, 200, { ok: true, revokedCurrent });
  }

  /** POST /v1/devices/revoke-others — remove todos exceto o dispositivo atual. */
  async _handleDevicesRevokeOthers(req, res, ctx) {
    const device = this._authDevice(req, res, ctx);
    if (!device) return;
    try { req.resume(); } catch { /* corpo é ignorado */ }
    let removed;
    try {
      removed = await this.store.removeOtherDevices(device.id);
    } catch (error) {
      this.logger.error('state_save_failed', { requestId: ctx.requestId, message: error?.message });
      sendJson(res, 500, { error: 'Não foi possível salvar o estado do gateway. Tente novamente.', code: 'internal_error' });
      return;
    }
    this.logger.info('device_revoked_others', { requestId: ctx.requestId, actorDeviceId: device.id, count: removed.length });
    sendJson(res, 200, { ok: true, revoked: removed.length });
  }

  // ------------------------------------------------------------------ agente: long-poll / respond / events

  _safePath(commandPath) {
    return String(commandPath || '').split('?')[0].slice(0, 160);
  }

  _collectForwardHeaders(incoming) {
    const out = {};
    let count = 0;
    for (const name of ['content-type', 'accept']) {
      const value = incoming[name];
      if (typeof value === 'string' && value.length > 0) {
        const clean = U.cleanHeaderValue(value, 1024);
        if (clean !== null) { out[name] = clean; count += 1; }
      }
    }
    for (const [name, value] of Object.entries(incoming)) {
      if (!name.startsWith('x-zerith-')) continue;
      if (count >= 40) break;
      if (typeof value !== 'string') continue;
      const clean = U.cleanHeaderValue(value, 2048);
      if (clean !== null) { out[name] = clean; count += 1; }
    }
    return out;
  }

  _takeQueuedCommands(poll) {
    const commands = this.queue.splice(0, this.queue.length);
    const now = Date.now();
    for (const command of commands) {
      command.state = 'delivered';
      command.deliveredAt = now;
      command.deliveryPoll = poll;
    }
    this.agent.lastSeenAt = now;
    return commands;
  }

  _requeueFromPoll(poll, commands) {
    const requeued = [];
    for (const command of commands) {
      if (this.inflight.get(command.id) === command && command.state === 'delivered' && command.deliveryPoll === poll) {
        command.state = 'queued';
        command.deliveryPoll = null;
        command.deliveredAt = null;
        requeued.push(command);
      }
    }
    if (requeued.length > 0) this.queue = requeued.concat(this.queue);
    return requeued.length;
  }

  _sendPollCommands(poll, commands) {
    const res = poll.res;
    const payload = {
      commands: commands.map((c) => ({ id: c.id, method: c.method, path: c.path, headers: c.headers, body: c.body })),
      serverTime: Date.now(),
    };
    if (!res || res.writableEnded || res.destroyed) {
      const requeued = this._requeueFromPoll(poll, commands);
      if (requeued > 0) this.logger.warn('agent_poll_delivery_failed', { requestId: poll.requestId, commands: requeued, reason: 'response_unavailable' });
      return;
    }
    // Se a conexão cair antes de a resposta do poll ser flushada, devolve os
    // comandos à fila (eles ainda não chegaram ao PC) para o próximo poll.
    res.once('close', () => {
      if (res.writableFinished) return;
      const requeued = this._requeueFromPoll(poll, commands);
      if (requeued > 0) {
        this.logger.warn('agent_poll_delivery_failed', { requestId: poll.requestId, commands: requeued, reason: 'connection_closed_before_flush' });
        this._deliverToPoll();
      }
    });
    sendJson(res, 200, payload);
  }

  _deliverToPoll() {
    const poll = this.agent.poll;
    if (!poll || poll.done || this.queue.length === 0) return;
    poll.done = true;
    if (poll.timer) { clearTimeout(poll.timer); poll.timer = null; }
    this.agent.poll = null;
    const commands = this._takeQueuedCommands(poll);
    this.logger.debug('agent_commands_delivered', { requestId: poll.requestId, count: commands.length, via: 'held_poll' });
    this._sendPollCommands(poll, commands);
  }

  async _handleAgentPoll(req, res, ctx) {
    if (!this._authAgent(req, res, ctx)) return;
    this._touchAgent(Date.now());
    const body = await this._readJsonObject(req, res, ctx, { allowEmpty: true });
    if (!body) return;
    const now = Date.now();
    this._updateAgentInfo(body.agent);
    const waitMs = U.clampInteger(body.waitMs, 0, this.config.agentPollMaxMs, this.config.agentPollMaxMs);

    // Um novo poll substitui o anterior (agente reconectou/abriu outro poll):
    // o antigo recebe lista vazia e o novo segue vivo. Presença não oscila.
    const previous = this.agent.poll;
    if (previous && !previous.done) {
      previous.done = true;
      if (previous.timer) { clearTimeout(previous.timer); previous.timer = null; }
      this.agent.poll = null;
      this.logger.debug('agent_poll_replaced', { requestId: ctx.requestId, previousRequestId: previous.requestId });
      this._sendPollCommands(previous, []);
    }

    this.agent.lastSeenAt = now;
    this._refreshPresence(now);

    if (this.queue.length > 0) {
      const poll = { requestId: ctx.requestId, res, waitMs: 0, startedAt: now, done: false, timer: null };
      const commands = this._takeQueuedCommands(poll);
      this.logger.debug('agent_commands_delivered', { requestId: ctx.requestId, count: commands.length, via: 'immediate_poll' });
      this._sendPollCommands(poll, commands);
      return;
    }
    if (waitMs === 0) {
      this._sendPollCommands({ requestId: ctx.requestId, res, waitMs: 0, startedAt: now, done: false, timer: null }, []);
      return;
    }

    const poll = { requestId: ctx.requestId, res, waitMs, startedAt: now, done: false, timer: null };
    poll.timer = setTimeout(() => {
      if (poll.done) return;
      poll.done = true;
      if (poll.timer) { clearTimeout(poll.timer); poll.timer = null; }
      if (this.agent.poll === poll) this.agent.poll = null;
      const t = Date.now();
      this.agent.lastSeenAt = t; // poll concluiu normalmente: contato recente
      this.logger.debug('agent_poll_idle', { requestId: ctx.requestId, waitMs });
      this._sendPollCommands(poll, []);
      this._refreshPresence(t);
    }, waitMs);
    if (typeof poll.timer.unref === 'function') poll.timer.unref();
    this.agent.poll = poll;
    res.once('close', () => {
      if (poll.done) return;
      poll.done = true;
      if (poll.timer) { clearTimeout(poll.timer); poll.timer = null; }
      if (this.agent.poll === poll) this.agent.poll = null;
      this.logger.debug('agent_poll_aborted', { requestId: ctx.requestId, waitedMs: Date.now() - now });
    });
  }

  _sanitizeResponseHeaders(raw) {
    const out = {};
    if (!U.isPlainObject(raw)) return out;
    const allowed = new Map([
      ['content-type', 'Content-Type'],
      ['cache-control', 'Cache-Control'],
      ['etag', 'ETag'],
      ['last-modified', 'Last-Modified'],
      ['retry-after', 'Retry-After'],
      ['location', 'Location'],
    ]);
    let count = 0;
    for (const [rawName, rawValue] of Object.entries(raw)) {
      if (count >= 32) break;
      const name = String(rawName).toLowerCase();
      let target = allowed.get(name);
      if (!target && name.startsWith('x-zerith-') && /^x-zerith-[a-z0-9-]{1,48}$/.test(name)) target = name;
      if (!target) continue;
      const value = typeof rawValue === 'number' ? String(rawValue) : rawValue;
      if (typeof value !== 'string') continue;
      const clean = U.cleanHeaderValue(value, 2048);
      if (clean === null) continue;
      out[target] = clean;
      count += 1;
    }
    return out;
  }

  _removeFromQueue(entry) {
    const index = this.queue.indexOf(entry);
    if (index >= 0) this.queue.splice(index, 1);
  }

  _completeEntry(entry, response) {
    if (!entry || entry.state === 'done') return;
    entry.state = 'done';
    if (entry.timer) { clearTimeout(entry.timer); entry.timer = null; }
    this._removeFromQueue(entry);
    this.inflight.delete(entry.id);
    const res = entry.res;
    entry.res = null;
    if (!res || res.writableEnded || res.destroyed) {
      this.logger.debug('forward_response_discarded', { requestId: entry.requestId, commandId: entry.id, reason: 'client_gone' });
      return;
    }
    this._writeForwardResponse(res, entry, response);
  }

  _writeForwardResponse(res, entry, response) {
    const status = response.status;
    const headers = { ...CORS_HEADERS, ...response.headers, 'X-Request-Id': entry.requestId, 'X-Content-Type-Options': 'nosniff' };
    const noBody = entry.method === 'HEAD' || status === 204 || status === 304;
    let buf = null;
    if (!noBody) {
      buf = Buffer.from(typeof response.body === 'string' ? response.body : '', 'utf8');
      if (!headers['Content-Type'] && buf.length > 0) headers['Content-Type'] = 'application/json; charset=utf-8';
      if (!headers['Cache-Control'] && status < 400) headers['Cache-Control'] = 'no-store';
      headers['Content-Length'] = String(buf.length);
    } else {
      delete headers['Content-Length'];
      delete headers['Transfer-Encoding'];
      if (status === 204 || status === 304) delete headers['Content-Type'];
    }
    try {
      res.writeHead(status, headers);
      if (noBody) res.end();
      else res.end(buf);
    } catch (error) {
      this.logger.debug('forward_write_failed', { requestId: entry.requestId, commandId: entry.id, message: error?.message });
      return;
    }
    this.logger.info('forward_complete', {
      requestId: entry.requestId, commandId: entry.id, deviceId: entry.deviceId ?? null,
      method: entry.method, path: this._safePath(entry.path), status,
      durationMs: Date.now() - entry.createdAt, bodyBytes: buf ? buf.length : 0,
    });
  }

  _failEntry(entry, status, code, message, reason) {
    if (!entry || entry.state === 'done') return;
    entry.state = 'done';
    if (entry.timer) { clearTimeout(entry.timer); entry.timer = null; }
    this._removeFromQueue(entry);
    this.inflight.delete(entry.id);
    const res = entry.res;
    entry.res = null;
    this.logger.warn('forward_failed', {
      requestId: entry.requestId, commandId: entry.id, method: entry.method, path: this._safePath(entry.path),
      status, code, reason, durationMs: Date.now() - entry.createdAt, clientGone: !res,
    });
    if (res && !res.writableEnded && !res.destroyed) sendJson(res, status, { error: message, code });
  }

  _failAllInflight(status, code, message, reason) {
    for (const entry of [...this.inflight.values()]) this._failEntry(entry, status, code, message, reason);
    // Defensivo: a fila só contém entradas do map.
    this.queue = this.queue.filter((entry) => this.inflight.get(entry.id) === entry);
  }

  _cancelEntryOnClientGone(entry) {
    if (!entry || entry.state === 'done' || entry.clientGone) return;
    entry.clientGone = true;
    entry.res = null;
    if (entry.state === 'queued') {
      // Ainda não chegou ao PC: cancela de vez (nenhum efeito colateral executado).
      const queued = entry.state;
      entry.state = 'done';
      if (entry.timer) { clearTimeout(entry.timer); entry.timer = null; }
      this._removeFromQueue(entry);
      this.inflight.delete(entry.id);
      this.logger.info('command_cancelled', { requestId: entry.requestId, commandId: entry.id, previousState: queued, reason: 'client_gone_before_delivery' });
    } else {
      // Já entregue ao PC: mantém no map até respond/timeout/offline; a resposta é descartada.
      this.logger.debug('client_gone_while_agent_processing', { requestId: entry.requestId, commandId: entry.id });
    }
  }

  async _handleForward(req, res, ctx) {
    const device = this._authDevice(req, res, ctx);
    if (!device) return; // _authDevice já respondeu 401
    const forwardPath = this._forwardPath(ctx);
    if (!forwardPath) { sendJson(res, 400, ERR.badRequest('Caminho inválido para encaminhamento.')); return; }
    const read = await readBody(req, { maxBytes: this.config.maxBodyBytes, timeoutMs: this.config.bodyTimeoutMs });
    if (!read.ok) { this._bodyFailure(req, res, read, ctx); return; }
    const now = Date.now();
    if (!this.isAgentOnline(now)) {
      this.logger.info('forward_rejected_offline', { requestId: ctx.requestId, deviceId: device.id, method: ctx.method, path: this._safePath(forwardPath) });
      sendJson(res, 503, { error: 'O computador está offline. Abra o Zerith no PC e verifique a conexão.', code: 'agent_offline' });
      return;
    }
    const entry = {
      id: `cmd_${U.randomId(12)}`,
      requestId: ctx.requestId,
      deviceId: device.id,
      method: ctx.method,
      path: forwardPath,
      headers: this._collectForwardHeaders(req.headers),
      body: read.buffer.length > 0 ? read.buffer.toString('utf8') : '',
      state: 'queued',
      res,
      createdAt: now,
      deliveredAt: null,
      deliveryPoll: null,
      timer: null,
      clientGone: false,
    };
    this.inflight.set(entry.id, entry);
    this.queue.push(entry);
    entry.timer = setTimeout(() => {
      const current = this.inflight.get(entry.id);
      if (!current || current.state === 'done') return;
      this._failEntry(current, 504, 'agent_timeout', 'O computador não respondeu a tempo. Tente novamente.', 'timeout');
    }, this.config.forwardTimeoutMs);
    if (typeof entry.timer.unref === 'function') entry.timer.unref();
    res.once('close', () => {
      if (res.writableFinished) return;
      this._cancelEntryOnClientGone(entry);
    });
    this.logger.debug('forward_enqueued', {
      requestId: ctx.requestId, commandId: entry.id, deviceId: device.id, method: entry.method,
      path: this._safePath(entry.path), bodyBytes: read.buffer.length,
    });
    this._deliverToPoll();
  }

  _forwardPath(ctx) {
    const raw = ctx.rawUrl || '';
    let forwardPath = raw.startsWith('/') ? raw : `${ctx.url.pathname}${ctx.url.search}`;
    const hashIndex = forwardPath.indexOf('#');
    if (hashIndex >= 0) forwardPath = forwardPath.slice(0, hashIndex);
    if (!forwardPath.startsWith('/v1/')) return null;
    return forwardPath;
  }

  async _handleAgentRespond(req, res, ctx) {
    if (!this._authAgent(req, res, ctx)) return;
    this._touchAgent(Date.now());
    // O envelope de respond carrega a resposta do PC; por padrão usa maxBodyBytes,
    // mas pode ter limite próprio (maxAgentRespondBytes) para respostas grandes.
    const body = await this._readJsonObject(req, res, ctx, { maxBytes: this.config.maxAgentRespondBytes });
    if (!body) return;
    if (typeof body.id !== 'string' || body.id.length === 0 || body.id.length > 128) {
      sendJson(res, 400, ERR.badRequest('Campo "id" é obrigatório.'));
      return;
    }
    const entry = this.inflight.get(body.id);
    if (!entry || entry.state === 'done') {
      // Resposta desconhecida/expirada/duplicada: idempotente, sempre 204.
      this.logger.debug('agent_respond_unknown', { requestId: ctx.requestId, commandId: body.id.slice(0, 64) });
      sendEmpty(res, 204);
      return;
    }
    if (!Number.isInteger(body.status) || body.status < 200 || body.status > 599) {
      this.logger.warn('agent_respond_invalid', { requestId: ctx.requestId, commandId: entry.id, reason: 'invalid_status' });
      sendJson(res, 400, ERR.badRequest('Campo "status" deve ser um inteiro entre 200 e 599.'));
      return;
    }
    const headers = this._sanitizeResponseHeaders(body.headers);
    let outBody = '';
    if (typeof body.body === 'string') outBody = body.body;
    else if (body.body === undefined || body.body === null) outBody = '';
    else { try { outBody = JSON.stringify(body.body); } catch { outBody = ''; } }
    this._completeEntry(entry, { status: body.status, headers, body: outBody });
    sendEmpty(res, 204);
  }

  async _handleAgentEvents(req, res, ctx) {
    if (!this._authAgent(req, res, ctx)) return;
    this._touchAgent(Date.now());
    const body = await this._readJsonObject(req, res, ctx);
    if (!body) return;
    if (!U.isValidTurnId(body.turnId)) { sendJson(res, 400, ERR.badRequest('Campo "turnId" inválido.')); return; }
    if (!U.isValidEventType(body.type)) { sendJson(res, 400, ERR.badRequest('Campo "type" inválido.')); return; }
    const data = body.data === undefined ? null : body.data;
    let result;
    try {
      result = this.streams.append(body.turnId, body.type, data);
    } catch (error) {
      if (error instanceof StreamTerminalError || error?.code === 'turn_already_terminal') {
        this.logger.debug('event_rejected_terminal', { requestId: ctx.requestId, turnId: body.turnId, type: body.type });
        sendJson(res, 409, { error: 'Este turno já foi finalizado.', code: 'turn_already_terminal' });
        return;
      }
      if (error instanceof StreamCapacityError || error?.code === 'stream_capacity') {
        this.logger.warn('stream_capacity_exhausted', { requestId: ctx.requestId, maxStreams: this.streams.maxStreams });
        sendJson(res, 503, { error: 'O gateway está temporariamente sem capacidade para novos turnos. Tente novamente.', code: 'gateway_unavailable' }, { 'Retry-After': '1' });
        return;
      }
      throw error;
    }
    if (result.terminal) {
      this.logger.info('turn_terminal', { requestId: ctx.requestId, turnId: body.turnId, type: body.type, seq: result.seq });
    } else {
      this.logger.debug('event_stored', { requestId: ctx.requestId, turnId: body.turnId, type: body.type, seq: result.seq });
    }
    sendJson(res, 202, { ok: true, seq: result.seq });
  }

  /**
   * POST /agent/events/batch — recebe `{ events: [{ turnId, type, data }, ...] }`
   * e aplica em ordem, devolvendo `{ ok:true, count, results:[{seq,terminal}] }`.
   * Reduz dezenas de POSTs por turno a um único round-trip do conector.
   */
  async _handleAgentEventsBatch(req, res, ctx) {
    if (!this._authAgent(req, res, ctx)) return;
    this._touchAgent(Date.now());
    const body = await this._readJsonObject(req, res, ctx);
    if (!body) return;
    const events = body.events;
    if (!Array.isArray(events) || events.length === 0 || events.length > 128) {
      sendJson(res, 400, ERR.badRequest('Campo "events" deve ser um array com 1 a 128 eventos.'));
      return;
    }
    for (const item of events) {
      if (!item || typeof item !== 'object' || !U.isValidTurnId(item.turnId) || !U.isValidEventType(item.type)) {
        sendJson(res, 400, ERR.badRequest('Evento do lote com "turnId"/"type" inválido.'));
        return;
      }
    }
    const results = [];
    for (const item of events) {
      const data = item.data === undefined ? null : item.data;
      let result;
      try {
        result = this.streams.append(item.turnId, item.type, data);
      } catch (error) {
        if (error instanceof StreamTerminalError || error?.code === 'turn_already_terminal') {
          sendJson(res, 409, {
            error: 'Este turno já foi finalizado.',
            code: 'turn_already_terminal',
            index: results.length,
          });
          return;
        }
        if (error instanceof StreamCapacityError || error?.code === 'stream_capacity') {
          sendJson(res, 503, {
            error: 'O gateway está temporariamente sem capacidade para novos turnos. Tente novamente.',
            code: 'gateway_unavailable',
          }, { 'Retry-After': '1' });
          return;
        }
        throw error;
      }
      results.push({ seq: result.seq, terminal: result.terminal });
      if (result.terminal) {
        this.logger.info('turn_terminal', { requestId: ctx.requestId, turnId: item.turnId, type: item.type, seq: result.seq });
      }
    }
    sendJson(res, 202, { ok: true, count: results.length, results });
  }

  // ------------------------------------------------------------------ SSE

  async _handleSse(req, res, ctx, rawTurnId) {
    const device = this._authDevice(req, res, ctx);
    if (!device) return;
    const url = ctx.url;

    let turnId;
    try { turnId = decodeURIComponent(rawTurnId); } catch { sendJson(res, 400, ERR.badRequest('turnId inválido.')); return; }

    // `after` explícito na query (0 quando ausente). Last-Event-ID tem precedência:
    // em reconexões automáticas do EventSource a URL mantém o `after` antigo e o
    // header traz o último id efetivamente recebido.
    let afterParam = null;
    const rawAfter = url.searchParams.get('after');
    if (rawAfter !== null) {
      if (rawAfter === '') afterParam = 0;
      else if (/^\d+$/.test(rawAfter) && Number.isSafeInteger(Number(rawAfter))) afterParam = Number(rawAfter);
      else { sendJson(res, 400, ERR.badRequest('Parâmetro "after" inválido: use um inteiro >= 0.')); return; }
    }
    let lastEventId = null;
    const header = req.headers['last-event-id'];
    if (typeof header === 'string' && /^\s*\d+\s*$/.test(header)) {
      const parsed = Number(header.trim());
      if (Number.isSafeInteger(parsed)) lastEventId = parsed;
    }
    const after = lastEventId !== null ? lastEventId : (afterParam !== null ? afterParam : 0);

    if (!U.isValidTurnId(turnId)) { sendJson(res, 404, ERR.streamNotFound); return; }
    const replay = this.streams.replay(turnId, after);
    if (!replay.ok) {
      if (replay.reason === 'gap') {
        this.logger.warn('sse_replay_gap', { requestId: ctx.requestId, turnId, after, firstAvailableSeq: replay.stream.firstSeq, lastSeq: replay.stream.lastSeq });
      } else {
        this.logger.debug('sse_stream_not_found', { requestId: ctx.requestId, turnId, after });
      }
      sendJson(res, 404, ERR.streamNotFound);
      return;
    }
    const stream = replay.stream;

    try {
      res.writeHead(200, {
        ...CORS_HEADERS,
        'Content-Type': 'text/event-stream; charset=utf-8',
        'Cache-Control': 'no-cache',
        'Connection': 'keep-alive',
        'X-Accel-Buffering': 'no',
        'X-Content-Type-Options': 'nosniff',
      });
      if (typeof res.flushHeaders === 'function') res.flushHeaders();
      if (res.socket) {
        res.socket.setNoDelay?.(true);
        res.socket.setTimeout?.(0);
      }
    } catch (error) {
      this.logger.debug('sse_headers_failed', { requestId: ctx.requestId, turnId, message: error?.message });
      return;
    }

    const startedAt = Date.now();
    let closed = false;
    let sent = 0;

    const finish = (endResponse) => {
      if (closed) return;
      closed = true;
      this.streams.unsubscribe(turnId, listener);
      if (endResponse && !res.writableEnded && !res.destroyed) {
        try { res.end(); } catch { /* ignore */ }
      }
      this.logger.debug('sse_disconnected', {
        requestId: ctx.requestId, turnId, deviceId: device.id, eventsSent: sent,
        replayedCount: replay.events.length, durationMs: Date.now() - startedAt,
      });
    };
    const writeText = (text) => {
      if (closed || res.writableEnded || res.destroyed) return false;
      try {
        const ok = res.write(text);
        if (!ok && res.writableLength > this.config.maxSsePendingBytes) {
          this.logger.warn('sse_slow_client', { requestId: ctx.requestId, turnId, pendingBytes: res.writableLength });
          return false;
        }
        return true;
      } catch {
        return false;
      }
    };
    const listener = {
      event: (evt) => {
        if (closed) return;
        // Com after > último seq no connect, eventos novos com seq <= after são
        // anteriores ao ponto pedido pelo cliente e não devem ser entregues.
        if (evt.seq <= after) {
          // Modo "fechar no terminal": o turno terminou antes do ponto pedido; encerra.
          if (evt.terminal && this.config.sseCloseOnTerminal) finish(true);
          return;
        }
        const ok = writeText(`id: ${evt.seq}\nevent: ${evt.type}\ndata: ${evt.json}\n\n`);
        if (!ok) {
          finish(false);
          try { res.destroy(); } catch { /* ignore */ }
          return;
        }
        sent += 1;
        if (evt.terminal && this.config.sseCloseOnTerminal) finish(true);
      },
      ping: () => {
        if (closed) return;
        const ok = writeText(': ping\n\n');
        if (!ok) {
          finish(false);
          try { res.destroy(); } catch { /* ignore */ }
        }
      },
      close: () => finish(true),
    };
    res.once('close', () => finish(false));
    res.on('error', () => finish(false));

    // Replay síncrono (sem await): nenhum evento novo se perde ou se intercala
    // entre o backlog e o registro do listener.
    for (const evt of replay.events) {
      if (closed) return;
      const ok = writeText(`id: ${evt.seq}\nevent: ${evt.type}\ndata: ${evt.json}\n\n`);
      if (!ok) {
        finish(false);
        try { res.destroy(); } catch { /* ignore */ }
        return;
      }
      sent += 1;
    }
    if (closed) return;

    if (this.config.sseCloseOnTerminal) {
      const backlogEndedTerminal = replay.events.length > 0 && replay.events[replay.events.length - 1].terminal;
      const alreadyTerminal = stream.terminal && after >= stream.lastSeq;
      if (backlogEndedTerminal || alreadyTerminal) { finish(true); return; }
    }

    this.streams.subscribe(turnId, listener);
    this.logger.info('sse_connected', {
      requestId: ctx.requestId, turnId, deviceId: device.id, after, replayCount: replay.events.length,
      lastSeq: stream.lastSeq, terminal: stream.terminal,
    });
  }
}

/**
 * Cria uma instância do gateway (não inicia). Use `await gateway.start()`.
 * @param {object} config configuração já normalizada por loadConfig/normalizeConfig
 * @param {{logger?: object, logSink?: (line:string)=>void}} [options]
 */
export function createGateway(config, options = {}) {
  return new Gateway(config, options);
}
