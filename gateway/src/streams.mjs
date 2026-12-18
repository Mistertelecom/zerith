// Buffer de eventos por turno + fan-out SSE.
//
// - seq é atribuído de forma síncrona e crescente por stream (ordem preservada).
// - stream terminal (done/failed/cancelled) é retido para replay até o TTL e
//   depois coletado. Um "tombstone" mantém o último seq para que eventos
//   tardios de um turno longo continuem a numeração em vez de reiniciar em 1.
// - se o buffer foi truncado por limite e o cliente pede um `after` anterior ao
//   primeiro evento disponível, o replay é recusado (stream_not_found) em vez
//   de entregar eventos com buraco silencioso.
export const TERMINAL_EVENT_TYPES = Object.freeze(['done', 'failed', 'cancelled']);
const TERMINAL = new Set(TERMINAL_EVENT_TYPES);
const MAX_TOMBSTONES = 4096;

export class StreamTerminalError extends Error {
  constructor(turnId) {
    super(`turno ${turnId} já foi finalizado`);
    this.name = 'StreamTerminalError';
    this.code = 'turn_already_terminal';
  }
}

export class StreamCapacityError extends Error {
  constructor() {
    super('capacidade de streams esgotada');
    this.name = 'StreamCapacityError';
    this.code = 'stream_capacity';
  }
}

export class StreamHub {
  constructor({
    ttlMs = 30 * 60 * 1000,
    gcIntervalMs = 60000,
    heartbeatMs = 15000,
    maxEventsPerStream = 10000,
    maxStreamBytes = 16 * 1024 * 1024,
    maxStreams = 2000,
    tombstoneTtlMs = 24 * 60 * 60 * 1000,
    logger = null,
    now = () => Date.now(),
  } = {}) {
    this.ttlMs = ttlMs;
    this.gcIntervalMs = gcIntervalMs;
    this.heartbeatMs = heartbeatMs;
    this.maxEventsPerStream = maxEventsPerStream;
    this.maxStreamBytes = maxStreamBytes;
    this.maxStreams = maxStreams;
    this.tombstoneTtlMs = tombstoneTtlMs;
    this.logger = logger;
    this.now = now;
    this.streams = new Map();
    this.tombstones = new Map();
    this._gcTimer = null;
    this._heartbeatTimer = null;
    this._started = false;
  }

  start() {
    if (this._started) return;
    this._started = true;
    this._gcTimer = setInterval(() => {
      try { this.gc(); } catch (error) { this.logger?.error('stream_gc_failed', { message: error.message }); }
    }, this.gcIntervalMs);
    this._heartbeatTimer = setInterval(() => this._heartbeat(), this.heartbeatMs);
    if (typeof this._gcTimer.unref === 'function') this._gcTimer.unref();
    if (typeof this._heartbeatTimer.unref === 'function') this._heartbeatTimer.unref();
  }

  stop() {
    if (this._gcTimer) { clearInterval(this._gcTimer); this._gcTimer = null; }
    if (this._heartbeatTimer) { clearInterval(this._heartbeatTimer); this._heartbeatTimer = null; }
    this._started = false;
    for (const stream of this.streams.values()) {
      for (const listener of [...stream.listeners]) {
        try { listener.close?.(); } catch { /* ignore */ }
      }
      stream.listeners.clear();
    }
    this.streams.clear();
    this.tombstones.clear();
  }

  _heartbeat() {
    for (const stream of this.streams.values()) {
      if (stream.listeners.size === 0) continue;
      for (const listener of [...stream.listeners]) {
        try { listener.ping?.(); } catch { /* listener se remove sozinho no close */ }
      }
    }
  }

  _rememberTombstone(stream, now) {
    const previous = this.tombstones.get(stream.turnId);
    const entry = {
      lastSeq: Math.max(previous?.lastSeq ?? 0, stream.lastSeq),
      terminal: Boolean(stream.terminal || previous?.terminal),
      terminalType: stream.terminalType ?? previous?.terminalType ?? null,
      expiredAt: now,
    };
    this.tombstones.delete(stream.turnId);
    this.tombstones.set(stream.turnId, entry);
    while (this.tombstones.size > MAX_TOMBSTONES) {
      const oldest = this.tombstones.keys().next().value;
      this.tombstones.delete(oldest);
    }
  }

  _dropStream(stream, now, reason) {
    for (const listener of [...stream.listeners]) {
      try { listener.close?.(); } catch { /* ignore */ }
    }
    stream.listeners.clear();
    this.streams.delete(stream.turnId);
    this._rememberTombstone(stream, now);
    this.logger?.warn('stream_dropped', { turnId: stream.turnId, reason, lastSeq: stream.lastSeq, events: stream.events.length });
  }

  _enforceStreamCap(now) {
    while (this.streams.size >= this.maxStreams) {
      let candidate = null;
      for (const stream of this.streams.values()) {
        if (stream.listeners.size > 0) continue;
        if (!candidate || stream.lastActivityAt < candidate.lastActivityAt) candidate = stream;
      }
      if (!candidate) throw new StreamCapacityError();
      this._dropStream(candidate, now, 'capacity');
    }
  }

