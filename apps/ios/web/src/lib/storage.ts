/**
 * Persistência local.
 * - Credenciais (token, URL, metadados): Keychain via bridge nativo quando
 *   `window.__ZERITH_NATIVE__ === true`; fallback localStorage (web/PWA/preview).
 * - Preferências (tema, hápticos) e cache de sessões: localStorage.
 */

import {
  hasNativeBridge,
  isNative,
  nativeDeleteSecret,
  nativeGetSecret,
  nativeSetSecret,
} from './bridge';
import { normalizeBaseUrl } from './gatewayClient';
import type { DeviceInfo, SessionSummary, TurnMode } from './types';

export const SECRET_KEYS = {
  deviceToken: 'zerith.deviceToken',
  gatewayUrl: 'zerith.gatewayUrl',
  device: 'zerith.device',
  pendingPair: 'zerith.pendingPair',
} as const;

export const PREF_KEYS = {
  theme: 'zerith.theme',
  haptics: 'zerith.haptics',
  appLock: 'zerith.appLock',
  appLockTimeout: 'zerith.appLockTimeout',
  lastGateway: 'zerith.lastGateway',
  cacheSessions: 'zerith.cache.sessions',
  cacheBootstrap: 'zerith.cache.bootstrap',
  voiceTtsModel: 'zerith.voice.ttsModel',
  voiceSttModel: 'zerith.voice.sttModel',
  voiceApproval: 'zerith.voice.approval',
  voiceContinuous: 'zerith.voice.continuous',
  voiceGeminiLive: 'zerith.voice.geminiLive',
  voiceGeminiVoice: 'zerith.voice.geminiVoice',
  voiceOrbStyle: 'zerith.voice.orbStyle',
  voiceNarration: 'zerith.voice.narration',
  voiceModel: 'zerith.voice.model',
  voiceSessionId: 'zerith.voice.sessionId',
  voiceContextCache: 'zerith.voice.contextCache',
  voiceMetrics: 'zerith.voice.metrics',
  turnMode: 'zerith.turnMode',
} as const;

export interface StoredCredentials {
  baseUrl: string;
  deviceToken: string;
  deviceMeta: DeviceInfo | null;
  /** de onde veio (para debug/README) */
  source: 'keychain' | 'localStorage';
}

function safeGet(key: string): string | null {
  try {
    return window.localStorage.getItem(key);
  } catch {
    return null;
  }
}

function safeSet(key: string, value: string): void {
  try {
    window.localStorage.setItem(key, value);
  } catch {
    /* armazenamento indisponível (modo privado) — seguimos em memória */
  }
}

function safeRemove(key: string): void {
  try {
    window.localStorage.removeItem(key);
  } catch {
    /* noop */
  }
}

function parseDevice(raw: string | null | undefined): DeviceInfo | null {
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw);
    if (parsed && typeof parsed === 'object') return parsed as DeviceInfo;
  } catch {
    /* noop */
  }
  return null;
}

/**
 * Lê as credenciais salvas. No app nativo, tenta SEMPRE o Keychain primeiro
 * (getSecret); se o bridge não existir ou o Keychain falhar, cai no fallback
 * localStorage. `null` = não pareado.
 */
export async function loadCredentials(): Promise<StoredCredentials | null> {
  const native = isNative() && hasNativeBridge();
  if (native) {
    try {
      const [token, baseUrlRaw, deviceRaw] = await Promise.all([
        nativeGetSecret(SECRET_KEYS.deviceToken).catch(() => undefined),
        nativeGetSecret(SECRET_KEYS.gatewayUrl).catch(() => undefined),
        nativeGetSecret(SECRET_KEYS.device).catch(() => undefined),
      ]);
      // undefined = falha do Keychain → fallback pontual; null/'' = não existe.
      if (token !== undefined) {
        const baseUrl = normalizeBaseUrl(baseUrlRaw || '');
        if (token && baseUrl) {
          // Purga eventuais credenciais em texto puro deixadas por versões antigas.
          safeRemove(SECRET_KEYS.deviceToken);
          safeRemove(SECRET_KEYS.gatewayUrl);
          safeRemove(SECRET_KEYS.device);
          return { baseUrl, deviceToken: token, deviceMeta: parseDevice(deviceRaw ?? null), source: 'keychain' };
        }
        return null;
      }
    } catch {
      /* cai no fallback */
    }
  }
  const token = safeGet(SECRET_KEYS.deviceToken);
  const baseUrl = normalizeBaseUrl(safeGet(SECRET_KEYS.gatewayUrl) || '');
  if (token && baseUrl) {
    return { baseUrl, deviceToken: token, deviceMeta: parseDevice(safeGet(SECRET_KEYS.device)), source: 'localStorage' };
  }
  return null;
}

