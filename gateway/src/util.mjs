// Utilidades puras: aleatoriedade, hash, comparação timing-safe, códigos de
// pareamento, sanitização de texto e IP do cliente.
import crypto from 'node:crypto';

/** Alfabeto do contrato: sem I, O, 0 e 1 (32 símbolos). */
export const PAIR_ALPHABET = 'ABCDEFGHJKLMNPQRSTUVWXYZ23456789';
export const PAIR_CODE_LENGTH = 8;

const CONTROL_CHARS_RE = /[\u0000-\u001F\u007F-\u009F\u200B-\u200F\u202A-\u202E\u2060-\u2064\u2066-\u206F\uFEFF]/g;
const AGENT_ID_RE = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/;
const TURN_ID_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/;
const EVENT_TYPE_RE = /^[a-z][a-z0-9_]{0,63}$/;
const PRETTY_IP_RE = /^[0-9a-fA-F:.]{2,64}$/;

export function isPlainObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

/** Token aleatório URL-safe (base64url, sem padding). 32 bytes = 256 bits. */
export function randomToken(bytes = 32) {
  return crypto.randomBytes(bytes).toString('base64url');
}

/** Identificador aleatório hex (não secreto). */
export function randomId(bytes = 12) {
  return crypto.randomBytes(bytes).toString('hex');
}

export function sha256Hex(value) {
  return crypto.createHash('sha256').update(String(value), 'utf8').digest('hex');
}

export function sha256Digest(value) {
  return crypto.createHash('sha256').update(String(value), 'utf8').digest();
}

export function sha256DigestOfBuffer(buffer) {
  return crypto.createHash('sha256').update(buffer).digest();
}

export function timingSafeEqualBuffers(a, b) {
  if (!Buffer.isBuffer(a) || !Buffer.isBuffer(b) || a.length !== b.length) return false;
  try { return crypto.timingSafeEqual(a, b); } catch { return false; }
}

/**
 * Compara dois segredos em tempo constante: faz SHA-256 dos dois (tamanhos
 * iguais) e compara os digests com timingSafeEqual. Não vaza tamanho nem prefixo.
 */
export function safeEqualSecrets(a, b) {
  if (typeof a !== 'string' || typeof b !== 'string') return false;
  return timingSafeEqualBuffers(sha256Digest(a), sha256Digest(b));
}

/** Código bruto de 8 caracteres do alfabeto do contrato (40 bits). */
export function generatePairCodeRaw() {
  let out = '';
  for (let i = 0; i < PAIR_CODE_LENGTH; i += 1) out += PAIR_ALPHABET[crypto.randomInt(PAIR_ALPHABET.length)];
  return out;
}

export function formatPairCode(raw) {
  return `${raw.slice(0, 4)}-${raw.slice(4)}`;
}

/**
 * Normaliza código digitado: aceita minúsculas, com/sem hífen e espaços.
 * Retorna os 8 caracteres canônicos ou null se não for um código bem formado.
 */
export function normalizePairCode(input) {
  if (typeof input !== 'string') return null;
  const raw = input.toUpperCase().replace(/[\s-]+/g, '');
  if (raw.length !== PAIR_CODE_LENGTH) return null;
  for (const ch of raw) if (!PAIR_ALPHABET.includes(ch)) return null;
  return raw;
}

/** Extrai o token de `Authorization: Bearer <token>` (esquema case-insensitive). */
export function parseBearer(header) {
  if (typeof header !== 'string') return null;
  const match = /^Bearer[ \t]+(\S+)[ \t]*$/i.exec(header.trim());
  return match ? match[1] : null;
}

/**
 * Sanitiza texto vindo de fora (nome de dispositivo, nome do agente):
 * remove controles e marcas bidirecionais, normaliza NFC, colapsa espaços e
 * limita por code points (sem quebrar pares surrogate).
 */
export function sanitizeText(value, { max = 64, fallback = '' } = {}) {
  if (typeof value !== 'string') return fallback;
  let text = value.normalize('NFC').replace(CONTROL_CHARS_RE, ' ').replace(/\s+/g, ' ').trim();
  const points = Array.from(text);
  if (points.length > max) text = points.slice(0, max).join('').trim();
  return text.length > 0 ? text : fallback;
}

export function sanitizeDeviceName(value) {
  return sanitizeText(value, { max: 64, fallback: 'Dispositivo' });
}

/** Plataforma do dispositivo: minúscula, [a-z0-9_-], até 24 chars; padrão "ios". */
export function sanitizePlatform(value) {
  if (typeof value !== 'string') return 'ios';
  const cleaned = value.normalize('NFKC').toLowerCase().replace(/[^a-z0-9_-]/g, '').slice(0, 24);
  return cleaned.length > 0 ? cleaned : 'ios';
}

/** Plataforma informada pelo agente no poll: minúscula, [a-z0-9_-], até 24; padrão "". */
export function sanitizeAgentPlatform(value) {
  if (typeof value !== 'string') return '';
  return value.normalize('NFKC').toLowerCase().replace(/[^a-z0-9_-]/g, '').slice(0, 24);
}

export function isValidAgentId(value) {
  return typeof value === 'string' && AGENT_ID_RE.test(value);
}

export function isValidTurnId(value) {
  return typeof value === 'string' && TURN_ID_RE.test(value);
}

export function isValidEventType(value) {
  return typeof value === 'string' && EVENT_TYPE_RE.test(value);
}

/** Normaliza endereço IP removendo prefixo IPv4-mapeado em IPv6. */
export function normalizeIp(address) {
  if (typeof address !== 'string') return 'unknown';
  let ip = address.trim();
  if (ip.startsWith('[') && ip.endsWith(']')) ip = ip.slice(1, -1);
  if (ip.toLowerCase().startsWith('::ffff:')) ip = ip.slice(7);
  if (ip.length === 0 || ip.length > 64) return 'unknown';
  return ip;
}

/**
 * IP do cliente para rate-limit.
 * Sem trustProxy: usa o socket (não confia em cabeçalhos).
 * Com trustProxy: usa a ÚLTIMA entrada de X-Forwarded-For (a acrescentada pelo
 * proxy confiável mais próximo); entradas anteriores podem ser forjadas pelo cliente.
 */
export function clientIp(req, trustProxy = false) {
  const remote = normalizeIp(req.socket && req.socket.remoteAddress);
  if (!trustProxy) return remote;
  const header = req.headers['x-forwarded-for'];
  if (typeof header === 'string' && header.trim().length > 0) {
    const parts = header.split(',').map((p) => p.trim()).filter(Boolean);
    const last = parts[parts.length - 1];
    if (last && PRETTY_IP_RE.test(last)) return normalizeIp(last);
  }
  return remote;
}

/** Remove CR/LF/NUL de valor de cabeçalho e limita o tamanho. */
export function cleanHeaderValue(value, maxLength = 2048) {
  if (typeof value !== 'string') return null;
  const clean = value.replace(/[\r\n\0]/g, ' ').trim();
  if (clean.length === 0) return null;
  return clean.slice(0, maxLength);
}

export function clampInteger(value, min, max, fallback) {
  const n = typeof value === 'number' && Number.isFinite(value) ? Math.trunc(value) : fallback;
  return Math.min(max, Math.max(min, n));
}

export function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export function isoTimestamp(ms) {
  return new Date(ms).toISOString();
}
