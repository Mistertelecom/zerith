// Logger estruturado (JSON Lines) com redação de segredos.
//
// Regras:
// - nunca recebe tokens/códigos por chamada; ainda assim, todo segredo registrado
//   via addSecret() é substituído por "[REDACTED]" na linha serializada final.
// - qualquer falha ao serializar/escrever é engolida: log nunca derruba o gateway.
import { inspect } from 'node:util';

export const LEVELS = Object.freeze({ debug: 10, info: 20, warn: 30, error: 40, silent: 100 });
const MAX_SECRETS = 2048;

export function isLevel(value) {
  return typeof value === 'string' && Object.prototype.hasOwnProperty.call(LEVELS, value);
}

export function createLogger({ level = 'info', sink = null, secrets = [] } = {}) {
  const threshold = LEVELS[isLevel(level) ? level : 'info'];
  const secretSet = new Set();
  const writeLine = typeof sink === 'function'
    ? sink
    : (line) => { try { process.stdout.write(line + '\n'); } catch { /* stdout fechado */ } };

  function addSecret(secret) {
    if (typeof secret !== 'string') return;
    if (secret.length < 6) return; // segredos curtos demais causariam redação excessiva
    if (secretSet.has(secret)) return;
    if (secretSet.size >= MAX_SECRETS) {
      // descarta o mais antigo para manter memória limitada
      const oldest = secretSet.values().next().value;
      secretSet.delete(oldest);
    }
    secretSet.add(secret);
  }

  function removeSecret(secret) {
    secretSet.delete(secret);
  }

  function serialize(value) {
    if (typeof value === 'string') return value;
    if (value instanceof Error) return `${value.name}: ${value.message}`;
    try {
      return JSON.stringify(value);
    } catch {
      try { return inspect(value, { depth: 2, breakLength: Infinity }); } catch { return '"[unserializable]"'; }
    }
  }

  function log(lvl, event, fields) {
    if (LEVELS[lvl] < threshold) return;
    const ts = new Date().toISOString();
    const entry = { ts, level: lvl, event: String(event) };
    if (fields && typeof fields === 'object') {
      for (const [key, raw] of Object.entries(fields)) {
        if (key === 'ts' || key === 'level' || key === 'event') continue;
        if (raw === undefined) continue;
        if (raw instanceof Error) {
          entry[key] = raw.message;
          if (lvl === 'error' && raw.stack) entry.stack = raw.stack;
        } else {
          entry[key] = raw;
        }
      }
    }
    let line;
    try { line = JSON.stringify(entry); } catch {
      line = JSON.stringify({ ts, level: lvl, event: String(event), message: 'falha ao serializar log' });
    }
    if (secretSet.size > 0) {
      for (const secret of secretSet) {
        if (line.includes(secret)) line = line.split(secret).join('[REDACTED]');
      }
    }
    try { writeLine(line); } catch { /* nunca propagar erro de log */ }
  }

  return {
    level,
    debug: (event, fields) => log('debug', event, fields),
    info: (event, fields) => log('info', event, fields),
    warn: (event, fields) => log('warn', event, fields),
    error: (event, fields) => log('error', event, fields),
    addSecret,
    removeSecret,
    hasSecret: (secret) => secretSet.has(secret),
    /** Usado apenas em testes/diagnóstico: quantidade de segredos registrados. */
    secretCount: () => secretSet.size,
    log,
  };
}

/** Sink que grava linhas JSON em stderr (usado antes de o logger principal existir). */
export function writeStderr(entry) {
  try { process.stderr.write(JSON.stringify({ ts: new Date().toISOString(), ...entry }) + '\n'); } catch { /* ignore */ }
}
