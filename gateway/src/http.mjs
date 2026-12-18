// Helpers HTTP: CORS, respostas JSON, leitura de corpo com limite e timeout.
import { timingSafeEqualBuffers, sha256DigestOfBuffer } from './util.mjs';

/** Cabeçalhos CORS exigidos pelo contrato (docs/mobile-protocol.md §Rotas do gateway). */
export const CORS_HEADERS = Object.freeze({
  'Access-Control-Allow-Origin': '*',
  'Access-Control-Allow-Headers': 'Authorization, Content-Type, Last-Event-ID, Accept, Cache-Control',
  'Access-Control-Allow-Methods': 'GET,POST,PATCH,DELETE,OPTIONS',
  'Access-Control-Expose-Headers': 'Content-Type',
});

/**
 * Cabeçalhos de segurança presentes em TODAS as respostas do gateway
 * (docs/mobile-extensions.md §Gateway — dispositivos pareados).
 */
export const SECURITY_HEADERS = Object.freeze({
  'X-Content-Type-Options': 'nosniff',
  'X-Frame-Options': 'DENY',
  'Referrer-Policy': 'no-referrer',
  'Permissions-Policy': 'camera=(),microphone=(),geolocation=()',
});

/**
 * Cabeçalhos de segurança para a URL pública configurada: inclui HSTS somente
 * quando `publicUrl` usa https (em produção; HTTP puro de dev/testes não envia).
 */
export function securityHeadersFor(publicUrl) {
  const headers = { ...SECURITY_HEADERS };
  if (typeof publicUrl === 'string' && /^https:\/\//i.test(publicUrl)) {
    headers['Strict-Transport-Security'] = 'max-age=31536000';
  }
  return headers;
}

/** Resposta JSON com CORS, segurança, no-store e Content-Length. Nunca lança. */
export function sendJson(res, status, payload, extraHeaders = {}) {
  if (!res || res.writableEnded || res.destroyed) return false;
  let body;
  try {
    body = JSON.stringify(payload);
    if (body === undefined) body = 'null';
  } catch {
    status = 500;
    body = '{"error":"Erro interno do gateway","code":"internal_error"}';
  }
  const buf = Buffer.from(body, 'utf8');
  const headers = {
    ...CORS_HEADERS,
    ...SECURITY_HEADERS,
    'Content-Type': 'application/json; charset=utf-8',
    'Content-Length': String(buf.length),
    'Cache-Control': 'no-store',
    ...extraHeaders,
  };
  try {
    res.socket?.setNoDelay?.(true);
    res.writeHead(status, headers);
    res.end(buf);
    return true;
  } catch {
    return false;
  }
}

/** Resposta vazia (204 por padrão), com CORS e cabeçalhos de segurança. Nunca lança. */
export function sendEmpty(res, status = 204, extraHeaders = {}) {
  if (!res || res.writableEnded || res.destroyed) return false;
  const headers = { ...CORS_HEADERS, ...SECURITY_HEADERS, 'Cache-Control': 'no-store', ...extraHeaders };
  try {
    res.writeHead(status, headers);
    res.end();
    return true;
  } catch {
    return false;
  }
}

export class HttpError extends Error {
  constructor(status, code, message, extraHeaders = {}) {
    super(message);
    this.status = status;
    this.code = code;
    this.extraHeaders = extraHeaders;
  }
}

/**
 * Lê o corpo da requisição com limite de bytes e timeout.
 * Retorna sempre um objeto (nunca rejeita):
 *   {ok:true, buffer}
 *   {ok:false, reason:'too_large'|'timeout'|'aborted', status?}
 * O handler é responsável por responder e drenar o socket quando aplicável.
 */
export function readBody(req, { maxBytes = 2 * 1024 * 1024, timeoutMs = 30000 } = {}) {
  return new Promise((resolve) => {
    let settled = false;
    let size = 0;
    const chunks = [];
    let timer = null;

    const declared = req.headers['content-length'];
    if (typeof declared === 'string' && /^\d+$/.test(declared.trim())) {
      const declaredBytes = Number(declared.trim());
      if (Number.isFinite(declaredBytes) && declaredBytes > maxBytes) {
        resolve({ ok: false, reason: 'too_large', declaredBytes });
        return;
      }
    }
    if (req.readableEnded) {
      resolve({ ok: true, buffer: Buffer.alloc(0) });
      return;
    }

    const cleanup = () => {
      if (timer) { clearTimeout(timer); timer = null; }
      req.removeListener('data', onData);
      req.removeListener('end', onEnd);
      req.removeListener('error', onError);
      req.removeListener('aborted', onAborted);
      req.removeListener('close', onClose);
    };
    const finish = (result) => {
      if (settled) return;
      settled = true;
      cleanup();
      resolve(result);
    };
    const onData = (chunk) => {
      if (settled) return;
      const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
      size += buf.length;
      if (size > maxBytes) {
        finish({ ok: false, reason: 'too_large' });
        return;
      }
      chunks.push(buf);
    };
    const onEnd = () => finish({ ok: true, buffer: Buffer.concat(chunks, size) });
    const onError = () => finish({ ok: false, reason: 'aborted' });
    const onAborted = () => finish({ ok: false, reason: 'aborted' });
    const onClose = () => { if (!settled) finish({ ok: false, reason: 'aborted' }); };

    req.on('data', onData);
    req.on('end', onEnd);
    req.on('error', onError);
    req.on('aborted', onAborted);
    req.on('close', onClose);
    if (timeoutMs > 0) {
      timer = setTimeout(() => finish({ ok: false, reason: 'timeout' }), timeoutMs);
      if (typeof timer.unref === 'function') timer.unref();
    }
  });
}

/** Divide um buffer de stream em eventos SSE (`\n\n`), tolerando `\r\n`. */
export function parseSseBlock(block) {
  const lines = block.split(/\r?\n/);
  let id = null;
  let event = 'message';
  const dataLines = [];
  let isComment = true;
  for (const line of lines) {
    if (line === '') continue;
    if (line.startsWith(':')) continue;
    isComment = false;
    const idx = line.indexOf(':');
    const field = idx === -1 ? line : line.slice(0, idx);
    let value = idx === -1 ? '' : line.slice(idx + 1);
    if (value.startsWith(' ')) value = value.slice(1);
    if (field === 'id') id = value;
    else if (field === 'event') event = value;
    else if (field === 'data') dataLines.push(value);
  }
  if (isComment) return null;
  return { id, event, data: dataLines.join('\n') };
}

/** Utilitário de teste/CLI: compara SHA-256 de dois buffers em tempo constante. */
export function constantTimeEqual(a, b) {
  return timingSafeEqualBuffers(sha256DigestOfBuffer(Buffer.from(a)), sha256DigestOfBuffer(Buffer.from(b)));
}
