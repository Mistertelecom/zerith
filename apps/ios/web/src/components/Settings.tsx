import { useCallback, useEffect, useRef, useState } from 'react';
import {
  ArrowLeftRight,
  BookOpen,
  Check,
  ChevronLeft,
  ChevronRight,
  Code2,
  Copy,
  ExternalLink,
  FolderClosed,
  Info,
  KeyRound,
  Laptop,
  Loader2,
  Lock,
  LogOut,
  Moon,
  Monitor,
  RefreshCw,
  Share2,
  ShieldCheck,
  Smartphone,
  Sparkles,
  Sun,
  TriangleAlert,
  Vibrate,
  Wifi,
  WifiOff,
  Zap,
} from 'lucide-react';
import { useApp } from '../app-context';
import { BrandMark } from './Brand';
import { BottomSheet } from './Sheet';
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
import type { ThemePref } from '../lib/theme';
import type { Bootstrap, MeResponse } from '../lib/types';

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
  const aliveRef = useRef(true);
  const loadedRef = useRef(false);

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

  useEffect(() => {
    void load(false);
    const iv = window.setInterval(() => setNow(Date.now()), 30_000);
    return () => window.clearInterval(iv);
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

  const deviceName = client.mode === 'demo' ? 'iPhone de João' : nativeInfo?.name || me?.device?.name || 'iPhone';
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

  const goHome = () => {
    app.haptic('light');
    app.navigate('/home');
  };

  const copyGateway = async () => {
    if (!gatewayUrl || gatewayUrl === '—') return;
    const ok = await copyText(gatewayUrl);
    app.toast(ok ? 'URL do gateway copiada' : 'Não foi possível copiar a URL', ok ? 'success' : 'warning');
    if (ok) app.haptic('light');
  };

  const shareApp = async () => {
    app.haptic('light');
    await app.share({
      title: 'Zerith — seu agente no bolso',
      text: `Conheça o Zerith: seu agente no computador, no seu bolso. ${REPO_URL}`,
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

  const backTo = () => {
    if (window.history.length > 1) window.history.back();
    else goHome();
  };

  return (
    <div className="screen settings-screen">
      <header className="settings-top">
        <button type="button" className="icon-btn icon-btn--glass" onClick={backTo} aria-label="Voltar">
          <ChevronLeft size={23} />
        </button>
        <span className="settings-top-title">Ajustes</span>
        <span className="settings-top-spacer" aria-hidden="true" />
      </header>

      <div className="scroll settings-scroll">
        <section className="settings-hero" aria-labelledby="settings-heading">
          <p className="eyebrow">
            <span className="eyebrow-line" aria-hidden="true" />
            Seu espaço
          </p>
          <h1 id="settings-heading" className="settings-title">
            Ajustes<span className="settings-title-dot">.</span>
          </h1>
          <p className="settings-lede">Conexão com o seu PC, aparência e segurança — tudo em um só lugar.</p>
          {app.demo ? (
            <div className="settings-demo-note">
              <Sparkles size={14} aria-hidden="true" />
              <span>
                Você está na <strong>demonstração</strong>. Nada aqui conecta a um PC real ou envia dados.
              </span>
            </div>
          ) : null}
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
                      <span className="conn-fact-label">Gateway</span>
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
                    <Sparkles size={13} aria-hidden="true" /> Você está no modo demonstração.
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
                    <LogOut size={15} aria-hidden="true" /> Desconectar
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
        <section className="settings-section" aria-labelledby="sec-about">
          <div className="settings-section-head">
            <h2 id="sec-about" className="settings-section-title">
              Sobre
            </h2>
          </div>
          <div className="settings-card glass">
            <div className="about-brand">
              <BrandMark size={46} glow />
              <div className="about-brand-text">
                <strong>Zerith para iPhone</strong>
                <span>
                  Versão {appVersion} · build {build}
                </span>
              </div>
              <span className="about-badge">obsidiana &amp; safira</span>
            </div>
            <div className="about-rows">
              <button type="button" className="about-row" onClick={() => void shareApp()}>
                <span className="about-row-icon about-row-icon--sapphire" aria-hidden="true">
                  <Share2 size={16} />
                </span>
                <span className="about-row-text">
                  <strong>Compartilhar o Zerith</strong>
                  <small>Convide alguém para ter o agente no bolso.</small>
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
                <span className="about-row-icon about-row-icon--green" aria-hidden="true">
                  <Sparkles size={16} />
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
                  <Sparkles size={17} />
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
                <p>O Zerith foi desenhado para que o controle continue no seu bolso.</p>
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
              <Info size={12} aria-hidden="true" /> Para revogar este dispositivo, remova-o nas configurações do Zerith no PC. O app
              não expõe revogação remota.
            </p>
          </div>
        </section>

        <footer className="settings-foot">
          <BrandMark size={26} />
          <div>
            <strong>Zerith</strong>
            <span>Seu agente no computador, no seu bolso.</span>
          </div>
          <span className="settings-foot-meta">
            <span>{client.mode === 'demo' ? 'Demo' : 'v' + appVersion}</span>
            {lastSeenDate(me) ? <span>Conectado em {lastSeenDate(me)}</span> : null}
          </span>
        </footer>
        <div className="settings-bottom-space" aria-hidden="true" />
      </div>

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
