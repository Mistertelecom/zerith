import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { CheckCircle2, Info, Sparkles, TriangleAlert, X } from 'lucide-react';
import {
  AppCtx,
  type AppApi,
  type ChatHandoff,
  type NewChatDraft,
  type PairCompletion,
  type PairPrefill,
  type ToastOptions,
  type ToastTone,
} from './app-context';
import { Onboarding } from './components/Onboarding';
import { Home } from './components/Home';
import { Chat } from './components/Chat';
import { NewConversation } from './components/NewConversation';
import { Settings } from './components/Settings';
import { Inventory } from './components/Inventory';
import { Library } from './components/Library';
import { Usage } from './components/Usage';
import { TabBar } from './components/TabBar';
import { AppLock } from './components/AppLock';
import { BrandMark, Wordmark } from './components/Brand';
import {
  hasNativeBridge,
  isNative,
  nativeAuthenticate,
  nativeAppReady,
  nativeGetDeviceInfo,
  nativeHaptic,
  nativeOpenUrl,
  nativeSetVoiceOrbVisible,
  nativeShare,
  onNativeLifecycle,
  type BiometryType,
  type HapticStyle,
  type NativeAuthResult,
} from './lib/bridge';
import { copyText } from './lib/clipboard';
import { isCompleteCode, parsePairingInput, setDeepLinkHandler } from './lib/deepLink';
import { DemoClient } from './lib/demoClient';
import { GatewayClient, normalizeBaseUrl } from './lib/gatewayClient';
import { VoiceController } from './lib/voiceController';
import { navigate, parseHash, readLaunchParams, type Route } from './lib/router';
import {
  clearCredentials,
  clearLocalSessionCache,
  getPref,
  loadCredentials,
  PREF_KEYS,
  saveCredentials,
  setPref,
  type StoredCredentials,
} from './lib/storage';
import { applyTheme, parseThemePref, resolveTheme, type EffectiveTheme, type ThemePref } from './lib/theme';
import type { ClientMode, DeviceInfo, ZerithClient } from './lib/types';

type Phase = 'booting' | 'onboarding' | 'app';

interface ToastState {
  id: number;
  message: string;
  tone: ToastTone;
}

const DEFAULT_GATEWAY = 'https://gateway.local';

function Background() {
  // Desktop: fundo chapado — preto puro no dark, branco no light. Sem auroras/glow.
  return <div className="app-bg" aria-hidden="true" />;
}

function Splash() {
  return (
    <div className="splash" role="status" aria-label="Abrindo o Zerith">
      <div className="splash-mark">
        <BrandMark size={40} />
      </div>
      <Wordmark className="splash-word" />
      <div className="splash-dots" aria-hidden="true">
        <i />
        <i />
        <i />
      </div>
    </div>
  );
}

const VALID_LOCK_TIMEOUTS = [0, 30_000, 60_000, 300_000] as const;

function parseLockTimeout(raw: string | null): number {
  const n = Number(raw);
  return (VALID_LOCK_TIMEOUTS as readonly number[]).includes(n) ? n : 0;
}

function themeFromStorage(): ThemePref {
  try {
    return parseThemePref(window.localStorage.getItem(PREF_KEYS.theme));
  } catch {
    return 'dark';
  }
}

