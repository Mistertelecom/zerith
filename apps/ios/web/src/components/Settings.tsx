import { useCallback, useEffect, useRef, useState } from 'react';
import {
  ArrowLeftRight,
  BookOpen,
  Check,
  ChevronRight,
  Code2,
  Copy,
  ExternalLink,
  Fingerprint,
  FolderClosed,
  Info,
  KeyRound,
  Laptop,
  Loader2,
  Lock,
  LogOut,
  Megaphone,
  Moon,
  Monitor,
  MonitorPlay,
  RefreshCw,
  Share2,
  ShieldCheck,
  Smartphone,
  Sun,
  TriangleAlert,
  Vibrate,
  Wifi,
  WifiOff,
  Zap,
  ChevronDown,
} from 'lucide-react';
import { useApp } from '../app-context';
import { BrandMark, Wordmark } from './Brand';
import { BottomSheet } from './Sheet';
import { VoiceSettingsSection } from './VoiceSettingsSection';
import {
  nativeAppVersion,
  nativeBuild,
  nativeGetDeviceInfo,
  type NativeDeviceInfo,
} from '../lib/bridge';
import { copyText } from '../lib/clipboard';
import { friendlyError, GatewayError } from '../lib/errors';
import {
  basename,
  formatDateTime,
  lastSeenLabel,
  osLabel,
  platformLabel,
  shortenPath,
} from '../lib/format';
import { cacheBootstrap, readCachedBootstrap } from '../lib/storage';
import { DEMO_DEVICE_NAME } from '../lib/demoData';
import type { ThemePref } from '../lib/theme';
import type { Bootstrap, MeResponse, PairedDevice } from '../lib/types';

const REPO_URL = 'https://github.com/Mistertelecom/zerith';
const DOCS_URL = 'https://github.com/Mistertelecom/zerith#readme';
const RELEASES_URL = 'https://github.com/Mistertelecom/zerith/releases';

const THEME_OPTIONS: Array<{ value: ThemePref; label: string; icon: typeof Moon }> = [
  { value: 'dark', label: 'Escuro', icon: Moon },
  { value: 'light', label: 'Claro', icon: Sun },
  { value: 'auto', label: 'Automático', icon: Monitor },
];

