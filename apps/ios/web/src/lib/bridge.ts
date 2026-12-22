/**
 * Bridge nativo (WKWebView) — contrato congelado com o shell Swift (ios-native).
 *
 * Detecção:  window.__ZERITH_NATIVE__ === true  (boolean injetado em documentStart)
 * Chamada:   window.webkit.messageHandlers.zerith.postMessage({ id, action, ...params })
 * Resposta:  window.__zerithBridgeResolve(id, resultJsonString)
 *            resultJsonString = {"ok":true,"value":...,"data":...}
 *                            ou {"ok":false,"cancelled"?:true,"error":{code,message},"code","message"}
 * Eventos:   window.__zerithDeepLink(url) · window.__zerithNativeLifecycle(state)
 *
 * Tudo é tolerante à ausência do bridge: fora do app nativo usamos fallbacks
 * (localStorage, clipboard do navegador, avisos na UI).
 */

import type { DeviceInfo } from './types';

export type HapticStyle = 'light' | 'medium' | 'heavy' | 'soft' | 'rigid' | 'success' | 'warning' | 'error' | 'selection';

export type NativeAction =
  | 'authenticate'
  | 'getSecret'
  | 'setSecret'
  | 'deleteSecret'
  | 'haptic'
  | 'scanQR'
  | 'share'
  | 'openUrl'
  | 'openTerminal'
  | 'getDeviceInfo'
  | 'setBadge'
  | 'clearBadge'
  | 'notifyLocal'
  | 'setVoiceOrbVisible'
  | 'voiceStart'
  | 'voiceStop'
  | 'voiceSpeak'
  | 'voicePlayAudio'
  | 'voiceSetConfig'
  | 'voiceCancelSpeech'
  | 'voiceSetState'
  | 'voiceSetApproval'
  | 'voiceStartLive'
  | 'voiceStopLive'
  | 'voiceLiveToolResult'
  | 'voiceLiveUnavailable'
  | 'voiceLiveCue'
  | 'voiceSetToolActivity'
  | 'appReady';

export interface NativeDeviceInfo {
  native: boolean;
  platform: string;
  model: string;
  name: string;
  systemName: string;
  systemVersion: string;
  appVersion: string;
  build: string;
  bundleId: string;
  locale: string;
  /** v1.2 — biometria/senha do aparelho (campos extras; opcionais para shells antigos). */
  biometryAvailable?: boolean;
  biometryType?: 'faceId' | 'touchId' | 'none';
  passcodeAvailable?: boolean;
}

// ── v1.2 — autenticação local (Face ID / Touch ID / senha do aparelho) ─────
export type BiometryType = 'faceId' | 'touchId' | 'passcode' | 'none';
export type AuthErrorCode = 'cancelled' | 'unavailable' | 'denied' | 'failed';

export interface NativeAuthResult {
  ok: boolean;
  biometryType: BiometryType;
  code?: AuthErrorCode;
  message?: string;
  cancelled?: boolean;
}

/**
 * Pede autenticação local ao shell (LocalAuthentication `.deviceOwnerAuthentication`).
 * Nunca lança: cancelamento → {ok:false, code:'cancelled'}; indisponível → 'unavailable'.
 */
export async function nativeAuthenticate(reason?: string): Promise<NativeAuthResult> {
  if (!hasNativeBridge()) {
    return { ok: false, code: 'unavailable', biometryType: 'none', message: 'Autenticação nativa indisponível.' };
  }
  try {
    const res = await callNative<{ ok: boolean; biometryType: BiometryType }>('authenticate', reason ? { reason } : {}, 120_000);
    return { ok: true, biometryType: res?.biometryType ?? 'passcode' };
  } catch (err) {
    if (err instanceof BridgeError) {
      const code = (['cancelled', 'unavailable', 'denied', 'failed'].includes(err.code) ? err.code : 'failed') as AuthErrorCode;
      return { ok: false, code, biometryType: 'none', message: err.message, cancelled: err.cancelled || err.code === 'cancelled' };
    }
    return { ok: false, code: 'failed', biometryType: 'none', message: 'Não foi possível autenticar.' };
  }
}

