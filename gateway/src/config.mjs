// Carregamento e validação da configuração do gateway.
//
// Campos do contrato (docs/mobile-protocol.md §Configuração do gateway):
//   bind, port, publicUrl, agentId, agentToken, stateFile, tlsCert, tlsKey,
//   pairTtlSeconds, maxBodyBytes
// Campos extras são opcionais e existem para ajuste fino/testes; ver README.
import fs from 'node:fs';
import path from 'node:path';
import { isPlainObject, sanitizeText, isValidAgentId } from './util.mjs';
import { isLevel } from './logger.mjs';
import { VERSION, SERVICE } from './version.mjs';

export class ConfigError extends Error {
  constructor(message) {
    super(message);
    this.name = 'ConfigError';
  }
}

export const DEFAULTS = Object.freeze({
  bind: '0.0.0.0',
  port: 8443,
  pairTtlSeconds: 300,
  maxBodyBytes: 2 * 1024 * 1024,
  maxDevices: 32,
  // Limite do envelope JSON de POST /agent/respond (inclui a resposta do PC).
  // null = usa maxBodyBytes. Pode ser maior para respostas grandes do PC.
  maxAgentRespondBytes: null,
  // --- opcionais (ajuste fino) ---
  agentName: null,
  agentPollMaxMs: 25000,
  agentPresenceTtlMs: 45000,
  forwardTimeoutMs: 95000,
  bodyTimeoutMs: 30000,
  sseHeartbeatMs: 15000,
  streamTtlMs: 30 * 60 * 1000,
  streamGcIntervalMs: 60000,
  maxEventsPerStream: 10000,
  maxStreamBytes: 16 * 1024 * 1024,
  maxStreams: 2000,
  maxSsePendingBytes: 16 * 1024 * 1024,
  sseCloseOnTerminal: false,
  pairRateLimitMax: 10,
  pairRateLimitWindowMs: 60000,
  maxActivePairingCodes: 5,
  tlsReloadIntervalMs: 5000,
  statePersistDelayMs: 3000,
  trustProxy: false,
  logLevel: 'info',
  sweepIntervalMs: null,
});

export const KNOWN_KEYS = Object.freeze([
  'bind', 'port', 'publicUrl', 'agentId', 'agentToken', 'agentTokenFile', 'stateFile',
  'tlsCert', 'tlsKey', 'pairTtlSeconds', 'maxBodyBytes',
  ...Object.keys(DEFAULTS),
]);

const PLACEHOLDER_TOKEN_RE = /^<.*>$/;

function fail(message) {
  throw new ConfigError(message);
}

function readInt(raw, key, fallback, { min = 0, max = Number.MAX_SAFE_INTEGER } = {}) {
  const value = raw[key];
  if (value === undefined || value === null) return fallback;
  if (typeof value !== 'number' || !Number.isInteger(value) || value < min || value > max) {
    fail(`config.${key} deve ser um inteiro entre ${min} e ${max}.`);
  }
  return value;
}

function readNumber(raw, key, fallback, { min = 0, max = Number.MAX_SAFE_INTEGER, exclusiveMin = false } = {}) {
  const value = raw[key];
  if (value === undefined || value === null) return fallback;
  const tooLow = exclusiveMin ? !(value > min) : !(value >= min);
  if (typeof value !== 'number' || !Number.isFinite(value) || tooLow || value > max) {
    fail(`config.${key} deve ser um número ${exclusiveMin ? 'maior que' : 'entre'} ${min}${exclusiveMin ? '' : ` e ${max}`}.`);
  }
  return value;
}

function readBool(raw, key, fallback) {
  const value = raw[key];
  if (value === undefined || value === null) return fallback;
  if (typeof value !== 'boolean') fail(`config.${key} deve ser booleano (true/false).`);
  return value;
}

function readString(raw, key, { required = false, allowEmpty = false } = {}) {
  const value = raw[key];
  if (value === undefined || value === null) {
    if (required) fail(`config.${key} é obrigatório.`);
    return null;
  }
  if (typeof value !== 'string') fail(`config.${key} deve ser uma string.`);
  const trimmed = value.trim();
  if (!allowEmpty && trimmed.length === 0) {
    if (required) fail(`config.${key} é obrigatório.`);
    return null;
  }
  return trimmed;
}