export function App() {
  const [phase, setPhase] = useState<Phase>('booting');
  const [mode, setMode] = useState<ClientMode>('live');
  const [client, setClient] = useState<ZerithClient | null>(null);
  const [route, setRoute] = useState<Route>(() => parseHash());
  const [prefill, setPrefill] = useState<PairPrefill | null>(null);
  const [onboardingNotice, setOnboardingNotice] = useState<string | null>(null);
  const [themePref, setThemePrefState] = useState<ThemePref>(() => themeFromStorage());
  const [effectiveTheme, setEffectiveTheme] = useState<EffectiveTheme>(() => resolveTheme(themeFromStorage()));
  const [hapticsEnabled, setHapticsEnabledState] = useState<boolean>(() => {
    try {
      return window.localStorage.getItem('zerith.haptics') !== '0';
    } catch {
      return true;
    }
  });
  const [toast, setToast] = useState<ToastState | null>(null);
  const [native] = useState<boolean>(() => isNative());
  const [handoffForChat, setHandoffForChat] = useState<ChatHandoff | null>(null);
  // ── v1.2: bloqueio do app ────────────────────────────────────────────────
  const [appLockEnabled, setAppLockEnabledState] = useState<boolean>(() => getPref(PREF_KEYS.appLock) === '1');
  const [appLockTimeoutMs, setAppLockTimeoutMsState] = useState<number>(() =>
    parseLockTimeout(getPref(PREF_KEYS.appLockTimeout)),
  );
  const [locked, setLocked] = useState<boolean>(() => getPref(PREF_KEYS.appLock) === '1');
  const [lockAvailable, setLockAvailable] = useState<boolean>(false);
  const [biometryType, setBiometryType] = useState<BiometryType>(() => 'none');

  const clientRef = useRef<ZerithClient | null>(null);
  const demoRef = useRef<DemoClient | null>(null);
  const credsRef = useRef<StoredCredentials | null>(null);
  const handoffRef = useRef<ChatHandoff | null>(null);
  const newChatDraftRef = useRef<NewChatDraft | null>(null);
  const prefillRef = useRef<PairPrefill | null>(null);
  const deepLinkOverrideRef = useRef(false);
  const phaseRef = useRef<Phase>(phase);
  const modeRef = useRef<ClientMode>(mode);
  const hapticsRef = useRef(hapticsEnabled);
  const themePrefRef = useRef(themePref);
  const toastTimerRef = useRef<number | null>(null);
  const aliveRef = useRef(true);
  const appLockRef = useRef(appLockEnabled);
  const appLockTimeoutRef = useRef(appLockTimeoutMs);
  const backgroundedAtRef = useRef<number | null>(null);
  const handleIncomingRef = useRef<(raw: string) => void>(() => undefined);
  phaseRef.current = phase;
  modeRef.current = mode;
  hapticsRef.current = hapticsEnabled;
  themePrefRef.current = themePref;
  appLockRef.current = appLockEnabled;
  appLockTimeoutRef.current = appLockTimeoutMs;

  // ── Toast ────────────────────────────────────────────────────────────────
  const pushToast = useCallback((message: string, options?: ToastTone | ToastOptions) => {
    const opts: ToastOptions = typeof options === 'string' ? { tone: options } : options || {};
    const tone: ToastTone = opts.tone || 'default';
    const duration = opts.durationMs ?? (tone === 'warning' || tone === 'error' ? 3800 : 2600);
    if (toastTimerRef.current) window.clearTimeout(toastTimerRef.current);
    setToast({ id: Date.now(), message, tone });
    toastTimerRef.current = window.setTimeout(() => {
      setToast(null);
      toastTimerRef.current = null;
    }, duration);
  }, []);

  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
      if (toastTimerRef.current) window.clearTimeout(toastTimerRef.current);
      demoRef.current?.dispose();
    };
  }, []);

  // A altura do app acompanha o visualViewport: quando o teclado abre no
  // WKWebView, o composer e os bottom sheets sobem junto em vez de ficarem
  // escondidos atrás do teclado. Fallback CSS: 100dvh.
  useEffect(() => {
    const vv = window.visualViewport;
    const update = () => {
      const h = vv ? vv.height : window.innerHeight;
      if (h && h > 0) document.documentElement.style.setProperty('--app-height', `${Math.round(h)}px`);
    };
    update();
    vv?.addEventListener('resize', update);
    vv?.addEventListener('scroll', update);
    window.addEventListener('resize', update);
    window.addEventListener('orientationchange', update);
    return () => {
      vv?.removeEventListener('resize', update);
      vv?.removeEventListener('scroll', update);
      window.removeEventListener('resize', update);
      window.removeEventListener('orientationchange', update);
    };
  }, []);

  // ── Tema ─────────────────────────────────────────────────────────────────
  useEffect(() => {
    const apply = () => {
      const eff = resolveTheme(themePref);
      setEffectiveTheme(eff);
      applyTheme(eff);
    };
    apply();
    try {
      setPref(PREF_KEYS.theme, themePref);
    } catch {
      /* noop */
    }
    if (themePref !== 'auto') return;
    let mq: MediaQueryList | null = null;
    try {
      mq = window.matchMedia('(prefers-color-scheme: light)');
    } catch {
      mq = null;
    }
    const onChange = () => apply();
    mq?.addEventListener?.('change', onChange);
    return () => mq?.removeEventListener?.('change', onChange);
  }, [themePref]);

  // ── v1.2: biometria disponível + bloqueio ao voltar do segundo plano ──────
  useEffect(() => {
    let on = true;
    if (!hasNativeBridge()) {
      setLockAvailable(false);
      return;
    }
    if (isNative()) {
      void nativeGetDeviceInfo().then((info) => {
        if (!on) return;
        if (info) {
          const bt = (info.biometryType ?? 'none') as BiometryType;
          setBiometryType(bt);
          const avail = info.biometryAvailable === true || info.passcodeAvailable === true || bt === 'faceId' || bt === 'touchId';
          setLockAvailable(avail);
        } else {
          setLockAvailable(true);
          setBiometryType('passcode');
        }
      });
    } else {
      // bridge presente sem shell nativo (testes/harness): trata como disponível
      setLockAvailable(true);
      setBiometryType('faceId');
    }
    return () => {
      on = false;
    };
  }, []);

  useEffect(() => {
    // Quando tempo = 0 (Imediato), monta o lock já em inactive/background para
    // evitar flash de conteúdo ao voltar do app switcher. Com janela de tolerância
    // (> 0), registra a saída para background e avalia ao retornar.
    const onLeave = (immediateOnly: boolean) => {
      if (!appLockRef.current) return;
      if (appLockTimeoutRef.current === 0) {
        setLocked(true);
      } else if (!immediateOnly && backgroundedAtRef.current === null) {
        backgroundedAtRef.current = Date.now();
      }
    };
    const onReturn = () => {
      const leftAt = backgroundedAtRef.current;
      backgroundedAtRef.current = null;
      if (!appLockRef.current || leftAt === null) return;
      if (Date.now() - leftAt >= appLockTimeoutRef.current) {
        setLocked(true);
      }
    };
    const off = onNativeLifecycle((state) => {
      if (state === 'inactive') onLeave(true);
      else if (state === 'background') onLeave(false);
      else if (state === 'active') onReturn();
    });
    const onVisibility = () => {
      if (document.visibilityState === 'hidden') onLeave(false);
      else if (document.visibilityState === 'visible') onReturn();
    };
    document.addEventListener('visibilitychange', onVisibility);
    return () => {
      off();
      document.removeEventListener('visibilitychange', onVisibility);
    };
  }, []);

  // ── Rota por hash ────────────────────────────────────────────────────────
  useEffect(() => {
    const onHash = () => setRoute(parseHash());
    window.addEventListener('hashchange', onHash);
    return () => window.removeEventListener('hashchange', onHash);
  }, []);

  // ── Ações do app ─────────────────────────────────────────────────────────
  const makeLiveClient = useCallback((creds: StoredCredentials): GatewayClient => {
    return new GatewayClient({
      baseUrl: creds.baseUrl,
      token: creds.deviceToken,
      deviceName: creds.deviceMeta?.name || 'iPhone',
    });
  }, []);

  const activateLive = useCallback((creds: StoredCredentials) => {
    const live = makeLiveClient(creds);
    credsRef.current = creds;
    clientRef.current = live;
    setClient(live);
    setMode('live');
    modeRef.current = 'live';
    return live;
  }, [makeLiveClient]);

  const activateDummy = useCallback((baseUrl: string) => {
    const dummy = new GatewayClient({ baseUrl: baseUrl || DEFAULT_GATEWAY, token: '' });
    credsRef.current = null;
    clientRef.current = dummy;
    setClient(dummy);
    setMode('live');
    modeRef.current = 'live';
    return dummy;
  }, []);

  const enterOnboarding = useCallback((notice: string | null = null, nextPrefill: PairPrefill | null = null) => {
    setOnboardingNotice(notice);
    if (nextPrefill) {
      prefillRef.current = nextPrefill;
      setPrefill(nextPrefill);
    }
    setHandoffForChat(null);
    handoffRef.current = null;
    setPhase('onboarding');
    phaseRef.current = 'onboarding';
    if (parseHash().name !== 'onboarding' || !window.location.hash) navigate('/onboarding', { replace: true });
  }, []);

  const completePair = useCallback(
    async (payload: PairCompletion) => {
      const baseUrl = normalizeBaseUrl(payload.baseUrl);
      const deviceMeta: DeviceInfo = payload.device;
      const deviceToken = payload.deviceToken;
      await saveCredentials({
        baseUrl,
        deviceToken,
        deviceMeta,
        source: isNative() && hasNativeBridge() ? 'keychain' : 'localStorage',
      });
      demoRef.current?.dispose();
      demoRef.current = null;
      activateLive({ baseUrl, deviceToken, deviceMeta, source: 'localStorage' });
      deepLinkOverrideRef.current = false;
      prefillRef.current = null;
      setPrefill(null);
      setOnboardingNotice(null);
      handoffRef.current = null;
      setHandoffForChat(null);
      setPhase('app');
      phaseRef.current = 'app';
      navigate('/home', { replace: true });
      pushToast('iPhone pareado com sucesso. Bem-vindo ao Zerith!', 'success');
    },
    [activateLive, pushToast],
  );

  const enterDemo = useCallback(() => {
    demoRef.current?.dispose();
    const demo = new DemoClient();
    demoRef.current = demo;
    credsRef.current = null;
    clientRef.current = demo;
    setClient(demo);
    setMode('demo');
    modeRef.current = 'demo';
    deepLinkOverrideRef.current = false;
    prefillRef.current = null;
    setPrefill(null);
    handoffRef.current = null;
    setHandoffForChat(null);
    setHandoffForChat(null);
    setPhase('app');
    phaseRef.current = 'app';
    navigate('/home', { replace: true });
    pushToast('Demonstração ativada. Explore à vontade — nada sai deste dispositivo.', 'info');
  }, [pushToast]);

  const exitDemo = useCallback(async () => {
    demoRef.current?.dispose();
    demoRef.current = null;
    const stored = await loadCredentials();
    if (!aliveRef.current) return;
    if (stored) {
      activateLive(stored);
      setHandoffForChat(null);
      handoffRef.current = null;
      setHandoffForChat(null);
      setPhase('app');
      phaseRef.current = 'app';
      navigate('/home', { replace: true });
      pushToast('Você saiu da demonstração.', 'info');
    } else {
      activateDummy(getPref(PREF_KEYS.lastGateway) || '');
      enterOnboarding('Você saiu da demonstração. Pareie seu iPhone para continuar.', null);
    }
  }, [activateDummy, activateLive, enterOnboarding, pushToast]);

  const logout = useCallback(
    async (options: { notice?: string; keepUrl?: boolean } = {}) => {
      const prevUrl =
        credsRef.current?.baseUrl || normalizeBaseUrl(getPref(PREF_KEYS.lastGateway) || '') || (clientRef.current?.baseUrl ?? '');
      demoRef.current?.dispose();
      demoRef.current = null;
      await clearCredentials();
      clearLocalSessionCache();
      // Segurança: sair/desconectar (inclusive por revogação do dispositivo)
      // desarma o bloqueio do app para que o onboarding não fique atrás do lock.
      try {
        setPref(PREF_KEYS.appLock, '0');
      } catch {
        /* noop */
      }
      appLockRef.current = false;
      setAppLockEnabledState(false);
      setLocked(false);
      if (!aliveRef.current) return;
      activateDummy(prevUrl);
      setHandoffForChat(null);
      handoffRef.current = null;
      setHandoffForChat(null);
      const nextPrefill: PairPrefill | null =
        options.keepUrl && prevUrl ? { url: prevUrl, nonce: Date.now() + Math.random() } : null;
      enterOnboarding(options.notice ?? null, nextPrefill);
    },
    [activateDummy, enterOnboarding],
  );

  const openChat = useCallback((sessionId: string, handoff?: ChatHandoff | null) => {
    handoffRef.current = handoff ?? null;
    setHandoffForChat(handoff ?? null);
    navigate(`/chat/${encodeURIComponent(sessionId)}`);
  }, []);

  // ── v1.2: Modo de Voz nativo (orb flutuante em todas as telas autenticadas) ─
  const voiceVisible = phase === 'app' && !locked && route.name !== 'onboarding' && !!client;
  useEffect(() => {
    nativeSetVoiceOrbVisible(voiceVisible);
  }, [voiceVisible]);
  useEffect(() => {
    if (phase !== 'app' || locked || !client) return;
    const vc = new VoiceController({
      client,
      openChat: (sessionId) => openChat(sessionId),
      pushToast: (msg, tone) => pushToast(msg, tone),
    });
    vc.start();
    return () => {
      vc.dispose();
    };
  }, [phase, locked, client, openChat, pushToast]);

  const consumeHandoff = useCallback(() => {
    handoffRef.current = null;
    setHandoffForChat(null);
  }, []);
  const getHandoff = useCallback(() => handoffRef.current, []);

  const openNewChat = useCallback((draft?: NewChatDraft) => {
    newChatDraftRef.current = draft ?? null;
    navigate('/new');
  }, []);

  const consumeNewChatDraft = useCallback(() => {
    const draft = newChatDraftRef.current;
    newChatDraftRef.current = null;
    return draft;
  }, []);

  // ── v1.2: autenticação local / bloqueio do app ───────────────────────────
  const authenticate = useCallback(async (reason?: string): Promise<NativeAuthResult> => {
    if (!hasNativeBridge()) {
      return { ok: false, code: 'unavailable', biometryType: 'none', message: 'Autenticação nativa indisponível.' };
    }
    const res = await nativeAuthenticate(reason);
    if (res.ok && res.biometryType && res.biometryType !== 'none') setBiometryType(res.biometryType);
    return res;
  }, []);

  const unlock = useCallback(
    async (): Promise<{ ok: boolean; code?: string; message?: string }> => {
      if (!hasNativeBridge()) {
        // Navegador/preview sem biometria: liberação local explícita.
        setLocked(false);
        return { ok: true };
      }
      const res = await authenticate('Desbloqueie o Zerith para continuar.');
      if (res.ok) {
        setLocked(false);
        return { ok: true };
      }
      return { ok: false, code: res.code, message: res.message };
    },
    [authenticate],
  );

  const setAppLockEnabled = useCallback(
    async (enabled: boolean) => {
      if (enabled) {
        if (hasNativeBridge()) {
          const res = await authenticate('Ative o bloqueio do Zerith.');
          if (!res.ok) {
            pushToast(res.cancelled ? 'Ativação do bloqueio cancelada.' : 'Não foi possível autenticar para ativar o bloqueio.', 'warning');
            return;
          }
        }
        try {
          setPref(PREF_KEYS.appLock, '1');
        } catch {
          /* noop */
        }
        appLockRef.current = true;
        setAppLockEnabledState(true);
        pushToast('Bloqueio do app ativado. O Zerith vai pedir autenticação ao abrir e ao voltar do segundo plano.', 'success');
      } else {
        if (hasNativeBridge()) {
          const res = await authenticate('Desative o bloqueio do Zerith.');
          if (!res.ok) {
            pushToast(res.cancelled ? 'Alteração do bloqueio cancelada.' : 'Não foi possível autenticar para desativar o bloqueio.', 'warning');
            return;
          }
        }
        try {
          setPref(PREF_KEYS.appLock, '0');
        } catch {
          /* noop */
        }
        appLockRef.current = false;
        backgroundedAtRef.current = null;
        setAppLockEnabledState(false);
        setLocked(false);
        pushToast('Bloqueio do app desativado.', 'info');
      }
    },
    [authenticate, pushToast],
  );

  const setAppLockTimeoutMs = useCallback((ms: number) => {
    const valid = (VALID_LOCK_TIMEOUTS as readonly number[]).includes(ms) ? ms : 0;
    appLockTimeoutRef.current = valid;
    backgroundedAtRef.current = null;
    setAppLockTimeoutMsState(valid);
    try {
      setPref(PREF_KEYS.appLockTimeout, String(valid));
    } catch {
      /* noop */
    }
  }, []);

  // ── Deep link (nativo → window.__zerithDeepLink) ─────────────────────────
  const handleIncomingDeepLink = useCallback(
    (raw: string) => {
      const parsed = parsePairingInput(raw);
      if (parsed.error || (!parsed.url && !parsed.code)) {
        const msg = parsed.error || 'Não reconhecemos o link recebido. Gere um novo QR no PC.';
        if (phaseRef.current === 'onboarding') setOnboardingNotice(msg);
        else pushToast(msg, 'warning');
        return;
      }
      const lastGateway = normalizeBaseUrl(getPref(PREF_KEYS.lastGateway) || '') || '';
      const url = parsed.url || lastGateway || undefined;
      const code = parsed.code;
      const next: PairPrefill = {
        url,
        code,
        autoConnect: Boolean(url && code && isCompleteCode(code)),
        nonce: Date.now() + Math.random(),
      };
      deepLinkOverrideRef.current = true;
      prefillRef.current = next;
      setPrefill(next);
      setOnboardingNotice(null);
      demoRef.current?.dispose();
      demoRef.current = null;
      activateDummy(url || lastGateway || DEFAULT_GATEWAY);
      enterOnboarding(null, next);
    },
    [activateDummy, enterOnboarding, pushToast],
  );
  handleIncomingRef.current = handleIncomingDeepLink;

  // ── Boot ─────────────────────────────────────────────────────────────────
  useEffect(() => {
    let cancelled = false;
    setDeepLinkHandler((url) => handleIncomingRef.current(url));

    const boot = async () => {
      const params = readLaunchParams();
      let ready: { demo?: boolean; launchUrl?: string | null } | null = null;
      if (isNative()) {
        try {
          ready = await nativeAppReady();
        } catch {
          ready = null;
        }
      }
      if (cancelled || !aliveRef.current) return;

      let explicitDemo: string | null = null;
      try {
        explicitDemo = new URLSearchParams(window.location.search).get('demo');
      } catch {
        explicitDemo = null;
      }
      const wantDemo = explicitDemo === '0' || explicitDemo === 'false' ? false : params.demo || ready?.demo === true;
      const hashRoute = parseHash();

      // Deep link chegou durante o boot: modo real + onboarding.
      if (deepLinkOverrideRef.current || prefillRef.current) {
        const pendingLink = prefillRef.current as PairPrefill | null;
        if (!clientRef.current) activateDummy(pendingLink?.url || getPref(PREF_KEYS.lastGateway) || DEFAULT_GATEWAY);
        setPrefill(pendingLink);
        setPhase('onboarding');
        phaseRef.current = 'onboarding';
        if (parseHash().name !== 'onboarding' || !window.location.hash) navigate('/onboarding', { replace: true });
        return;
      }

      if (wantDemo) {
        const demo = new DemoClient();
        demoRef.current = demo;
        credsRef.current = null;
        clientRef.current = demo;
        setClient(demo);
        setMode('demo');
        modeRef.current = 'demo';
        const forceOnboarding = params.forceOnboarding || hashRoute.name === 'onboarding' || window.location.hash === '#/onboarding';
        if (forceOnboarding) {
          setPhase('onboarding');
          phaseRef.current = 'onboarding';
          if (parseHash().name !== 'onboarding') navigate('/onboarding', { replace: true });
        } else {
          setPhase('app');
          phaseRef.current = 'app';
          const known = /^#\/(home|chat|new|settings|inventory|memory|usage)/.test(window.location.hash || '');
          if (!known) navigate('/home', { replace: true });
        }
        return;
      }

      if (params.fresh) {
        await clearCredentials();
        clearLocalSessionCache();
      }
      const stored = params.forceOnboarding || params.fresh ? null : await loadCredentials();
      if (cancelled || !aliveRef.current) return;
      if (deepLinkOverrideRef.current || prefillRef.current) {
        const pendingLink = prefillRef.current as PairPrefill | null;
        if (!clientRef.current) activateDummy(pendingLink?.url || getPref(PREF_KEYS.lastGateway) || DEFAULT_GATEWAY);
        setPrefill(pendingLink);
        setPhase('onboarding');
        phaseRef.current = 'onboarding';
        if (parseHash().name !== 'onboarding' || !window.location.hash) navigate('/onboarding', { replace: true });
        return;
      }
      if (stored && stored.deviceToken) {
        activateLive(stored);
        setPhase('app');
        phaseRef.current = 'app';
        if (!window.location.hash || hashRoute.name === 'onboarding') navigate('/home', { replace: true });
      } else {
        activateDummy(getPref(PREF_KEYS.lastGateway) || '');
        setPhase('onboarding');
        phaseRef.current = 'onboarding';
        if (hashRoute.name !== 'onboarding' || !window.location.hash) navigate('/onboarding', { replace: true });
      }
    };
    void boot();
    return () => {
      cancelled = true;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // ── API exposta às telas ─────────────────────────────────────────────────
  const haptic = useCallback((style: HapticStyle = 'light') => {
    if (!hapticsRef.current) return;
    nativeHaptic(style);
  }, []);

  const openLink = useCallback(async (url: string) => {
    if (!url || !/^(https?:|mailto:|tel:)/i.test(url)) return;
    if (isNative() && hasNativeBridge()) {
      try {
        await nativeOpenUrl(url);
        return;
      } catch {
        /* cai no fallback */
      }
    }
    if (/^(mailto:|tel:)/i.test(url)) {
      window.location.href = url;
      return;
    }
    window.open(url, '_blank', 'noopener,noreferrer');
  }, []);

  const share = useCallback(
    async (payload: { title?: string; text?: string; url?: string }): Promise<boolean> => {
      if (isNative() && hasNativeBridge()) {
        try {
          await nativeShare(payload);
          return true;
        } catch {
          /* cai no fallback */
        }
      }
      if (typeof navigator.share === 'function') {
        try {
          await navigator.share({
            title: payload.title,
            text: payload.text,
            url: payload.url,
          });
          return true;
        } catch (err) {
          if (err instanceof Error && err.name === 'AbortError') return true;
          /* cai no fallback de cópia */
        }
      }
      const combined = [payload.title, payload.text, payload.url].filter(Boolean).join('\n');
      const ok = await copyText(combined);
      pushToast(ok ? 'Texto copiado para compartilhar.' : 'Não foi possível compartilhar neste dispositivo.', ok ? 'success' : 'warning');
      return ok;
    },
    [pushToast],
  );

  const api = useMemo<AppApi | null>(() => {
    if (!client) return null;
    return {
      mode,
      demo: mode === 'demo',
      client,
      completePair,
      enterDemo,
      exitDemo,
      logout,
      toast: pushToast,
      haptic,
      openLink,
      share,
      navigate: (path: string) => navigate(path),
      openChat,
      openNewChat,
      consumeNewChatDraft,
      consumeHandoff,
      getHandoff,
      themePref,
      setThemePref: (pref: ThemePref) => {
        themePrefRef.current = pref;
        setThemePrefState(pref);
      },
      effectiveTheme,
      hapticsEnabled,
      setHapticsEnabled: (enabled: boolean) => {
        hapticsRef.current = enabled;
        setHapticsEnabledState(enabled);
        try {
          setPref('zerith.haptics', enabled ? '1' : '0');
        } catch {
          /* noop */
        }
      },
      lastGatewayUrl: getPref(PREF_KEYS.lastGateway) || '',
      native,
      appLockEnabled,
      setAppLockEnabled,
      appLockTimeoutMs,
      setAppLockTimeoutMs,
      locked,
      unlock,
      authenticate,
      lockAvailable,
      biometryType,
      biometryLabel:
        biometryType === 'faceId' ? 'Face ID' : biometryType === 'touchId' ? 'Touch ID' : 'senha do aparelho',
    };
  }, [
    client,
    mode,
    completePair,
    enterDemo,
    exitDemo,
    logout,
    pushToast,
    haptic,
    openLink,
    share,
    openChat,
    openNewChat,
    consumeNewChatDraft,
    consumeHandoff,
    getHandoff,
    themePref,
    effectiveTheme,
    hapticsEnabled,
    native,
    appLockEnabled,
    setAppLockEnabled,
    appLockTimeoutMs,
    setAppLockTimeoutMs,
    locked,
    unlock,
    authenticate,
    lockAvailable,
    biometryType,
  ]);

  if (!api) {
    return (
      <div className="app-shell" data-mode={mode}>
        <Background />
        <Splash />
      </div>
    );
  }

  const showOnboarding = phase === 'onboarding' || route.name === 'onboarding';
  const rootTab = route.name === 'home' || route.name === 'inventory' || route.name === 'library' || route.name === 'usage' || route.name === 'settings';
  const rootScreen = route.name === 'settings' ? <Settings /> : route.name === 'inventory' ? <Inventory /> : route.name === 'library' ? <Library /> : route.name === 'usage' ? <Usage /> : <Home />;
  return (
    <AppCtx.Provider value={api}>
      <div className={`app-shell ${mode === 'demo' ? 'app-shell--demo' : ''}`} data-mode={mode} data-theme-effective={effectiveTheme}>
        <Background />
        {showOnboarding ? (
          <Onboarding prefill={prefill} notice={onboardingNotice} />
        ) : route.name === 'chat' && route.sessionId ? (
          <Chat key={route.sessionId} sessionId={route.sessionId} handoff={handoffForChat} />
        ) : route.name === 'new' ? (
          <NewConversation />
        ) : rootTab ? (
          <div className="tabbed-shell">
            <div className="tabbed-content">{rootScreen}</div>
            <TabBar active={route.name as 'home' | 'inventory' | 'library' | 'usage' | 'settings'} />
          </div>
        ) : (
          <Home />
        )}

        {locked ? <AppLock /> : null}

        {toast ? (
          <div className="toast-wrap" aria-live="polite" aria-atomic="true">
            <div key={toast.id} className={`toast toast--${toast.tone}`} role={toast.tone === 'warning' || toast.tone === 'error' ? 'alert' : 'status'}>
              <span className="toast-icon" aria-hidden="true">
                {toast.tone === 'success' ? (
                  <CheckCircle2 size={16} />
                ) : toast.tone === 'warning' || toast.tone === 'error' ? (
                  <TriangleAlert size={16} />
                ) : toast.tone === 'info' ? (
                  <Info size={16} />
                ) : (
                  <Sparkles size={16} />
                )}
              </span>
              <span className="toast-text">{toast.message}</span>
              <button
                type="button"
                className="toast-close"
                onClick={() => {
                  if (toastTimerRef.current) window.clearTimeout(toastTimerRef.current);
                  setToast(null);
                }}
                aria-label="Fechar aviso"
              >
                <X size={13} />
              </button>
            </div>
          </div>
        ) : null}
      </div>
    </AppCtx.Provider>
  );
}
