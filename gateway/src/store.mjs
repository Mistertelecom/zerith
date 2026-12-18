// Estado persistido do gateway: somente dispositivos (hash SHA-256 do token +
// metadados). Escrita atômica (tmp + fsync + rename, modo 0600) e serializada.
import fsp from 'node:fs/promises';
import path from 'node:path';
import { randomBytes } from 'node:crypto';
import {
  isPlainObject, sha256Digest, sha256Hex, timingSafeEqualBuffers, sanitizeText, sanitizePlatform,
} from './util.mjs';

export const STATE_VERSION = 1;

export function deviceTokenHash(token) {
  return sha256Hex(token);
}

function toPersistedDevice(device) {
  return {
    id: device.id,
    name: device.name,
    platform: device.platform,
    createdAt: device.createdAt,
    lastSeenAt: device.lastSeenAt ?? null,
    tokenHash: device.tokenHash,
  };
}

export function buildState(devices) {
  return { version: STATE_VERSION, devices: devices.map(toPersistedDevice) };
}

/**
 * Valida o conteúdo de state.json. Lança Error com mensagem clara (sem expor
 * hashes/tokens) se o arquivo estiver corrompido ou em versão desconhecida.
 */
export function validateState(raw, stateFile = 'state.json') {
  if (!isPlainObject(raw)) throw new Error(`state: ${stateFile} deve conter um objeto JSON.`);
  if (raw.version !== STATE_VERSION) {
    throw new Error(`state: versão não suportada em ${stateFile} (esperado version ${STATE_VERSION}).`);
  }
  if (!Array.isArray(raw.devices)) throw new Error(`state: ${stateFile} não contém o array "devices".`);
  const devices = [];
  const ids = new Set();
  const hashes = new Set();
  for (let i = 0; i < raw.devices.length; i += 1) {
    const d = raw.devices[i];
    const where = `state: devices[${i}] inválido em ${stateFile}`;
    if (!isPlainObject(d)) throw new Error(`${where}: não é um objeto.`);
    if (typeof d.id !== 'string' || d.id.length === 0 || d.id.length > 128) throw new Error(`${where}: id.`);
    if (typeof d.name !== 'string') throw new Error(`${where}: name.`);
    if (typeof d.platform !== 'string') throw new Error(`${where}: platform.`);
    if (typeof d.createdAt !== 'number' || !Number.isFinite(d.createdAt) || d.createdAt < 0) throw new Error(`${where}: createdAt.`);
    if (!(d.lastSeenAt === null || d.lastSeenAt === undefined || (typeof d.lastSeenAt === 'number' && Number.isFinite(d.lastSeenAt) && d.lastSeenAt >= 0))) {
      throw new Error(`${where}: lastSeenAt.`);
    }
    if (typeof d.tokenHash !== 'string' || !/^[0-9a-f]{64}$/.test(d.tokenHash)) throw new Error(`${where}: tokenHash.`);
    if (ids.has(d.id)) throw new Error(`${where}: id duplicado.`);
    if (hashes.has(d.tokenHash)) throw new Error(`${where}: tokenHash duplicado.`);
    ids.add(d.id);
    hashes.add(d.tokenHash);
    devices.push({
      id: d.id,
      name: sanitizeText(d.name, { max: 64, fallback: 'Dispositivo' }),
      platform: sanitizePlatform(d.platform),
      createdAt: d.createdAt,
      lastSeenAt: d.lastSeenAt ?? null,
      tokenHash: d.tokenHash,
    });
  }
  return devices;
}

async function renameWithRetry(from, to) {
  let lastError;
  for (let attempt = 0; attempt < 6; attempt += 1) {
    try {
      await fsp.rename(from, to);
      return;
    } catch (error) {
      lastError = error;
      // No Windows, antivírus/indexador podem segurar o arquivo por alguns ms.
      if (process.platform === 'win32' && ['EPERM', 'EACCES', 'EBUSY'].includes(error.code)) {
        await new Promise((resolve) => setTimeout(resolve, 15 * (attempt + 1)));
        continue;
      }
      throw error;
    }
  }
  throw lastError;
}

/**
 * Grava o estado atomicamente: arquivo temporário no mesmo diretório (modo
 * 0600), fsync, rename por cima do destino, chmod 0600 e fsync do diretório.
 */