export function authButtonLabel(biometry?: BiometryType | null): string {
  if (biometry === 'faceId') return 'Desbloquear com Face ID';
  if (biometry === 'touchId') return 'Desbloquear com Touch ID';
  return 'Desbloquear';
}

export interface BridgeErrorShape {
  code: string;
  message: string;
  cancelled?: boolean;
}

export class BridgeError extends Error {
  readonly code: string;
  readonly cancelled: boolean;
  constructor(code: string, message?: string, cancelled = false) {
    super(message || code);
    this.name = 'BridgeError';
    this.code = code;
    this.cancelled = cancelled;
  }
}

export class BridgeUnavailableError extends BridgeError {
  constructor() {
    super('unavailable', 'Bridge nativo indisponível.');
    this.name = 'BridgeUnavailableError';
  }
}

interface PendingCall {
  resolve: (value: any) => void;
  reject: (error: BridgeError) => void;
  timer: ReturnType<typeof setTimeout> | null;
}

const pending = new Map<string, PendingCall>();
let requestCounter = 0;
let listenersInstalled = false;

interface NativeWindow extends Window {
  __ZERITH_NATIVE__?: boolean;
  __zerithNativePlatform?: string;
  __ZERITH_DEMO__?: boolean;
  __ZERITH_APP_VERSION__?: string;
  __ZERITH_BUILD__?: string;
  __zerithBridgeResolve?: (idOrPayload: any, result?: any) => void;
  __zerithBridge?: { postMessage?: (msg: any) => void };
  __ZERITH_NATIVE__legacy?: unknown;
  webkit?: {
    messageHandlers?: Record<string, { postMessage?: (message: any) => void } | undefined>;
  };
}

export function nativeWindow(): NativeWindow {
  return window as unknown as NativeWindow;
}

/** true somente no app nativo (o global é boolean `true`). */
export function isNative(): boolean {
  return nativeWindow().__ZERITH_NATIVE__ === true;
}

/** Handler WKWebView disponível? (`window.webkit.messageHandlers.zerith.postMessage`) */
export function getNativeTransport(): ((message: any) => void) | null {
  const w = nativeWindow();
  const handler = w.webkit?.messageHandlers?.zerith;
  if (handler && typeof handler.postMessage === 'function') {
    return handler.postMessage.bind(handler);
  }
  // fallbacks defensivos para builds antigos/testes; nunca assumimos que
  // __ZERITH_NATIVE__ (boolean) tenha métodos.
  const legacy = w.__ZERITH_NATIVE__ as unknown as { postMessage?: (m: any) => void } | undefined;
  if (legacy && typeof legacy === 'object' && typeof legacy.postMessage === 'function') {
    return legacy.postMessage.bind(legacy);
  }
  const bridge = w.__zerithBridge;
  if (bridge && typeof bridge.postMessage === 'function') {
    return bridge.postMessage.bind(bridge);
  }
  return null;
}

export function hasNativeBridge(): boolean {
  return getNativeTransport() !== null;
}

function settle(id: string, rawResult: any): void {
  const idStr = typeof id === 'string' ? id : String(id);
  const call = pending.get(idStr);
  if (!call) return;
  pending.delete(idStr);
  if (call.timer) clearTimeout(call.timer);
  let result: any = rawResult;
  if (typeof result === 'string') {
    try {
      result = JSON.parse(result);
    } catch {
      call.resolve(result);
      return;
    }
  }
  if (result && typeof result === 'object' && typeof result.id === 'string' && !('ok' in result) && 'value' in result) {
    call.resolve(result.value);
    return;
  }
  if (result && typeof result === 'object' && result.ok === true) {
    call.resolve('value' in result ? result.value : result.data);
    return;
  }
  if (result && typeof result === 'object') {
    const err = result.error && typeof result.error === 'object' ? result.error : {};
    const code = String(err.code || result.code || 'native_error');
    const message = String(err.message || result.message || 'A ação nativa não foi concluída.');
    call.reject(new BridgeError(code, message, result.cancelled === true || code === 'cancelled'));
    return;
  }
  call.resolve(result);
}