  _trim(stream) {
    let dropped = 0;
    while (
      stream.events.length > this.maxEventsPerStream
      || (stream.bytes > this.maxStreamBytes && stream.events.length > 1)
    ) {
      const evicted = stream.events.shift();
      stream.bytes -= evicted.bytes;
      dropped += 1;
    }
    if (stream.bytes < 0) stream.bytes = 0;
    if (dropped > 0) {
      stream.firstSeq = stream.events[0].seq;
      if (!stream.truncated) {
        stream.truncated = true;
        this.logger?.warn('stream_buffer_truncated', {
          turnId: stream.turnId, droppedEvents: dropped, firstAvailableSeq: stream.firstSeq,
          maxEventsPerStream: this.maxEventsPerStream, maxStreamBytes: this.maxStreamBytes,
        });
      } else {
        this.logger?.debug('stream_events_evicted', { turnId: stream.turnId, dropped, firstAvailableSeq: stream.firstSeq });
      }
    }
  }

  /**
   * Armazena um evento no stream do turno e faz fan-out para os listeners.
   * @returns {{seq:number, terminal:boolean}}
   * @throws {StreamTerminalError} se o turno já recebeu um evento terminal
   * @throws {StreamCapacityError} se não há capacidade para um novo stream
   */
  append(turnId, type, data) {
    const now = this.now();
    let stream = this.streams.get(turnId);
    const tombstone = this.tombstones.get(turnId);
    if (!stream) {
      if (tombstone && tombstone.terminal) throw new StreamTerminalError(turnId);
      this._enforceStreamCap(now);
      const lastSeq = tombstone ? tombstone.lastSeq : 0;
      stream = {
        turnId,
        events: [],
        firstSeq: lastSeq + 1,
        lastSeq,
        bytes: 0,
        terminal: false,
        terminalType: null,
        terminalSeq: null,
        terminalAt: null,
        createdAt: now,
        lastActivityAt: now,
        truncated: false,
        listeners: new Set(),
      };
      this.streams.set(turnId, stream);
      this.tombstones.delete(turnId);
      this.logger?.debug('stream_created', { turnId, continueFromSeq: lastSeq });
    }
    if (stream.terminal) throw new StreamTerminalError(turnId);

    const terminal = TERMINAL.has(type);
    let json;
    try { json = JSON.stringify(data); } catch { json = 'null'; }
    if (json === undefined) json = 'null';
    const seq = stream.lastSeq + 1;
    const evt = {
      seq,
      type,
      data,
      json,
      terminal,
      ts: now,
      bytes: Buffer.byteLength(json, 'utf8') + Buffer.byteLength(type, 'utf8') + 48,
    };
    stream.events.push(evt);
    stream.lastSeq = seq;
    stream.bytes += evt.bytes;
    stream.lastActivityAt = now;
    this._trim(stream);
    if (terminal) {
      stream.terminal = true;
      stream.terminalType = type;
      stream.terminalSeq = seq;
      stream.terminalAt = now;
    }
    for (const listener of [...stream.listeners]) {
      try { listener.event(evt); } catch (error) {
        this.logger?.debug('sse_listener_error', { turnId, message: error?.message });
      }
    }
    return { seq, terminal };
  }

  get(turnId) {
    return this.streams.get(turnId) ?? null;
  }

  /**
   * Verifica se o replay de `after` é possível e devolve os eventos > after.
   * stream inexistente → not_found; histórico já descartado → gap.
   */
  replay(turnId, after) {
    const stream = this.streams.get(turnId);
    if (!stream) return { ok: false, reason: 'not_found' };
    if (after < stream.firstSeq - 1) return { ok: false, reason: 'gap', stream };
    return { ok: true, stream, events: stream.events.filter((evt) => evt.seq > after) };
  }

  subscribe(turnId, listener) {
    const stream = this.streams.get(turnId);
    if (!stream) return false;
    stream.listeners.add(listener);
    return true;
  }

  unsubscribe(turnId, listener) {
    const stream = this.streams.get(turnId);
    if (stream) stream.listeners.delete(listener);
  }

  /** GC dos streams expirados. Retorna a quantidade de streams removidos. */
  gc(now = this.now()) {
    let removed = 0;
    for (const [turnId, stream] of [...this.streams]) {
      if (now - stream.lastActivityAt <= this.ttlMs) continue;
      const hasListeners = stream.listeners.size > 0;
      // Turno ainda em andamento com app conectado: mantém vivo enquanto houver listener.
      if (hasListeners && !stream.terminal) continue;
      for (const listener of [...stream.listeners]) {
        try { listener.close?.(); } catch { /* ignore */ }
      }
      stream.listeners.clear();
      this.streams.delete(turnId);
      this._rememberTombstone(stream, now);
      removed += 1;
      this.logger?.debug('stream_expired', {
        turnId, terminal: stream.terminal, terminalType: stream.terminalType ?? null,
        lastSeq: stream.lastSeq, events: stream.events.length, hadListeners: hasListeners,
      });
    }
    for (const [turnId, tomb] of [...this.tombstones]) {
      if (now - tomb.expiredAt > this.tombstoneTtlMs) this.tombstones.delete(turnId);
    }
    return removed;
  }

  stats() {
    let listeners = 0;
    let events = 0;
    let bytes = 0;
    for (const stream of this.streams.values()) {
      listeners += stream.listeners.size;
      events += stream.events.length;
      bytes += stream.bytes;
    }
    return { streams: this.streams.size, listeners, events, bytes, tombstones: this.tombstones.size };
  }
}
