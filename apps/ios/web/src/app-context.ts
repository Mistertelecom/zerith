import { createContext, useContext } from 'react';
import type { BiometryType, HapticStyle, NativeAuthResult } from './lib/bridge';
import type { ThemePref } from './lib/theme';
import type { ClientMode, DeviceInfo, SessionSummary, ZerithClient } from './lib/types';

export type ToastTone = 'default' | 'success' | 'warning' | 'error' | 'info';

export interface ToastOptions {
  tone?: ToastTone;
  durationMs?: number;
}

export interface PairCompletion {
  baseUrl: string;
  deviceToken: string;
  device: DeviceInfo;
  gatewayUrl?: string;
}

/** Handoff de uma nova conversa: a sessão e o turno já foram criados e o Chat
 *  abre imediatamente com a mensagem otimista + assinatura SSE (after=0). */
export interface ChatHandoff {
  sessionId: string;
  turnId: string;
  text: string;
  session: SessionSummary;
}

export interface NewChatDraft {
  title?: string;
  prompt: string;
}

export interface PairPrefill {
  url?: string;
  code?: string;
  autoConnect?: boolean;
  nonce: number;
}

/** API compartilhada entre as telas (fornecida pelo App). */
export interface AppApi {
  mode: ClientMode;
  demo: boolean;
  /** Cliente ativo: GatewayClient (real) ou DemoClient (?demo=1). */
  client: ZerithClient;
  /** Conclui o pareamento real e entra no app. */
  completePair: (payload: PairCompletion) => Promise<void>;
  enterDemo: () => void;
  exitDemo: () => Promise<void>;
  logout: (options?: { notice?: string; keepUrl?: boolean }) => Promise<void>;
  toast: (message: string, options?: ToastTone | ToastOptions) => void;
  haptic: (style?: HapticStyle) => void;
  openLink: (url: string) => Promise<void>;
  share: (payload: { title?: string; text?: string; url?: string }) => Promise<boolean>;
  navigate: (path: string) => void;
  /** Abre o chat, opcionalmente com um turno recém-criado (handoff). */
  openChat: (sessionId: string, handoff?: ChatHandoff | null) => void;
  openNewChat: (draft?: NewChatDraft) => void;
  consumeNewChatDraft: () => NewChatDraft | null;
  consumeHandoff: () => void;
  getHandoff: () => ChatHandoff | null;
  themePref: ThemePref;
  setThemePref: (pref: ThemePref) => void;
  effectiveTheme: 'dark' | 'light';
  hapticsEnabled: boolean;
  setHapticsEnabled: (enabled: boolean) => void;
  /** Último pareamento conhecido (para pré-preencher "trocar gateway"). */
  lastGatewayUrl: string;
  native: boolean;
  // ── v1.2: bloqueio do app (Face ID / Touch ID / senha) e dispositivos ─────
  appLockEnabled: boolean;
  /** Liga/desliga o bloqueio. Pede autenticação local ao ativar/desativar. */
  setAppLockEnabled: (enabled: boolean) => Promise<void>;
  /** Tempo em segundo plano antes de bloquear (0 = imediato). */
  appLockTimeoutMs: number;
  setAppLockTimeoutMs: (ms: number) => void;
  /** Overlay de bloqueio visível agora. */
  locked: boolean;
  /** Tenta desbloquear (biometria/senha no nativo; fallback no navegador). */
  /** Desbloqueia SOMENTE após autenticação local bem-sucedida (ou liberação
   *  local no navegador, onde não existe bridge nativo). Nunca há bypass. */
  unlock: () => Promise<{ ok: boolean; code?: string; message?: string }>;
  /** Autenticação local (usada também antes de aprovar ferramentas). */
  authenticate: (reason?: string) => Promise<NativeAuthResult>;
  /** Há biometria/senha disponível neste aparelho? */
  lockAvailable: boolean;
  biometryType: BiometryType | null;
  /** Rótulo do provedor de autenticação ("Face ID", "Touch ID", "senha do aparelho"). */
  biometryLabel: string;
}

export const AppCtx = createContext<AppApi | null>(null);

export function useApp(): AppApi {
  const ctx = useContext(AppCtx);
  if (!ctx) throw new Error('useApp precisa estar dentro de <AppCtx.Provider>');
  return ctx;
}