/** Instala `window.__zerithBridgeResolve` uma única vez (chamado no boot). */
export function installBridgeResolver(): void {
  if (listenersInstalled) return;
  listenersInstalled = true;
  const w = nativeWindow();
  w.__zerithBridgeResolve = (idOrPayload: any, result?: any) => {
    if (idOrPayload && typeof idOrPayload === 'object' && typeof idOrPayload.id === 'string') {
      settle(idOrPayload.id, idOrPayload);
      return;
    }
    settle(idOrPayload, result);
  };
}

function nextId(): string {
  requestCounter += 1;
  return `req-${Date.now().toString(36)}-${requestCounter}`;
}

/**
 * Envia uma ação ao shell. Rejeita com BridgeUnavailableError quando não há
 * handler nativo; rejeita com BridgeError(code) quando o Swift responde ok:false.
 */
export function callNative<T = any>(
  action: NativeAction,
  params: Record<string, unknown> = {},
  timeoutMs = 15_000,
): Promise<T> {
  installBridgeResolver();
  const transport = getNativeTransport();
  if (!transport) return Promise.reject(new BridgeUnavailableError());
  const id = nextId();
  return new Promise<T>((resolve, reject) => {
    const timer =
      timeoutMs > 0
        ? setTimeout(() => {
            pending.delete(id);
            reject(new BridgeError('timeout', 'O app nativo não respondeu a tempo.'));
          }, timeoutMs)
        : null;
    pending.set(id, { resolve, reject, timer });
    try {
      transport({ id, action, ...params });
    } catch {
      pending.delete(id);
      if (timer) clearTimeout(timer);
      reject(new BridgeError('transport_error', 'Não foi possível falar com o app nativo.'));
    }
  });
}

// ── Ações de alto nível ─────────────────────────────────────────────────────

/** Dispara háptico se houver bridge nativo; nunca rejeita. */
export function nativeHaptic(style: HapticStyle = 'light'): void {
  if (!hasNativeBridge()) return;
  void callNative('haptic', { style, kind: style }, 3000).catch(() => undefined);
}

export async function nativeGetSecret(key: string): Promise<string | null> {
  const value = await callNative<string | null>('getSecret', { key }, 3500);
  if (value === null || value === undefined) return null;
  return typeof value === 'string' ? value : String(value);
}

export async function nativeSetSecret(key: string, value: string): Promise<boolean> {
  await callNative('setSecret', { key, value }, 5000);
  return true;
}

export async function nativeDeleteSecret(key: string): Promise<boolean> {
  await callNative('deleteSecret', { key }, 5000);
  return true;
}

export interface ScanResult {
  ok: boolean;
  value?: string;
  code?: string;
}

/** Abre o scanner nativo (QR). Resolve com o texto lido; cancelamento → {ok:false, code:'cancelled'}. */
export async function nativeScanQR(): Promise<ScanResult> {
  try {
    const value = await callNative<string>('scanQR', {}, 120_000);
    return { ok: true, value: typeof value === 'string' ? value : String(value ?? '') };
  } catch (err) {
    if (err instanceof BridgeError) return { ok: false, code: err.code };
    return { ok: false, code: 'scan_failed' };
  }
}

export async function nativeShare(payload: { title?: string; text?: string; url?: string }): Promise<boolean> {
  await callNative('share', payload, 20_000);
  return true;
}

export async function nativeOpenUrl(url: string): Promise<boolean> {
  await callNative('openUrl', { url }, 10_000);
  return true;
}

export async function nativeGetDeviceInfo(): Promise<NativeDeviceInfo | null> {
  if (!hasNativeBridge()) return null;
  try {
    const info = await callNative<NativeDeviceInfo>('getDeviceInfo', {}, 5000);
    if (info && typeof info === 'object') return info;
    return null;
  } catch {
    return null;
  }
}

/** Avisa o shell que o handler de deep link já está registrado; o pendente é entregue antes de resolver. */
export async function nativeAppReady(): Promise<{ demo?: boolean; launchUrl?: string | null } | null> {
  if (!hasNativeBridge()) return null;
  try {
    const res = await callNative<{ demo?: boolean; launchUrl?: string | null }>('appReady', {}, 6000);
    return res && typeof res === 'object' ? res : null;
  } catch {
    return null;
  }
}

export function nativeAppVersion(): string {
  const w = nativeWindow();
  return w.__ZERITH_APP_VERSION__ || '1.0.0';
}