function resolvePath(configDir, value) {
  return path.isAbsolute(value) ? path.normalize(value) : path.resolve(configDir, value);
}

function normalizePublicUrl(value) {
  if (typeof value !== 'string' || value.trim().length === 0) {
    fail('config.publicUrl é obrigatório (ex.: "https://seu-host:8443").');
  }
  let url;
  try {
    url = new URL(value.trim());
  } catch {
    fail('config.publicUrl não é uma URL válida.');
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') {
    fail('config.publicUrl deve usar http:// ou https://.');
  }
  if (url.username || url.password) fail('config.publicUrl não deve conter usuário/senha.');
  if (url.search || url.hash) fail('config.publicUrl não deve conter query string ou fragmento.');
  if (url.pathname !== '/' && url.pathname !== '') {
    fail('config.publicUrl deve conter apenas esquema, host e porta (sem caminho).');
  }
  return url.origin;
}

/**
 * Valida e normaliza a configuração bruta (objeto já parseado).
 * @returns {{config: object, warnings: string[]}}
 */
export function normalizeConfig(raw, { configDir = process.cwd(), env = process.env, source = '<config>', readFile = null } = {}) {
  if (!isPlainObject(raw)) fail('config: o arquivo deve conter um objeto JSON.');
  const warnings = [];

  for (const key of Object.keys(raw)) {
    if (!KNOWN_KEYS.includes(key)) warnings.push(`campo desconhecido ignorado: ${key}`);
  }

  let bind = DEFAULTS.bind;
  if (raw.bind !== undefined && raw.bind !== null) {
    if (typeof raw.bind !== 'string' || raw.bind.trim().length === 0) {
      fail('config.bind inválido (use um IP ou hostname, ex.: "0.0.0.0", "127.0.0.1", "::").');
    }
    bind = raw.bind.trim();
    if (!/^[A-Za-z0-9.:_-]+$/.test(bind) || bind.length > 255) {
      fail('config.bind inválido (use um IP ou hostname, ex.: "0.0.0.0", "127.0.0.1", "::").');
    }
  }

  const port = readInt(raw, 'port', DEFAULTS.port, { min: 0, max: 65535 });
  const publicUrl = normalizePublicUrl(raw.publicUrl);

  const agentId = readString(raw, 'agentId', { required: true });
  if (!isValidAgentId(agentId)) {
    fail('config.agentId inválido (use 1–128 chars: letras, números, ".", "_", ":", "-").');
  }

  // --- agentToken: env tem precedência sobre o config; nunca ecoar o valor em erros ---
  let agentToken = null;
  let agentTokenSource = null;
  const envToken = env && typeof env.ZERITH_GATEWAY_AGENT_TOKEN === 'string' ? env.ZERITH_GATEWAY_AGENT_TOKEN.trim() : '';
  if (envToken.length > 0) {
    agentToken = envToken;
    agentTokenSource = 'env';
  } else if (raw.agentToken !== undefined && raw.agentToken !== null) {
    if (typeof raw.agentToken !== 'string') fail('config.agentToken deve ser uma string.');
    agentToken = raw.agentToken.trim();
    agentTokenSource = 'config';
  } else if (typeof raw.agentTokenFile === 'string' && raw.agentTokenFile.trim().length > 0) {
    const tokenFile = resolvePath(configDir, raw.agentTokenFile.trim());
    let text;
    try {
      text = readFile ? readFile(tokenFile) : fs.readFileSync(tokenFile, 'utf8');
    } catch {
      fail(`config.agentTokenFile: não foi possível ler ${tokenFile}.`);
    }
    agentToken = String(text).trim();
    agentTokenSource = 'file';
  }
  if (agentToken === null || agentToken.length === 0) {
    fail('agentToken ausente: defina config.agentToken ou a variável ZERITH_GATEWAY_AGENT_TOKEN (32+ caracteres aleatórios; ex.: openssl rand -hex 32).');
  }
  if (PLACEHOLDER_TOKEN_RE.test(agentToken) || /TROQUE|SUBSTITUA|CHANGE[_-]?ME|PLACEHOLDER/i.test(agentToken)) {
    fail('agentToken parece um placeholder: gere um segredo real com "openssl rand -hex 32" (ou defina ZERITH_GATEWAY_AGENT_TOKEN).');
  }
  if (agentToken.length < 32) {
    fail('agentToken inválido: use ao menos 32 caracteres aleatórios (ex.: openssl rand -hex 32).');
  }
  if (agentToken.length > 4096 || !/^[\x21-\x7E]+$/.test(agentToken)) {
    fail('agentToken inválido: use apenas ASCII imprimível, sem espaços (ex.: openssl rand -hex 32).');
  }

  let stateFile = readString(raw, 'stateFile', { required: true });
  stateFile = resolvePath(configDir, stateFile);

  // --- TLS: ambos ou nenhum ---
  const rawCert = readString(raw, 'tlsCert', {});
  const rawKey = readString(raw, 'tlsKey', {});
  let tlsCert = null;
  let tlsKey = null;
  if ((rawCert === null) !== (rawKey === null)) {
    fail('config.tlsCert e config.tlsKey devem ser definidos juntos (ou ambos ausentes para HTTP).');
  }
  if (rawCert !== null) {
    tlsCert = resolvePath(configDir, rawCert);
    tlsKey = resolvePath(configDir, rawKey);
  }

  const pairTtlSeconds = readNumber(raw, 'pairTtlSeconds', DEFAULTS.pairTtlSeconds, { min: 0, max: 86400, exclusiveMin: true });
  const maxBodyBytes = readInt(raw, 'maxBodyBytes', DEFAULTS.maxBodyBytes, { min: 1, max: 64 * 1024 * 1024 });

  const agentNameRaw = raw.agentName === undefined || raw.agentName === null
    ? agentId
    : sanitizeText(raw.agentName, { max: 64, fallback: agentId });

  const logLevel = raw.logLevel === undefined || raw.logLevel === null ? DEFAULTS.logLevel : raw.logLevel;
  if (!isLevel(logLevel)) fail('config.logLevel deve ser um de: debug, info, warn, error, silent.');

  const agentPresenceTtlMs = readInt(raw, 'agentPresenceTtlMs', DEFAULTS.agentPresenceTtlMs, { min: 1, max: 3600000 });
  const config = {
    bind,
    port,
    publicUrl,
    agentId,
    agentToken,
    agentTokenSource,
    stateFile,
    tlsCert,
    tlsKey,
    pairTtlSeconds,
    maxBodyBytes,
    maxDevices: readInt(raw, 'maxDevices', DEFAULTS.maxDevices, { min: 1, max: 100000 }),
    maxAgentRespondBytes: readInt(raw, 'maxAgentRespondBytes', maxBodyBytes, { min: 1, max: 64 * 1024 * 1024 }),
    // opcionais
    agentName: agentNameRaw || agentId,
    agentPollMaxMs: readInt(raw, 'agentPollMaxMs', DEFAULTS.agentPollMaxMs, { min: 0, max: 3600000 }),
    agentPresenceTtlMs,
    forwardTimeoutMs: readInt(raw, 'forwardTimeoutMs', DEFAULTS.forwardTimeoutMs, { min: 1, max: 3600000 }),
    bodyTimeoutMs: readInt(raw, 'bodyTimeoutMs', DEFAULTS.bodyTimeoutMs, { min: 1, max: 3600000 }),
    sseHeartbeatMs: readInt(raw, 'sseHeartbeatMs', DEFAULTS.sseHeartbeatMs, { min: 1, max: 3600000 }),
    streamTtlMs: readInt(raw, 'streamTtlMs', DEFAULTS.streamTtlMs, { min: 1, max: 7 * 24 * 3600000 }),
    streamGcIntervalMs: readInt(raw, 'streamGcIntervalMs', DEFAULTS.streamGcIntervalMs, { min: 1, max: 3600000 }),
    maxEventsPerStream: readInt(raw, 'maxEventsPerStream', DEFAULTS.maxEventsPerStream, { min: 1, max: 1000000 }),
    maxStreamBytes: readInt(raw, 'maxStreamBytes', DEFAULTS.maxStreamBytes, { min: 1, max: 1024 * 1024 * 1024 }),
    maxStreams: readInt(raw, 'maxStreams', DEFAULTS.maxStreams, { min: 1, max: 1000000 }),
    maxSsePendingBytes: readInt(raw, 'maxSsePendingBytes', DEFAULTS.maxSsePendingBytes, { min: 1, max: 1024 * 1024 * 1024 }),
    sseCloseOnTerminal: readBool(raw, 'sseCloseOnTerminal', DEFAULTS.sseCloseOnTerminal),
    pairRateLimitMax: readInt(raw, 'pairRateLimitMax', DEFAULTS.pairRateLimitMax, { min: 1, max: 1000000 }),
    pairRateLimitWindowMs: readInt(raw, 'pairRateLimitWindowMs', DEFAULTS.pairRateLimitWindowMs, { min: 1, max: 24 * 3600000 }),
    maxActivePairingCodes: readInt(raw, 'maxActivePairingCodes', DEFAULTS.maxActivePairingCodes, { min: 1, max: 1000 }),
    tlsReloadIntervalMs: readInt(raw, 'tlsReloadIntervalMs', DEFAULTS.tlsReloadIntervalMs, { min: 1, max: 3600000 }),
    statePersistDelayMs: readInt(raw, 'statePersistDelayMs', DEFAULTS.statePersistDelayMs, { min: 1, max: 3600000 }),
    trustProxy: readBool(raw, 'trustProxy', DEFAULTS.trustProxy),
    logLevel,
    sweepIntervalMs: readInt(raw, 'sweepIntervalMs', Math.max(10, Math.min(1000, Math.floor(agentPresenceTtlMs / 4))), { min: 1, max: 3600000 }),
  };

  if (publicUrl.startsWith('https://') && !tlsCert) {
    warnings.push('publicUrl usa https, mas tlsCert/tlsKey estão ausentes: o gateway falará HTTP puro. Use somente atrás de um proxy reverso TLS.');
  }
  if (publicUrl.startsWith('http://') && tlsCert) {
    warnings.push('tlsCert/tlsKey configurados, mas publicUrl usa http://; confira o endereço público.');
  }
  if (config.trustProxy && !['127.0.0.1', '::1', 'localhost'].includes(bind)) {
    warnings.push('trustProxy=true com bind não-loopback: habilite apenas atrás de um proxy reverso confiável que controle X-Forwarded-For.');
  }

  return { config, warnings, source };
}