export function Settings() {
  const app = useApp();
  const client = app.client;
  const [me, setMe] = useState<MeResponse | null>(null);
  const [boot, setBoot] = useState<Bootstrap | null>(null);
  const [nativeInfo, setNativeInfo] = useState<NativeDeviceInfo | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const [latencyMs, setLatencyMs] = useState<number | null>(null);
  const [now, setNow] = useState(() => Date.now());
  const [confirmDisconnect, setConfirmDisconnect] = useState(false);
  const [disconnecting, setDisconnecting] = useState(false);
  const [devices, setDevices] = useState<PairedDevice[]>([]);
  const [devicesLoading, setDevicesLoading] = useState(true);
  const [devicesError, setDevicesError] = useState<unknown>(null);
  const [deviceAction, setDeviceAction] = useState<null | { kind: 'revoke'; device: PairedDevice } | { kind: 'revoke-others' }>(null);
  const [deviceBusy, setDeviceBusy] = useState(false);
  const [updateInfo, setUpdateInfo] = useState<{
    status: 'idle' | 'checking' | 'latest' | 'available' | 'error';
    latestVersion?: string;
    latestBuild?: string;
    message?: string;
  }>({ status: 'idle' });
  const aliveRef = useRef(true);
  const loadedRef = useRef(false);

  const checkAppUpdate = useCallback(async () => {
    setUpdateInfo({ status: 'checking' });
    const ctrl = new AbortController();
    const timer = window.setTimeout(() => ctrl.abort(), 8000);
    try {
      const res = await fetch(
        'https://raw.githubusercontent.com/Mistertelecom/zerith/main/apps/ios/source.json',
        { cache: 'no-store', signal: ctrl.signal },
      );
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const text = await res.text();
      let data: any;
      try {
        data = JSON.parse(text);
      } catch {
        throw new Error('JSON inválido na fonte do ESign (cache antigo?)');
      }
      const appEntry = Array.isArray(data?.apps)
        ? data.apps.find((a: any) => a?.bundleIdentifier === 'com.zerith.mobile')
        : null;
      if (!appEntry?.version) throw new Error('app com.zerith.mobile ausente na fonte');
      const latestVersion = String(appEntry.version);
      const latestBuild = String(appEntry.versions?.[0]?.buildVersion || '');
      const installedVersion = String(nativeAppVersion() || '0.0.0');
      const installedBuild = Number(nativeBuild() || '0');
      const parse = (v: string) => v.split('.').map((n) => Number(n) || 0);
      const a = parse(latestVersion);
      const b = parse(installedVersion);
      let cmp = 0;
      for (let i = 0; i < Math.max(a.length, b.length); i++) {
        if ((a[i] || 0) !== (b[i] || 0)) {
          cmp = (a[i] || 0) > (b[i] || 0) ? 1 : -1;
          break;
        }
      }
      const newer =
        cmp > 0 ||
        (cmp === 0 && Number(latestBuild || '0') > installedBuild);
      setUpdateInfo({
        status: newer ? 'available' : 'latest',
        latestVersion,
        latestBuild,
      });
    } catch (err) {
      const aborted = err instanceof Error && err.name === 'AbortError';
      setUpdateInfo({
        status: 'error',
        message: aborted
          ? 'Tempo esgotado ao consultar a fonte do ESign. Tente novamente.'
          : `Fonte do ESign indisponível ou inválida (${err instanceof Error ? err.message : String(err)}). Tente novamente em instantes.`,
      });
    } finally {
      window.clearTimeout(timer);
    }
  }, []);

  useEffect(() => {
    void checkAppUpdate();
  }, [checkAppUpdate]);

  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
    };
  }, []);

  const load = useCallback(
    async (silent = false) => {
      if (!aliveRef.current) return;
      if (silent) setRefreshing(true);
      else if (!loadedRef.current) setLoading(true);
      const t0 = performance.now();
      let rtt: number | null = null;
      const meP = client.me().then((m) => {
        rtt = performance.now() - t0;
        return m;
      });
      const [meRes, bootRes, infoRes] = await Promise.allSettled([meP, client.bootstrap(), nativeGetDeviceInfo()]);
      if (!aliveRef.current) return;
      setNow(Date.now());
      if (infoRes.status === 'fulfilled' && infoRes.value) setNativeInfo(infoRes.value);
      if (meRes.status === 'fulfilled') {
        setMe(meRes.value);
        if (client.mode === 'demo') setLatencyMs(18 + (Math.floor(Date.now() / 1000) % 9));
        else if (rtt !== null) setLatencyMs(Math.max(1, Math.round(rtt)));
      }
      if (bootRes.status === 'fulfilled') {
        setBoot(bootRes.value);
        if (client.mode === 'live') cacheBootstrap(client.baseUrl, bootRes.value);
      } else {
        if (client.mode === 'live') {
          const cached = readCachedBootstrap<Bootstrap>(client.baseUrl);
          if (cached) setBoot(cached);
        }
      }
      if (meRes.status === 'rejected') setError(meRes.reason);
      else setError(null);
      loadedRef.current = true;
      setLoading(false);
      setRefreshing(false);
    },
    [client],
  );

  const loadDevices = useCallback(
    async (silent = false) => {
      if (!aliveRef.current) return;
      if (!silent && devices.length === 0) setDevicesLoading(true);
      try {
        const res = await client.listDevices();
        if (!aliveRef.current) return;
        setDevices(Array.isArray(res.devices) ? res.devices : []);
        setDevicesError(null);
      } catch (err) {
        if (!aliveRef.current) return;
        setDevicesError(err);
      } finally {
        if (aliveRef.current) setDevicesLoading(false);
      }
    },
    [client, devices.length],
  );

  useEffect(() => {
    void load(false);
    void loadDevices(false);
    const iv = window.setInterval(() => setNow(Date.now()), 30_000);
    return () => window.clearInterval(iv);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [load]);

  const errorCode = error instanceof GatewayError ? error.code : error ? 'network_error' : null;
  const online = me ? me.agent.online : errorCode === 'agent_offline' ? false : error ? null : true;
  const agentName = me?.agent.name || 'Seu PC';
  const pcPlatform = osLabel(boot?.server?.os || me?.agent?.platform);
  const pcArch = boot?.server?.arch && boot.server.arch !== 'unknown' ? boot.server.arch : '';
  const pcVersion = boot?.server?.version || me?.agent.version || '';
  const pcSub = [pcPlatform, pcArch, pcVersion ? `Zerith ${pcVersion}` : ''].filter(Boolean).join(' · ');
  const workspacePath = boot?.agent?.workspace || boot?.defaultWorkspace || me?.agent?.workspace || '';
  const gatewayUrl = me?.gateway?.url || client.baseUrl || '—';
  const appVersion = nativeInfo?.appVersion || nativeAppVersion();
  const build = nativeInfo?.build || nativeBuild();

  const deviceName = client.mode === 'demo' ? DEMO_DEVICE_NAME : nativeInfo?.name || me?.device?.name || 'iPhone';
  let deviceSub = '';
  if (client.mode === 'demo') {
    deviceSub = 'iPhone 16 Pro · iOS 18.5 · app 1.0.0 (build 1)';
  } else if (nativeInfo) {
    deviceSub = [nativeInfo.model, [nativeInfo.systemName, nativeInfo.systemVersion].filter(Boolean).join(' '), `app ${appVersion} (build ${build})`]
      .filter(Boolean)
      .join(' · ');
  } else {
    deviceSub = `${platformLabel(me?.device?.platform)} · app ${appVersion} (build ${build})`;
  }
  const storageMeta =
    client.mode === 'demo' ? 'Token simulado · modo demonstração' : app.native ? 'Token no Keychain' : 'Token no armazenamento local';

  const copyGateway = async () => {
    if (!gatewayUrl || gatewayUrl === '—') return;
    const ok = await copyText(gatewayUrl);
    app.toast(ok ? 'URL do gateway copiada' : 'Não foi possível copiar a URL', ok ? 'success' : 'warning');
    if (ok) app.haptic('light');
  };

  const shareApp = async () => {
    app.haptic('light');
    await app.share({
      title: 'Zerith — seu agente no computador',
      text: `Conheça o Zerith: seu agente no computador, no seu iPhone. ${REPO_URL}`,
    });
  };

  const doDisconnect = async () => {
    if (disconnecting) return;
    setDisconnecting(true);
    app.haptic('medium');
    try {
      setConfirmDisconnect(false);
      await app.logout({ notice: 'Você desconectou este iPhone. Para voltar, pareie novamente com um novo código.' });
    } finally {
      if (aliveRef.current) setDisconnecting(false);
    }
  };

  const exitDemo = async () => {
    app.haptic('medium');
    await app.exitDemo();
  };

  const enterDemo = () => {
    app.haptic('medium');
    app.enterDemo();
  };

  // ── v1.2: dispositivos pareados ──────────────────────────────────────────
  const openRevoke = (device: PairedDevice) => {
    app.haptic('light');
    setDeviceAction({ kind: 'revoke', device });
  };

  const openRevokeOthers = () => {
    app.haptic('light');
    setDeviceAction({ kind: 'revoke-others' });
  };

  const doDeviceAction = async () => {
    if (!deviceAction || deviceBusy) return;
    setDeviceBusy(true);
    app.haptic('medium');
    try {
      if (deviceAction.kind === 'revoke') {
        const target = deviceAction.device;
        const res = await client.revokeDevice(target.id);
        setDeviceAction(null);
        if (res.revokedCurrent || target.current) {
          await app.logout({ notice: 'Este dispositivo foi revogado. Pareie o iPhone novamente para continuar.' });
          return;
        }
        app.toast(`Dispositivo “${target.name}” revogado.`, 'success');
        await loadDevices(true);
      } else {
        const res = await client.revokeOtherDevices();
        setDeviceAction(null);
        app.toast(
          res.revoked > 0 ? `${res.revoked} ${res.revoked === 1 ? 'dispositivo removido' : 'dispositivos removidos'}.` : 'Nenhum outro dispositivo para remover.',
          res.revoked > 0 ? 'success' : 'info',
        );
        await loadDevices(true);
      }
    } catch (err) {
      setDeviceAction(null);
      app.toast(friendlyError(err, 'general'), 'error');
      await loadDevices(true);
    } finally {
      if (aliveRef.current) setDeviceBusy(false);
    }
  };

  const toggleAppLock = async () => {
    if (!app.lockAvailable) return;
    app.haptic('selection');
    await app.setAppLockEnabled(!app.appLockEnabled);
  };

  return (
    <div className="screen settings-screen">
      <div className="scroll settings-scroll">
        <header className="ext-top">
          <span className="brand-button" aria-label="Zerith">
            <BrandMark size={26} />
            <Wordmark />
          </span>
        </header>

        <section className="ext-hero" aria-labelledby="settings-heading">
          <h1 id="settings-heading" className="ext-title">
            Ajustes
          </h1>
          <p className="ext-lede">Conexão com o seu PC, aparência, segurança e informações do app.</p>
        </section>
        {/* ── Conexão ─────────────────────────────────────────────────────── */}
        <section className="settings-section" aria-labelledby="sec-connection">
          <div className="settings-section-head">
            <h2 id="sec-connection" className="settings-section-title">
              Conexão
            </h2>
            <button
              type="button"
              className="settings-refresh"
              onClick={() => {
                app.haptic('light');
                void load(true);
              }}
              disabled={refreshing || loading}
              aria-label="Atualizar status da conexão"
            >
              <RefreshCw size={13} className={refreshing || loading ? 'spin' : ''} aria-hidden="true" />
              {refreshing ? 'Atualizando…' : 'Atualizar'}
            </button>
          </div>

          {loading && !loadedRef.current ? (
            <div className="conn-card glass" aria-busy="true" aria-label="Carregando conexão">
              <div className="conn-row">
                <div className="skeleton skeleton--circle" style={{ width: 46, height: 46, borderRadius: 14 }} />
                <div style={{ flex: 1 }}>
                  <div className="skeleton skeleton--line" style={{ width: '52%', height: 14 }} />
                  <div className="skeleton skeleton--line" style={{ width: '78%', height: 11, marginTop: 9 }} />
                </div>
              </div>
              <div className="conn-link" aria-hidden="true">
                <span className="skeleton skeleton--line" style={{ width: 2, height: 34 }} />
              </div>
              <div className="conn-row">
                <div className="skeleton skeleton--circle" style={{ width: 46, height: 46, borderRadius: 14 }} />
                <div style={{ flex: 1 }}>
                  <div className="skeleton skeleton--line" style={{ width: '44%', height: 14 }} />
                  <div className="skeleton skeleton--line" style={{ width: '86%', height: 11, marginTop: 9 }} />
                </div>
              </div>
            </div>
          ) : error && !me ? (
            <div className="conn-card glass conn-card--error" role="alert">
              <div className={`state-icon ${errorCode === 'agent_offline' ? 'state-icon--amber' : 'state-icon--red'}`} aria-hidden="true">
                {errorCode === 'agent_offline' ? <WifiOff size={26} /> : <TriangleAlert size={26} />}
              </div>
              <h3 className="state-title">{errorCode === 'agent_offline' ? 'Seu PC está offline' : 'Não foi possível carregar a conexão'}</h3>
              <p className="state-desc">
                {errorCode === 'agent_offline'
                  ? 'O gateway respondeu, mas o computador não está conectado agora. Verifique o `zerith mobile serve` e tente novamente.'
                  : friendlyError(error, 'general')}
              </p>
              <div className="state-actions">
                <button type="button" className="btn btn--primary" onClick={() => void load(false)} disabled={refreshing}>
                  <RefreshCw size={16} className={refreshing ? 'spin' : ''} aria-hidden="true" /> Tentar novamente
                </button>
              </div>
            </div>
          ) : (
            <div className="conn-card glass">
              <div className="conn-card-top">
                <span className={`conn-status-chip conn-status-chip--${online === true ? 'online' : online === false ? 'offline' : 'unknown'}`}>
                  {online === true ? <span className="live-dot live-dot--green" aria-hidden="true" /> : online === false ? <WifiOff size={12} aria-hidden="true" /> : <Wifi size={12} aria-hidden="true" />}
                  {online === true ? 'Tudo conectado' : online === false ? 'PC offline' : 'Status desconhecido'}
                </span>
                {latencyMs && online ? (
                  <span className="conn-latency" aria-label={`Latência de ${latencyMs} milissegundos`}>
                    <Zap size={11} aria-hidden="true" /> {latencyMs} ms
                  </span>
                ) : null}
              </div>

              {/* Dispositivo */}
              <div className="conn-row">
                <span className="conn-icon conn-icon--device" aria-hidden="true">
                  <Smartphone size={21} />
                </span>
                <div className="conn-row-text">
                  <div className="conn-row-title">
                    <strong>{deviceName}</strong>
                    <span className="conn-role">este iPhone</span>
                  </div>
                  <span className="conn-row-sub">{deviceSub}</span>
                  <span className="conn-row-meta">
                    <Lock size={11} aria-hidden="true" /> {storageMeta}
                  </span>
                </div>
              </div>

              {/* Elo */}
              <div className={`conn-link ${online === true ? 'is-online' : online === false ? 'is-offline' : ''}`} aria-hidden="true">
                <span className="conn-link-line" />
                <span className="conn-link-badge">
                  {online === true ? <ShieldCheck size={14} /> : online === false ? <WifiOff size={14} /> : <Info size={14} />}
                </span>
                <span className="conn-link-line" />
                <span className="conn-link-caption">
                  {client.mode === 'demo' ? 'Conexão simulada' : 'HTTPS · gateway criptografado'}
                </span>
              </div>

              {/* PC */}
              <div className="conn-row">
                <span className={`conn-icon conn-icon--pc ${online === true ? 'is-online' : online === false ? 'is-offline' : ''}`} aria-hidden="true">
                  <Laptop size={21} />
                </span>
                <div className="conn-row-text">
                  <div className="conn-row-title">
                    <strong>{agentName}</strong>
                    <span className="conn-role">computador</span>
                  </div>
                  <span className="conn-row-sub">{pcSub || 'Zerith no seu PC'}</span>
                  <span className="conn-row-meta">
                    {online === true ? (
                      <>
                        <span className="live-dot live-dot--green" aria-hidden="true" /> Online agora
                        {latencyMs ? ` · ${latencyMs} ms de latência` : ''}
                      </>
                    ) : online === false ? (
                      <>
                        <WifiOff size={11} aria-hidden="true" /> Offline
                        {me?.agent?.lastSeenAt ? ` · visto ${lastSeenLabel(me.agent.lastSeenAt, now)}` : ''}
                      </>
                    ) : (
                      <>
                        <Info size={11} aria-hidden="true" /> Sem resposta do gateway
                      </>
                    )}
                  </span>
                </div>
              </div>

              {workspacePath ? (
                <div className="conn-workspace">
                  <span className="conn-workspace-icon" aria-hidden="true">
                    <FolderClosed size={13} />
                  </span>
                  <div className="conn-workspace-text">
                    <span className="conn-workspace-label">Workspace padrão</span>
                    <span className="conn-workspace-path mono" title={workspacePath}>
                      {shortenPath(workspacePath, 40)}
                    </span>
                  </div>
                </div>
              ) : null}

              {boot?.server?.hostname ? (
                <div className="conn-facts">
                  <span>
                    <span className="conn-fact-label">Host</span>
                    <span className="conn-fact-value mono">{boot.server.hostname}</span>
                  </span>
                  <span>
                    <span className="conn-fact-label">Protocolo</span>
                    <span className="conn-fact-value mono">v1</span>
                  </span>
                  {me?.gateway?.version ? (
                    <span>
                      <span className="conn-fact-label">Versão do gateway</span>
                      <span className="conn-fact-value mono">{me.gateway.version}</span>
                    </span>
                  ) : null}
                </div>
              ) : null}

              <div className="conn-gateway">
                <div className="conn-gateway-text">
                  <span className="conn-fact-label">Gateway</span>
                  <span className="conn-gateway-url mono" title={gatewayUrl}>
                    {gatewayUrl}
                  </span>
                </div>
                <button type="button" className="conn-copy" onClick={() => void copyGateway()} aria-label="Copiar URL do gateway">
                  <Copy size={14} aria-hidden="true" />
                </button>
              </div>

              {error && me ? (
                <div className="conn-inline-warn" role="status">
                  <TriangleAlert size={14} aria-hidden="true" />
                  <span>
                    {errorCode === 'agent_offline'
                      ? 'O PC está offline agora. As últimas conversas salvas continuam disponíveis na tela inicial.'
                      : 'Não foi possível atualizar todos os detalhes agora.'}
                  </span>
                </div>
              ) : null}

              {app.demo ? (
                <div className="conn-demo-actions">
                  <p>
                    <MonitorPlay size={13} aria-hidden="true" /> Você está no modo demonstração.
                  </p>
                  <button type="button" className="btn btn--ghost conn-demo-exit" onClick={() => void exitDemo()}>
                    <LogOut size={15} aria-hidden="true" /> Sair da demonstração
                  </button>
                </div>
              ) : (
                <div className="conn-actions">
                  <button
                    type="button"
                    className="btn btn--ghost conn-action-btn"
                    onClick={() => {
                      app.haptic('light');
                      void app.logout({ keepUrl: true, notice: 'Informe o gateway e um novo código de pareamento para reconectar este iPhone.' });
                    }}
                  >
                    <ArrowLeftRight size={15} aria-hidden="true" /> Trocar gateway
                  </button>
                  <button type="button" className="btn btn--danger-soft conn-action-btn" onClick={() => { app.haptic('warning'); setConfirmDisconnect(true); }}>
                    <LogOut size={15} aria-hidden="true" /> Desconectar este iPhone
                  </button>
                </div>
              )}
              {!app.demo ? (
                <p className="conn-hint">
                  <Info size={12} aria-hidden="true" /> Trocar de gateway ou re-parear exige um novo código gerado no PC.
                </p>
              ) : null}
            </div>
          )}
        </section>

        {/* ── Aparência ───────────────────────────────────────────────────── */}

        <section className="settings-section" aria-labelledby="sec-appearance">
          <div className="settings-section-head">
            <h2 id="sec-appearance" className="settings-section-title">
              Aparência
            </h2>
          </div>
          <div className="settings-card glass">
            <div className="setting-block">
              <div className="setting-label-row">
                <span className="setting-label-icon" aria-hidden="true">
                  <Sun size={16} />
                </span>
                <div>
                  <strong className="setting-label">Tema</strong>
                  <p className="setting-desc">Escolha como o Zerith se parece neste iPhone.</p>
                </div>
              </div>
              <div className="theme-seg" role="radiogroup" aria-label="Tema do app">
                {THEME_OPTIONS.map((opt) => {
                  const Icon = opt.icon;
                  const active = app.themePref === opt.value;
                  return (
                    <button
                      key={opt.value}
                      type="button"
                      role="radio"
                      aria-checked={active}
                      className={`theme-seg-item ${active ? 'is-active' : ''}`}
                      onClick={() => {
                        app.haptic('selection');
                        app.setThemePref(opt.value);
                      }}
                    >
                      <span className="theme-seg-icon" aria-hidden="true">
                        <Icon size={15} />
                      </span>
                      <span>{opt.label}</span>
                      {active ? (
                        <span className="theme-seg-check" aria-hidden="true">
                          <Check size={11} strokeWidth={3} />
                        </span>
                      ) : null}
                    </button>
                  );
                })}
              </div>
              <p className="setting-foot">
                {app.themePref === 'auto'
                  ? `Seguindo o sistema — ${app.effectiveTheme === 'dark' ? 'escuro' : 'claro'} agora.`
                  : `Tema ${app.themePref === 'dark' ? 'escuro' : 'claro'} ativo.`}{' '}
                O tema escolhido fica salvo neste dispositivo.
              </p>
            </div>

            <div className="setting-divider" role="separator" />

            <div className="setting-row">
              <span className="setting-label-icon" aria-hidden="true">
                <Vibrate size={16} />
              </span>
              <div className="setting-row-text">
                <strong className="setting-label">Vibração e hápticos</strong>
                <p className="setting-desc">
                  Toque suave ao aprovar, concluir e enviar.{app.native ? '' : ' Usa o retorno tátil do iPhone no app nativo.'}
                </p>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={app.hapticsEnabled}
                aria-label="Vibração e hápticos"
                className={`switch ${app.hapticsEnabled ? 'is-on' : ''}`}
                onClick={() => {
                  const next = !app.hapticsEnabled;
                  app.hapticsEnabled && app.haptic('selection');
                  app.setHapticsEnabled(next);
                  if (next) app.haptic('success');
                }}
              >
                <span className="switch-thumb" />
              </button>
            </div>
          </div>
        </section>

        {/* ── Sobre ───────────────────────────────────────────────────────── */}
        <section className="settings-section" aria-labelledby="sec-security">
          <div className="settings-section-head">
            <h2 id="sec-security" className="settings-section-title">
              Segurança
            </h2>
          </div>
          <div className="settings-card glass security-card">
            <div className="security-head">
              <span className="security-icon" aria-hidden="true">
                <ShieldCheck size={22} />
              </span>
              <div>
                <strong>Seus dados ficam com você</strong>
                <p>O Zerith foi desenhado para que o controle continue com você.</p>
              </div>
            </div>
            <ul className="security-list">
              <li>
                <span className="security-bullet" aria-hidden="true">
                  <KeyRound size={13} />
                </span>
                <span>
                  O token deste iPhone fica no <strong>{app.native ? 'Keychain' : 'armazenamento local'}</strong> e nunca é enviado ao
                  PC. O gateway guarda apenas o hash.
                </span>
              </li>
              <li>
                <span className="security-bullet" aria-hidden="true">
                  <Wifi size={13} />
                </span>
                <span>
                  O tráfego passa por <strong>HTTPS</strong> e o código de pareamento é de uso único, válido por 5 minutos.
                </span>
              </li>
              <li>
                <span className="security-bullet" aria-hidden="true">
                  <ShieldCheck size={13} />
                </span>
                <span>
                  Ações sensíveis só são executadas depois da sua <strong>aprovação explícita</strong> — e você pode interromper o
                  turno a qualquer momento.
                </span>
              </li>
            </ul>
            <p className="security-foot">
              <Info size={12} aria-hidden="true" /> Você pode revogar este ou outros dispositivos pareados em Segurança, logo abaixo: o
              gateway invalida o acesso na hora, sem mexer no PC.
            </p>
          </div>

          {/* v1.2 — bloqueio do app + dispositivos pareados */}
          <div className="settings-card devices-card">
            <div className="applock-row">
              <span className="setting-label-icon" aria-hidden="true">
                <Fingerprint size={16} />
              </span>
              <div className="applock-row-text">
                <strong className="setting-label" id="applock-label">
                  Bloqueio do app
                </strong>
                <p className="setting-desc">Pede {app.lockAvailable ? app.biometryLabel : 'Face ID, Touch ID ou senha do aparelho'} ao abrir, ao voltar do segundo plano e antes de aprovar ferramentas.</p>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={app.appLockEnabled}
                aria-label="Bloqueio do app"
                aria-describedby="applock-note"
                className={`switch ${app.appLockEnabled ? 'is-on' : ''}`}
                disabled={!app.lockAvailable}
                onClick={() => void toggleAppLock()}
              >
                <span className="switch-thumb" />
              </button>
            </div>
            <p className="applock-note" id="applock-note">
              {app.lockAvailable
                ? app.appLockEnabled
                  ? `Ativo — ${app.biometryLabel} é exigido ao abrir, ao voltar do segundo plano e antes de aprovar ferramentas.`
                  : `Desativado. Ao ativar, ${app.biometryLabel} será exigido para confirmar.`
                : app.demo
                  ? 'Disponível no app para iPhone. Na demonstração sem bridge nativo, o bloqueio não pode ser ativado.'
                  : 'Disponível no app para iPhone. No navegador não há biometria; o bloqueio usa Face ID, Touch ID ou a senha do aparelho no app nativo.'}
            </p>

            {app.lockAvailable && app.appLockEnabled ? (
              <div className="applock-timeout">
                <span className="applock-timeout-label">Tempo para bloquear</span>
                <div className="ext-seg applock-timeout-seg" role="radiogroup" aria-label="Tempo para bloquear em segundo plano">
                  {[
                    { ms: 0, label: 'Imediato' },
                    { ms: 30_000, label: '30 s' },
                    { ms: 60_000, label: '1 min' },
                    { ms: 300_000, label: '5 min' },
                  ].map((opt) => {
                    const active = app.appLockTimeoutMs === opt.ms;
                    return (
                      <button
                        key={opt.ms}
                        type="button"
                        role="radio"
                        aria-checked={active}
                        className={`ext-seg-btn ${active ? 'is-active' : ''}`}
                        onClick={() => {
                          if (!active) app.haptic('selection');
                          app.setAppLockTimeoutMs(opt.ms);
                        }}
                      >
                        {opt.label}
                      </button>
                    );
                  })}
                </div>
              </div>
            ) : null}

            <div className="setting-divider" role="separator" />

            <div className="devices-head">
              <span className="setting-label-icon" aria-hidden="true">
                <Smartphone size={16} />
              </span>
              <div className="devices-head-text">
                <div className="devices-title">
                  Dispositivos pareados
                  <span className="devices-count">{devicesLoading && devices.length === 0 ? '…' : devices.length}</span>
                </div>
                <p className="devices-desc">Aparelhos autorizados a acessar o seu PC. Revogue os que não usa mais.</p>
              </div>
              <button
                type="button"
                className="devices-refresh"
                onClick={() => {
                  app.haptic('light');
                  void loadDevices(true);
                }}
                disabled={devicesLoading}
                aria-label="Atualizar dispositivos pareados"
              >
                <RefreshCw size={15} className={devicesLoading ? 'spin' : ''} aria-hidden="true" />
              </button>
            </div>

            {devicesLoading && devices.length === 0 ? (
              <div className="devices-state" role="status">
                <Loader2 size={14} className="spin" aria-hidden="true" /> Carregando dispositivos…
              </div>
            ) : devicesError && devices.length === 0 ? (
              <div className="devices-state devices-state--error" role="alert">
                <TriangleAlert size={14} aria-hidden="true" />
                <span>Não foi possível listar os dispositivos.</span>
                <button type="button" className="link-btn" onClick={() => void loadDevices(false)}>
                  Tentar novamente
                </button>
              </div>
            ) : devices.length === 0 ? (
              <div className="devices-state">Nenhum dispositivo pareado encontrado.</div>
            ) : (
              <>
                <ul className="device-list" aria-label="Dispositivos pareados">
                  {devices.map((d) => {
                    const isPc = d.platform === 'macos' || d.platform === 'windows' || d.platform === 'linux';
                    const Icon = d.current ? Smartphone : isPc ? Laptop : Smartphone;
                    const seenMs = deviceTimeMs(d.lastSeenAt);
                    const createdMs = deviceTimeMs(d.createdAt);
                    const seen = seenMs ? lastSeenLabel(seenMs, now) : null;
                    return (
                      <li className="device-row" key={d.id}>
                        <span className={`device-icon ${d.current ? 'device-icon--current' : ''}`} aria-hidden="true">
                          <Icon size={16} />
                        </span>
                        <span className="device-text">
                          <span className="device-name">
                            {d.name}
                            {d.current ? <span className="device-current-badge">Este dispositivo</span> : null}
                          </span>
                          <span className="device-meta">
                            {platformLabel(d.platform)}
                            <span className="dotsep">·</span>
                            {d.current ? 'em uso agora' : seen ? `visto ${seen}` : 'sem registro de uso'}
                            {createdMs ? (
                              <>
                                <span className="dotsep">·</span>
                                pareado em {formatDateTime(createdMs)}
                              </>
                            ) : null}
                          </span>
                        </span>
                        <button
                          type="button"
                          className={`device-revoke ${d.current ? 'device-revoke--current' : ''}`}
                          onClick={() => openRevoke(d)}
                          aria-label={d.current ? `Revogar este dispositivo (${d.name})` : `Revogar ${d.name}`}
                        >
                          Revogar
                        </button>
                      </li>
                    );
                  })}
                </ul>
                <div className="devices-actions">
                  <button
                    type="button"
                    className="btn btn--danger-soft"
                    onClick={openRevokeOthers}
                    disabled={devices.filter((d) => !d.current).length === 0}
                  >
                    <LogOut size={14} aria-hidden="true" /> Remover outros dispositivos
                  </button>
                </div>
                <p className="devices-note">
                  “Remover outros dispositivos” encerra a autorização de todos os aparelhos exceto este. Revogar este iPhone desconecta o app e volta ao
                  pareamento. Senhas e tokens nunca aparecem nesta lista.
                </p>
              </>
            )}
          </div>
        </section>

        <details className="settings-fold">
          <summary>
            <span>Voz, autonomia e aprovações</span>
            <ChevronDown size={16} strokeWidth={1.75} aria-hidden="true" />
          </summary>
          <VoiceSettingsSection />
        </details>

        <section className="settings-section" aria-labelledby="sec-about">
          <div className="settings-section-head">
            <h2 id="sec-about" className="settings-section-title">
              Sobre
            </h2>
          </div>
          <div className="settings-card glass">
            <div className="about-brand">
              <BrandMark size={32} />
              <div className="about-brand-text">
                <strong>Zerith para iPhone</strong>
                <span>
                  Versão {appVersion} · build {build}
                </span>
              </div>
            </div>
            <div className="about-rows">
              <button
                type="button"
                className="about-row"
                onClick={() => {
                  app.haptic('light');
                  void checkAppUpdate();
                }}
                disabled={updateInfo.status === 'checking'}
              >
                <span className="about-row-icon about-row-icon--sapphire" aria-hidden="true">
                  <RefreshCw size={16} className={updateInfo.status === 'checking' ? 'spin' : undefined} />
                </span>
                <span className="about-row-text">
                  <strong>
                    {updateInfo.status === 'checking'
                      ? 'Verificando atualização…'
                      : updateInfo.status === 'available'
                        ? `Atualização disponível: ${updateInfo.latestVersion} (build ${updateInfo.latestBuild})`
                        : updateInfo.status === 'latest'
                          ? 'App atualizado'
                          : updateInfo.status === 'error'
                            ? 'Fonte do ESign com problema'
                            : 'Verificar atualização do IPA'}
                  </strong>
                  <small>
                    {updateInfo.status === 'available'
                      ? 'Abra o AltStore/ESign/Feather para instalar o novo IPA.'
                      : updateInfo.status === 'latest'
                        ? `Você está na versão ${appVersion} (build ${build}).`
                        : updateInfo.status === 'error'
                          ? updateInfo.message
                          : 'Consulta a fonte oficial do ESign e compara versão/build instalados.'}
                  </small>
                </span>
                <ChevronRight size={16} className="about-chev" aria-hidden="true" />
              </button>
              <button type="button" className="about-row" onClick={() => void shareApp()}>
                <span className="about-row-icon about-row-icon--sapphire" aria-hidden="true">
                  <Share2 size={16} />
                </span>
                <span className="about-row-text">
                  <strong>Compartilhar o Zerith</strong>
                  <small>Convide alguém para usar o Zerith no iPhone.</small>
                </span>
                <ChevronRight size={16} className="about-chev" aria-hidden="true" />
              </button>
              <button
                type="button"
                className="about-row"
                onClick={() => {
                  app.haptic('light');
                  void app.openLink(DOCS_URL);
                }}
              >
                <span className="about-row-icon about-row-icon--violet" aria-hidden="true">
                  <BookOpen size={16} />
                </span>
                <span className="about-row-text">
                  <strong>Documentação</strong>
                  <small>Como configurar o gateway e o agente no PC.</small>
                </span>
                <ExternalLink size={14} className="about-ext" aria-hidden="true" />
              </button>
              <button
                type="button"
                className="about-row"
                onClick={() => {
                  app.haptic('light');
                  void app.openLink(RELEASES_URL);
                }}
              >
                <span className="about-row-icon" aria-hidden="true">
                  <Megaphone size={16} />
                </span>
                <span className="about-row-text">
                  <strong>Novidades</strong>
                  <small>O que mudou nas últimas versões.</small>
                </span>
                <ExternalLink size={14} className="about-ext" aria-hidden="true" />
              </button>
              <button
                type="button"
                className="about-row"
                onClick={() => {
                  app.haptic('light');
                  void app.openLink(REPO_URL);
                }}
              >
                <span className="about-row-icon" aria-hidden="true">
                  <Code2 size={16} />
                </span>
                <span className="about-row-text">
                  <strong>Código-fonte</strong>
                  <small>Zerith é open source (GPL-3.0) no GitHub.</small>
                </span>
                <ExternalLink size={14} className="about-ext" aria-hidden="true" />
              </button>
            </div>

            {!app.demo ? (
              <button type="button" className="demo-entry demo-entry--compact" onClick={enterDemo}>
                <span className="demo-entry-icon" aria-hidden="true">
                  <MonitorPlay size={17} />
                </span>
                <span className="demo-entry-text">
                  <strong>Explorar demonstração</strong>
                  <small>Veja o app com um PC de exemplo, sem conectar.</small>
                </span>
                <ChevronRight size={17} className="demo-entry-arrow" aria-hidden="true" />
              </button>
            ) : (
              <div className="settings-demo-exit">
                <div>
                  <strong>Explorando a demonstração</strong>
                  <p>Dados fictícios de NOC, código e automação. Nada sai deste dispositivo.</p>
                </div>
                <button type="button" className="btn btn--ghost btn--sm" onClick={() => void exitDemo()}>
                  <LogOut size={14} aria-hidden="true" /> Sair da demo
                </button>
              </div>
            )}
          </div>
        </section>

        {/* ── Segurança ───────────────────────────────────────────────────── */}

        <footer className="settings-foot">
          <BrandMark size={26} />
          <div>
            <strong>Zerith</strong>
            <span>Seu agente no computador, onde você estiver.</span>
          </div>
          <span className="settings-foot-meta">
            <span>{client.mode === 'demo' ? 'Demo' : 'v' + appVersion}</span>
            {lastSeenDate(me) ? <span>Conectado em {lastSeenDate(me)}</span> : null}
          </span>
        </footer>
        <div className="settings-bottom-space" aria-hidden="true" />
      </div>

      {deviceAction ? (
        <BottomSheet
          dismissible={!deviceBusy}
          onDismiss={() => {
            if (!deviceBusy) setDeviceAction(null);
          }}
          role="alertdialog"
          ariaLabel={deviceAction.kind === 'revoke' ? 'Revogar dispositivo' : 'Remover outros dispositivos'}
          labelledBy="device-confirm-title"
          describedBy="device-confirm-desc"
          initialFocus=".device-confirm-cancel"
          className="sheet--confirm"
          layerClassName="sheet-layer--confirm"
        >
          <div className="confirm-head">
            <span className="confirm-icon" aria-hidden="true">
              {deviceAction.kind === 'revoke' && deviceAction.device.current ? <Smartphone size={20} /> : <LogOut size={20} />}
            </span>
            <div>
              <span className="eyebrow confirm-eyebrow">Segurança</span>
              <h2 id="device-confirm-title" className="sheet-title">
                {deviceAction.kind === 'revoke'
                  ? deviceAction.device.current
                    ? 'Revogar este dispositivo?'
                    : `Revogar ${deviceAction.device.name}?`
                  : 'Remover outros dispositivos?'}
              </h2>
            </div>
          </div>
          <p className="confirm-desc" id="device-confirm-desc">
            {deviceAction.kind === 'revoke'
              ? deviceAction.device.current
                ? 'Este iPhone perde o acesso ao gateway imediatamente: o token deixa de valer e o app volta para a tela de pareamento. Para voltar, gere um novo código no PC.'
                : `${deviceAction.device.name} perde o acesso ao gateway na próxima chamada. Para reconectar, será preciso parear de novo com um código gerado no PC.`
              : `Todos os dispositivos pareados, exceto este iPhone, serão revogados. ${devices.filter((d) => !d.current).length === 1 ? 'Um aparelho perderá' : `${devices.filter((d) => !d.current).length} aparelhos perderão`} o acesso ao gateway.`}
          </p>
          <div className="form-sheet-actions">
            <button type="button" className="btn btn--ghost device-confirm-cancel" onClick={() => setDeviceAction(null)} disabled={deviceBusy}>
              Cancelar
            </button>
            <button type="button" className="btn btn--danger" onClick={() => void doDeviceAction()} disabled={deviceBusy}>
              {deviceBusy ? <Loader2 size={16} className="spin" aria-hidden="true" /> : <LogOut size={15} aria-hidden="true" />}
              {deviceBusy ? 'Revogando…' : deviceAction.kind === 'revoke' ? 'Revogar' : 'Remover outros'}
            </button>
          </div>
          <div className="sheet-safe-space" />
        </BottomSheet>
      ) : null}

      {confirmDisconnect ? (
        <BottomSheet
          dismissible={!disconnecting}
          onDismiss={() => {
            if (!disconnecting) setConfirmDisconnect(false);
          }}
          role="alertdialog"
          ariaLabel="Desconectar este iPhone"
          labelledBy="disconnect-title"
          describedBy="disconnect-desc"
          initialFocus=".disconnect-cancel"
          className="sheet--confirm"
          layerClassName="sheet-layer--confirm"
        >
          <div className="confirm-head">
            <span className="confirm-icon confirm-icon--amber" aria-hidden="true">
              <LogOut size={22} />
            </span>
            <div>
              <span className="eyebrow confirm-eyebrow">Desconectar</span>
              <h2 id="disconnect-title" className="sheet-title">
                Desconectar este iPhone?
              </h2>
            </div>
          </div>
          <p className="confirm-desc" id="disconnect-desc">
            O token será removido do {app.native ? 'Keychain' : 'armazenamento local'} e você volta para a tela de pareamento. As
            conversas continuam salvas no seu PC.
          </p>
          <div className="form-sheet-actions">
            <button type="button" className="btn btn--ghost disconnect-cancel" onClick={() => setConfirmDisconnect(false)} disabled={disconnecting}>
              Cancelar
            </button>
            <button type="button" className="btn btn--danger" onClick={() => void doDisconnect()} disabled={disconnecting}>
              {disconnecting ? <Loader2 size={16} className="spin" aria-hidden="true" /> : <LogOut size={15} aria-hidden="true" />}
              {disconnecting ? 'Desconectando…' : 'Desconectar'}
            </button>
          </div>
          <div className="sheet-safe-space" />
        </BottomSheet>
      ) : null}
    </div>
  );
}

function lastSeenDate(me: MeResponse | null): string {
  if (!me?.agent?.lastSeenAt) return '';
  const raw = me.agent.lastSeenAt;
  const ms = typeof raw === 'number' ? (raw < 10_000_000_000 ? raw * 1000 : raw) : Date.parse(raw);
  if (!Number.isFinite(ms)) return '';
  if (Date.now() - ms < 5 * 60 * 1000) return '';
  return formatDateTime(ms);
}

/** createdAt/lastSeenAt podem vir em ms (número) ou ISO string. */
function deviceTimeMs(raw: number | string | null | undefined): number | null {
  if (raw === null || raw === undefined || raw === '') return null;
  if (typeof raw === 'number') return Number.isFinite(raw) ? (raw < 10_000_000_000 ? raw * 1000 : raw) : null;
  const asNum = Number(raw);
  if (Number.isFinite(asNum)) return asNum < 10_000_000_000 ? asNum * 1000 : asNum;
  const parsed = Date.parse(raw);
  return Number.isFinite(parsed) ? parsed : null;
}