export function nativeBuild(): string {
  const w = nativeWindow();
  return w.__ZERITH_BUILD__ || '1';
}

/** Nome do dispositivo para o pareamento (best-effort). */
export async function nativeDeviceName(): Promise<string> {
  const info = await nativeGetDeviceInfo();
  if (info?.name) return info.name;
  if (info?.model) return info.model;
  return 'iPhone';
}

export type NativeLifecycleState = 'active' | 'inactive' | 'background';
const lifecycleListeners = new Set<(state: NativeLifecycleState) => void>();
let lastLifecycle: NativeLifecycleState = 'active';

/** Instala `window.__zerithNativeLifecycle` (o shell chama ao ir para background/voltar). */
export function installNativeLifecycle(): void {
  const w = nativeWindow() as NativeWindow & { __zerithNativeLifecycle?: (state: NativeLifecycleState) => void };
  w.__zerithNativeLifecycle = (state: NativeLifecycleState) => {
    if (state !== 'active' && state !== 'inactive' && state !== 'background') return;
    lastLifecycle = state;
    lifecycleListeners.forEach((cb) => {
      try {
        cb(state);
      } catch {
        /* noop */
      }
    });
  };
}

export function onNativeLifecycle(cb: (state: NativeLifecycleState) => void): () => void {
  lifecycleListeners.add(cb);
  return () => lifecycleListeners.delete(cb);
}

export function currentLifecycle(): NativeLifecycleState {
  return lastLifecycle;
}

// ── v1.2 — Modo de Voz nativo (SwiftUI Orb + STT + TTS) ─────────────────────
export type VoicePhase = 'idle' | 'listening' | 'thinking' | 'acting' | 'speaking' | 'approval' | 'error';

export type NativeVoiceEvent =
  | { type: 'transcript'; text: string; isFinal: boolean }
  | { type: 'transcriptAudio'; audioBase64: string; format: string; fallbackText: string }
  | { type: 'interrupt' }
  | { type: 'speechDone' }
  | { type: 'approval'; turnId: string; approvalId: number; decision: 'approve' | 'approve_session' | 'deny' }
  | { type: 'continuousChanged'; enabled: boolean }
  | { type: 'openSession' }
  | { type: 'liveStartRequested' }
  | { type: 'liveToolCall'; callId: string; pedido: string }
  | { type: 'liveToolCancelled'; ids: string[] }
  | { type: 'liveCancelTasks' }
  | { type: 'liveTaskStatus'; callId: string }
  | { type: 'liveSteerTask'; callId: string; instrucao: string }
  | { type: 'liveAnswerQuestion'; callId: string; resposta: string }
  | { type: 'liveGoAway' }
  | { type: 'orbStyleChanged'; style: string }
  | { type: 'liveDisconnected'; reason?: string };

const voiceListeners = new Set<(ev: NativeVoiceEvent) => void>();

export function installVoiceEventListener(): void {
  const w = nativeWindow() as NativeWindow & { __zerithVoiceEvent?: (raw: string | NativeVoiceEvent) => void };
  w.__zerithVoiceEvent = (raw) => {
    let ev: NativeVoiceEvent | null = null;
    try {
      ev = typeof raw === 'string' ? (JSON.parse(raw) as NativeVoiceEvent) : raw;
    } catch {
      return;
    }
    if (!ev || typeof ev !== 'object' || !ev.type) return;
    voiceListeners.forEach((cb) => {
      try {
        cb(ev!);
      } catch {
        /* noop */
      }
    });
  };
}

export function onVoiceEvent(cb: (ev: NativeVoiceEvent) => void): () => void {
  installVoiceEventListener();
  voiceListeners.add(cb);
  return () => {
    voiceListeners.delete(cb);
  };
}

export function nativeSetVoiceOrbVisible(visible: boolean): void {
  if (!hasNativeBridge()) return;
  callNative('setVoiceOrbVisible', { visible }, 5000).catch(() => undefined);
}

export function nativeVoiceSpeak(text: string): void {
  if (!hasNativeBridge() || !text.trim()) return;
  callNative('voiceSpeak', { text }, 5000).catch(() => undefined);
}