/** Salva credenciais no Keychain (nativo) sem espelho em texto puro no localStorage; fallback para localStorage na web/PWA. */
export async function saveCredentials(creds: StoredCredentials): Promise<void> {
  const baseUrl = normalizeBaseUrl(creds.baseUrl);
  const deviceRaw = creds.deviceMeta ? JSON.stringify(creds.deviceMeta) : '';
  safeSet(PREF_KEYS.lastGateway, baseUrl);
  if (isNative() && hasNativeBridge()) {
    try {
      await Promise.all([
        nativeSetSecret(SECRET_KEYS.deviceToken, creds.deviceToken),
        nativeSetSecret(SECRET_KEYS.gatewayUrl, baseUrl),
        creds.deviceMeta ? nativeSetSecret(SECRET_KEYS.device, deviceRaw) : Promise.resolve(true),
      ]);
      safeRemove(SECRET_KEYS.deviceToken);
      safeRemove(SECRET_KEYS.gatewayUrl);
      safeRemove(SECRET_KEYS.device);
      return;
    } catch {
      /* Keychain indisponível: cai no fallback localStorage */
    }
  }
  safeSet(SECRET_KEYS.deviceToken, creds.deviceToken);
  safeSet(SECRET_KEYS.gatewayUrl, baseUrl);
  if (creds.deviceMeta) safeSet(SECRET_KEYS.device, deviceRaw);
}

/** Remove credenciais do Keychain e do localStorage. */
export async function clearCredentials(): Promise<void> {
  safeRemove(SECRET_KEYS.deviceToken);
  safeRemove(SECRET_KEYS.gatewayUrl);
  safeRemove(SECRET_KEYS.device);
  safeRemove(PREF_KEYS.cacheSessions);
  safeRemove(PREF_KEYS.cacheBootstrap);
  if (isNative() && hasNativeBridge()) {
    try {
      await Promise.all([
        nativeDeleteSecret(SECRET_KEYS.deviceToken).catch(() => false),
        nativeDeleteSecret(SECRET_KEYS.gatewayUrl).catch(() => false),
        nativeDeleteSecret(SECRET_KEYS.device).catch(() => false),
      ]);
    } catch {
      /* noop */
    }
  }
}

// ── Preferências ────────────────────────────────────────────────────────────
export function getPref(key: string): string | null {
  return safeGet(key);
}

export function setPref(key: string, value: string): void {
  safeSet(key, value);
}

export function removePref(key: string): void {
  safeRemove(key);
}

/**
 * Voice runs like the PC does: routine work goes ahead and only what is
 * dangerous asks. A mode the user picked in the app still wins.
 */
export function getVoiceTurnMode(): TurnMode {
  return safeGet(PREF_KEYS.turnMode) ? getTurnMode() : 'autoSafe';
}

export function getTurnMode(): TurnMode {
  const raw = safeGet(PREF_KEYS.turnMode);
  if (raw === 'acceptEdits' || raw === 'plan' || raw === 'autoSafe') {
    return raw;
  }
  return 'default';
}

// ── Cache offline de sessões/bootstrap (para Home e Ajustes) ────────────────
interface SessionCache {
  baseUrl: string;
  savedAt: number;
  sessions: SessionSummary[];
}

export function cacheSessions(baseUrl: string, sessions: SessionSummary[]): void {
  try {
    const payload: SessionCache = { baseUrl, savedAt: Date.now(), sessions: sessions.slice(0, 60) };
    safeSet(PREF_KEYS.cacheSessions, JSON.stringify(payload));
  } catch {
    /* noop */
  }
}

export function readCachedSessions(baseUrl: string): { sessions: SessionSummary[]; savedAt: number } | null {
  const raw = safeGet(PREF_KEYS.cacheSessions);
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw) as SessionCache;
    if (parsed && parsed.baseUrl === baseUrl && Array.isArray(parsed.sessions)) {
      return { sessions: parsed.sessions, savedAt: parsed.savedAt || 0 };
    }
  } catch {
    /* noop */
  }
  return null;
}

export function cacheBootstrap(baseUrl: string, bootstrap: unknown): void {
  try {
    safeSet(PREF_KEYS.cacheBootstrap, JSON.stringify({ baseUrl, savedAt: Date.now(), bootstrap }));
  } catch {
    /* noop */
  }
}

export function readCachedBootstrap<T>(baseUrl: string): T | null {
  const raw = safeGet(PREF_KEYS.cacheBootstrap);
  if (!raw) return null;
  try {
    const parsed = JSON.parse(raw);
    if (parsed && parsed.baseUrl === baseUrl && parsed.bootstrap) return parsed.bootstrap as T;
  } catch {
    /* noop */
  }
  return null;
}

export function clearLocalSessionCache(): void {
  safeRemove(PREF_KEYS.cacheSessions);
  safeRemove(PREF_KEYS.cacheBootstrap);
}