export async function writeStateAtomic(stateFile, state) {
  const dir = path.dirname(stateFile);
  await fsp.mkdir(dir, { recursive: true, mode: 0o700 });
  const json = JSON.stringify(state, null, 2) + '\n';
  const tmp = `${stateFile}.tmp-${process.pid}-${randomBytes(6).toString('hex')}`;
  let handle = null;
  try {
    handle = await fsp.open(tmp, 'wx', 0o600);
    await handle.writeFile(json, 'utf8');
    await handle.sync();
    await handle.close();
    handle = null;
    try { await fsp.chmod(tmp, 0o600); } catch { /* Windows não aplica modo POSIX */ }
    await renameWithRetry(tmp, stateFile);
    try { await fsp.chmod(stateFile, 0o600); } catch { /* idem */ }
    if (process.platform !== 'win32') {
      try {
        const dirHandle = await fsp.open(dir, 'r');
        try { await dirHandle.sync(); } finally { await dirHandle.close(); }
      } catch { /* fsync de diretório é best-effort */ }
    }
  } catch (error) {
    if (handle) { try { await handle.close(); } catch { /* ignore */ } }
    try { await fsp.unlink(tmp); } catch { /* ignore */ }
    throw error;
  }
}

/** Lançado quando o pareamento excederia o limite de dispositivos (409 too_many_devices). */
export class TooManyDevicesError extends Error {
  constructor(maxDevices) {
    super(`limite de ${maxDevices} dispositivos pareados atingido`);
    this.name = 'TooManyDevicesError';
    this.code = 'too_many_devices';
    this.maxDevices = maxDevices;
  }
}

export class DeviceStore {
  constructor({ stateFile, logger = null, persistDelayMs = 3000 }) {
    this.stateFile = stateFile;
    this.logger = logger;
    this.persistDelayMs = persistDelayMs;
    this.devices = [];
    this._chain = Promise.resolve();
    this._dirty = false;
    this._timer = null;
    this._closed = false;
  }

  get count() {
    return this.devices.length;
  }

  async load() {
    const dir = path.dirname(this.stateFile);
    try {
      await fsp.mkdir(dir, { recursive: true, mode: 0o700 });
    } catch (error) {
      throw new Error(`state: não foi possível criar o diretório ${dir}: ${error.code || error.message}`);
    }
    let text;
    try {
      text = await fsp.readFile(this.stateFile, 'utf8');
    } catch (error) {
      if (error && error.code === 'ENOENT') {
        this.devices = [];
        return this;
      }
      throw new Error(`state: não foi possível ler ${this.stateFile}: ${error.code || error.message}`);
    }
    let raw;
    try {
      raw = JSON.parse(text.replace(/^\uFEFF/, ''));
    } catch (error) {
      throw new Error(`state: JSON inválido em ${this.stateFile}: ${error.message}`);
    }
    this.devices = validateState(raw, this.stateFile);
    if (process.platform !== 'win32') {
      try {
        const st = await fsp.stat(this.stateFile);
        if ((st.mode & 0o077) !== 0) {
          await fsp.chmod(this.stateFile, 0o600);
          this.logger?.warn('state_permissions_hardened', { stateFile: this.stateFile });
        }
      } catch { /* best-effort */ }
    }
    return this;
  }

  /**
   * Busca dispositivo pelo token apresentado. Compara o SHA-256 do token com
   * TODOS os hashes armazenados em tempo constante (sem saída antecipada).
   */
  findDeviceByToken(token) {
    if (typeof token !== 'string' || token.length === 0 || token.length > 4096) return null;
    const digest = sha256Digest(token);
    let match = null;
    for (const device of this.devices) {
      const stored = Buffer.from(device.tokenHash, 'hex');
      if (stored.length === 32 && timingSafeEqualBuffers(digest, stored)) match = device;
    }
    return match;
  }

  /**
   * Adiciona um dispositivo e persiste antes de retornar. O limite é checado
   * de forma síncrona (junto com o push), então pareamentos concorrentes não
   * ultrapassam `maxDevices`. Em falha de persistência o dispositivo é removido.
   * @throws {TooManyDevicesError} quando `devices.length >= maxDevices`
   */
  async addDevice(device, { maxDevices = Infinity } = {}) {
    if (this._closed) throw new Error('store fechado');
    if (this.devices.length >= maxDevices) throw new TooManyDevicesError(maxDevices);
    this.devices.push(device);
    this._dirty = true;
    try {
      await this._persist();
    } catch (error) {
      const index = this.devices.indexOf(device);
      if (index >= 0) this.devices.splice(index, 1);
      throw error;
    }
  }