export function nativeVoicePlayAudio(audioBase64: string, caption?: string): void {
  if (!hasNativeBridge() || !audioBase64) return;
  callNative('voicePlayAudio', { audioBase64, ...(caption ? { caption } : {}) }, 8000).catch(() => undefined);
}

export function nativeVoiceStart(opts?: { forceFallback?: boolean }): void {
  if (!hasNativeBridge()) return;
  callNative('voiceStart', opts?.forceFallback ? { forceFallback: true } : {}, 5000).catch(() => undefined);
}

export function nativeVoiceStartLive(cfg: {
  wsUrl: string;
  model: string;
  voiceName: string;
  conversationContext?: string;
  initialFeed?: Array<{ id: string; role: 'user' | 'assistant'; text: string }>;
}): void {
  if (!hasNativeBridge()) return;
  callNative('voiceStartLive', cfg, 8000).catch(() => undefined);
}

export function nativeVoiceStopLive(): void {
  if (!hasNativeBridge()) return;
  callNative('voiceStopLive', {}, 5000).catch(() => undefined);
}

/** No Live session could be opened: the app waits for the name again, or uses the plain microphone. */
export function nativeVoiceLiveUnavailable(): void {
  if (!hasNativeBridge()) return;
  callNative('voiceLiveUnavailable', {}, 5000).catch(() => undefined);
}

export function nativeVoiceLiveToolResult(
  callId: string,
  result: string,
  toolName?: string,
  silentFallback = false,
): void {
  if (!hasNativeBridge() || !callId) return;
  callNative(
    'voiceLiveToolResult',
    {
      callId,
      result,
      ...(toolName ? { toolName } : {}),
      ...(silentFallback ? { silent: true } : {}),
    },
    5000,
  ).catch(() => undefined);
}

export function nativeVoiceLiveCue(text: string): void {
  if (!hasNativeBridge() || !text.trim()) return;
  callNative('voiceLiveCue', { text }, 5000).catch(() => undefined);
}

export function nativeVoiceSetConfig(cfg: {
  useCloudStt?: boolean;
  continuousMode?: boolean;
  preferGeminiLive?: boolean;
  turnMode?: string;
  orbStyle?: string;
  narrationMode?: string;
  contextualTerms?: string[];
}): void {
  if (!hasNativeBridge()) return;
  callNative('voiceSetConfig', cfg, 5000).catch(() => undefined);
}

export function nativeVoiceCancelSpeech(): void {
  if (!hasNativeBridge()) return;
  callNative('voiceCancelSpeech', {}, 5000).catch(() => undefined);
}

export function nativeVoiceSetState(
  phase: VoicePhase,
  opts?: { status?: string; caption?: string; error?: string },
): void {
  if (!hasNativeBridge()) return;
  callNative('voiceSetState', { phase, ...(opts || {}) }, 5000).catch(() => undefined);
}

export function nativeVoiceSetApproval(
  approval: {
    turnId: string;
    approvalId: number;
    title: string;
    detail: string;
    allowVoiceConfirm?: boolean;
    /** Runs only after the user says "confirmo", never a plain yes. */
    critical?: boolean;
    speech?: string;
  } | null,
): void {
  if (!hasNativeBridge()) return;
  callNative('voiceSetApproval', approval ? { ...approval } : { clear: true }, 5000).catch(() => undefined);
}

export function nativeNotifyLocal(title: string, body: string): void {
  if (!hasNativeBridge() || !body.trim()) return;
  callNative('notifyLocal', { title, body: body.trim().slice(0, 220) }, 5000).catch(() => undefined);
}

export interface NativeVoiceToolActivity {
  id: string;
  name: string;
  summary: string;
  status: 'running' | 'ok' | 'error';
}

export function nativeVoiceSetToolActivity(tools: NativeVoiceToolActivity[]): void {
  if (!hasNativeBridge()) return;
  callNative('voiceSetToolActivity', { tools }, 5000).catch(() => undefined);
}

export function nativeOpenTerminal(title: string, content: string): void {
  if (!hasNativeBridge() || !content) return;
  callNative('openTerminal', { title: title || 'Terminal', content }, 5000).catch(() => undefined);
}

export type { DeviceInfo };
