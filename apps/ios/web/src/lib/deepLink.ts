/**
 * Deep links de pareamento:
 *   zerith://pair?d=<base64url sem padding de {"v":1,"url":...,"code":...}>
 *   zerith://pair?url=<gateway>&code=<XXXX-XXXX>
 * O shell nativo entrega a URL crua em window.__zerithDeepLink(url); também
 * aceitamos colar o deep link nos campos do onboarding.
 */

import { formatPairCode, normalizeBaseUrl, validatePairCode } from './gatewayClient';

export interface ParsedDeepLink {
  kind: 'deeplink' | 'code' | 'url' | 'unknown';
  url?: string;
  code?: string;
  error?: string;
}

function decodeBase64Url(input: string): string | null {
  try {
    const cleaned = input.replace(/\s+/g, '').replace(/-/g, '+').replace(/_/g, '/');
    const padded = cleaned + '='.repeat((4 - (cleaned.length % 4)) % 4);
    const binary = atob(padded);
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i);
    return new TextDecoder('utf-8').decode(bytes);
  } catch {
    return null;
  }
}

function parsePairUrl(rawUrl: string): ParsedDeepLink {
  let url: URL;
  try {
    url = new URL(rawUrl);
  } catch {
    return { kind: 'unknown', error: 'Deep link inválido.' };
  }
  if (url.protocol !== 'zerith:') return { kind: 'unknown', error: 'Deep link inválido.' };
  const d = url.searchParams.get('d');
  if (d) {
    const decoded = decodeBase64Url(d);
    if (!decoded) return { kind: 'deeplink', error: 'Não foi possível ler o deep link. Gere um novo QR no PC.' };
    try {
      const payload = JSON.parse(decoded);
      const gatewayUrl = normalizeBaseUrl(String(payload.url || payload.gatewayUrl || ''));
      const code = formatPairCode(String(payload.code || ''));
      if (!gatewayUrl || !code) return { kind: 'deeplink', error: 'O deep link está incompleto. Gere um novo QR no PC.' };
      return { kind: 'deeplink', url: gatewayUrl, code };
    } catch {
      return { kind: 'deeplink', error: 'Não foi possível ler o deep link. Gere um novo QR no PC.' };
    }
  }
  const gateway = url.searchParams.get('url') || url.searchParams.get('gateway') || url.searchParams.get('gatewayUrl');
  const code = url.searchParams.get('code');
  if (gateway || code) {
    const normalizedUrl = gateway ? normalizeBaseUrl(gateway) : undefined;
    const formatted = code ? formatPairCode(code) : undefined;
    if (gateway && !normalizedUrl) return { kind: 'deeplink', error: 'A URL do gateway no deep link é inválida.' };
    if (!formatted && !normalizedUrl) return { kind: 'deeplink', error: 'O deep link está incompleto.' };
    return { kind: 'deeplink', url: normalizedUrl, code: formatted || undefined };
  }
  return { kind: 'deeplink', error: 'Deep link não reconhecido. Use o QR gerado por `zerith mobile pair`.' };
}

/** Interpreta um texto colado/escaneado: deep link, URL ou código. */
export function parsePairingInput(input: string): ParsedDeepLink {
  const text = (input || '').trim();
  if (!text) return { kind: 'unknown' };
  const linkMatch = text.match(/zerith:\/\/\S+/i);
  if (linkMatch) return parsePairUrl(linkMatch[0]);
  if (/^https?:\/\//i.test(text)) {
    // Pode ser a URL do gateway; se tiver cara de deep link em query, tenta.
    if (/[?&](d|code)=/i.test(text)) {
      const asPair = `zerith://pair?${text.split('?')[1]}`;
      const parsed = parsePairUrl(asPair);
      if (parsed.url || parsed.code || parsed.error) return parsed;
    }
    const normalized = normalizeBaseUrl(text);
    if (normalized) return { kind: 'url', url: normalized };
    return { kind: 'unknown', error: 'URL inválida. Use algo como https://zerith.seudominio.com.' };
  }
  const codeCandidate = text.replace(/[\s-]/g, '');
  if (/^[A-Za-z0-9]{4,8}$/.test(codeCandidate)) {
    return { kind: 'code', code: formatPairCode(text) };
  }
  return { kind: 'unknown', error: 'Não reconhecemos um código ou deep link válido.' };
}

export function isValidParsedPair(parsed: ParsedDeepLink): boolean {
  return Boolean(parsed.url) || Boolean(parsed.code);
}

/** Código completo e válido? Usado ao colar um código solto. */
export function isCompleteCode(code: string | undefined): boolean {
  if (!code) return false;
  return validatePairCode(code).ok;
}

// ── Registro do handler global (antes do React renderizar) ──────────────────
type DeepLinkHandler = (rawUrl: string) => void;
let handler: DeepLinkHandler | null = null;
let pendingUrl: string | null = null;

interface DeepLinkWindow extends Window {
  __zerithDeepLink?: (url: string) => boolean;
  __ZERITH_INITIAL_DEEPLINK__?: string | null;
}

/** Instala window.__zerithDeepLink. Deve ser chamado no boot, antes do React. */
export function installDeepLinkHandler(): void {
  const w = window as DeepLinkWindow;
  w.__zerithDeepLink = (url: string) => {
    if (typeof url !== 'string' || !url.trim()) return false;
    if (handler) {
      try {
        handler(url);
      } catch {
        pendingUrl = url;
      }
    } else {
      pendingUrl = url;
    }
    return true;
  };
  if (typeof w.__ZERITH_INITIAL_DEEPLINK__ === 'string' && w.__ZERITH_INITIAL_DEEPLINK__.trim()) {
    pendingUrl = w.__ZERITH_INITIAL_DEEPLINK__.trim();
  }
}

/** O App registra seu handler; se havia um deep link na fila, ele é entregue já. */
export function setDeepLinkHandler(cb: DeepLinkHandler): void {
  handler = cb;
  if (pendingUrl) {
    const url = pendingUrl;
    pendingUrl = null;
    queueMicrotask(() => cb(url));
  }
}

export function takePendingDeepLink(): string | null {
  const url = pendingUrl;
  pendingUrl = null;
  return url;
}