  /**
   * Remove um dispositivo (revogação) e persiste antes de retornar.
   * Retorna o dispositivo removido ou null se o id não existir.
   * Em falha de disco a remoção é revertida em memória (nada muda) e o erro é
   * propagado para o handler responder 500 — o cliente pode tentar de novo.
   */
  async removeDevice(id) {
    if (this._closed) throw new Error('store fechado');
    const index = this.devices.findIndex((d) => d.id === id);
    if (index < 0) return null;
    const [removed] = this.devices.splice(index, 1);
    this._dirty = true;
    try {
      await this._persist();
    } catch (error) {
      // Reinsere na posição original (ajustada se a lista encolheu nesse meio-tempo).
      this.devices.splice(Math.min(index, this.devices.length), 0, removed);
      this._dirty = true;
      throw error;
    }
    return removed;
  }

  /**
   * Revoga todos os dispositivos exceto `currentId` (o atual), em uma única
   * gravação atômica. Retorna a lista dos removidos (vazia se só havia o atual).
   * Em falha de disco os removidos voltam para a memória e o erro é propagado.
   */
  async removeOtherDevices(currentId) {
    if (this._closed) throw new Error('store fechado');
    const removed = this.devices.filter((d) => d.id !== currentId);
    if (removed.length === 0) {
      // Nada a remover: não grava (o toque de lastSeenAt do atual segue o debounce).
      return [];
    }
    this.devices = this.devices.filter((d) => d.id === currentId);
    this._dirty = true;
    try {
      await this._persist();
    } catch (error) {
      this.devices = this.devices.concat(removed);
      this._dirty = true;
      throw error;
    }
    return removed;
  }

  /**
   * Lista pública (sem hashes/tokens), com o dispositivo atual primeiro e os
   * demais por lastSeenAt desc (desempate: createdAt desc, id asc).
   */
  listPublicDevices(currentId) {
    const timeOf = (d) => d.lastSeenAt ?? d.createdAt;
    return [...this.devices]
      .sort((a, b) => {
        if (a.id === currentId && b.id !== currentId) return -1;
        if (b.id === currentId && a.id !== currentId) return 1;
        const diff = timeOf(b) - timeOf(a);
        if (diff !== 0) return diff;
        if (b.createdAt !== a.createdAt) return b.createdAt - a.createdAt;
        return a.id < b.id ? -1 : (a.id > b.id ? 1 : 0);
      })
      .map((d) => ({
        id: d.id,
        name: d.name,
        platform: d.platform,
        createdAt: d.createdAt,
        lastSeenAt: d.lastSeenAt ?? d.createdAt,
        current: d.id === currentId,
      }));
  }

  /** Atualiza lastSeenAt em memória e agenda persistência debounced. */
  touchDevice(id, now) {
    const device = this.devices.find((d) => d.id === id);
    if (!device) return;
    device.lastSeenAt = now;
    this._dirty = true;
    if (this._timer || this._closed) return;
    this._timer = setTimeout(() => {
      this._timer = null;
      this._persist().catch((error) => {
        this.logger?.warn('state_save_failed', { stateFile: this.stateFile, message: error.message });
      });
    }, this.persistDelayMs);
    if (typeof this._timer.unref === 'function') this._timer.unref();
  }

  _snapshot() {
    return buildState(this.devices);
  }

  _persist() {
    const run = async () => {
      const snapshot = this._snapshot();
      this._dirty = false;
      try {
        await writeStateAtomic(this.stateFile, snapshot);
      } catch (error) {
        this._dirty = true;
        throw error;
      }
    };
    const promise = this._chain.then(run);
    this._chain = promise.then(() => undefined, () => undefined);
    return promise;
  }

  /** Força a gravação de alterações pendentes (ex.: shutdown limpo). */
  async flush() {
    if (this._timer) { clearTimeout(this._timer); this._timer = null; }
    if (this._dirty) await this._persist();
    else await this._chain;
  }

  async close() {
    this._closed = true;
    try {
      await this.flush();
    } catch (error) {
      this.logger?.warn('state_flush_failed', { stateFile: this.stateFile, message: error.message });
    }
  }
}