/** Lê o arquivo de configuração e valida. Lança ConfigError com mensagem clara (sem segredos). */
export function loadConfig(configPath, { env = process.env } = {}) {
  if (typeof configPath !== 'string' || configPath.trim().length === 0) {
    fail('caminho da configuração ausente: use --config /caminho/config.json.');
  }
  const absolute = path.resolve(configPath.trim());
  let text;
  try {
    text = fs.readFileSync(absolute, 'utf8');
  } catch (error) {
    if (error && error.code === 'ENOENT') fail(`config: arquivo não encontrado: ${absolute}`);
    fail(`config: não foi possível ler ${absolute} (${(error && error.code) || 'erro'}).`);
  }
  let raw;
  try {
    raw = JSON.parse(text.replace(/^\uFEFF/, ''));
  } catch (error) {
    fail(`config: JSON inválido em ${absolute}: ${error.message}`);
  }
  const result = normalizeConfig(raw, { configDir: path.dirname(absolute), env, source: absolute });
  return { ...result, configPath: absolute };
}

/** Resumo seguro para logs/--check: nunca inclui o agentToken. */
export function redactConfigSummary(config) {
  return {
    service: SERVICE,
    version: VERSION,
    bind: config.bind,
    port: config.port,
    publicUrl: config.publicUrl,
    agentId: config.agentId,
    agentName: config.agentName,
    agentToken: '[REDACTED]',
    agentTokenSource: config.agentTokenSource,
    stateFile: config.stateFile,
    tls: Boolean(config.tlsCert),
    tlsCert: config.tlsCert,
    tlsKey: config.tlsKey,
    pairTtlSeconds: config.pairTtlSeconds,
    maxBodyBytes: config.maxBodyBytes,
    trustProxy: config.trustProxy,
    logLevel: config.logLevel,
  };
}
