import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Archive,
  ChevronRight,
  CloudOff,
  FolderClosed,
  Loader2,
  Laptop,
  MessageSquare,
  Mic,
  RefreshCw,
  Search,
  SearchX,
  Settings,
  Sparkles,
  SquarePen,
  TriangleAlert,
  WifiOff,
  X,
} from 'lucide-react';
import { useApp } from '../app-context';
import { BrandMark, ProviderDot, Wordmark } from './Brand';
import { friendlyError, GatewayError } from '../lib/errors';
import {
  basename,
  formatNumber,
  greetingFor,
  lastSeenLabel,
  modelLabelFor,
  plural,
  providerKey,
  relativeTime,
  shortModelLabel,
} from '../lib/format';
import { onNativeLifecycle } from '../lib/bridge';
import { cacheBootstrap, cacheSessions, readCachedBootstrap, readCachedSessions } from '../lib/storage';
import { DEMO_USER_FIRST_NAME } from '../lib/demoData';
import type { Bootstrap, MeResponse, SessionSummary } from '../lib/types';

type FilterKey = 'all' | 'running' | 'archived';

const FILTERS: Array<{ key: FilterKey; label: string }> = [
  { key: 'all', label: 'Todas' },
  { key: 'running', label: 'Rodando' },
  { key: 'archived', label: 'Arquivadas' },
];

const CARD_SKELETONS = [0, 1, 2, 3];

type DateGroupKey = 'today' | 'yesterday' | 'week' | 'older';
const GROUP_ORDER: Array<{ key: DateGroupKey; label: string }> = [
  { key: 'today', label: 'Hoje' },
  { key: 'yesterday', label: 'Ontem' },
  { key: 'week', label: '7 dias' },
  { key: 'older', label: 'Mais antigas' },
];

function dateGroup(ts: number, now: number): DateGroupKey {
  const start = new Date(now);
  start.setHours(0, 0, 0, 0);
  const today = start.getTime();
  if (ts >= today) return 'today';
  if (ts >= today - 86400000) return 'yesterday';
  if (ts >= now - 7 * 86400000) return 'week';
  return 'older';
}

/**
 * Home — espelha a sidebar do Desktop no celular: marca + SquarePen/Settings,
 * saudação curta, linha do PC, botão "Nova conversa" hairline, busca, chips
 * segmentados monocromáticos e lista em linhas agrupadas por data.
 */
export function Home() {
  const app = useApp();
  const client = app.client;
  const [sessions, setSessions] = useState<SessionSummary[]>([]);
  const [total, setTotal] = useState(0);
  const [models, setModels] = useState<Bootstrap['models']>([]);
  const [me, setMe] = useState<MeResponse | null>(null);
  const [latencyMs, setLatencyMs] = useState<number | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const [cacheAt, setCacheAt] = useState<number | null>(null);
  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState<FilterKey>('all');
  const [now, setNow] = useState(() => Date.now());
  const aliveRef = useRef(true);
  const loadedOnceRef = useRef(false);
  const lastLoadAtRef = useRef(0);
  const searchRef = useRef<HTMLInputElement>(null);

  const load = useCallback(
    async (silent = false) => {
      if (!aliveRef.current) return;
      if (silent) setRefreshing(true);
      else if (!loadedOnceRef.current) setLoading(true);
      const t0 = performance.now();
      let rtt: number | null = null;
      const meP = client.me().then((m) => {
        rtt = performance.now() - t0;
        return m;
      });
      const [meRes, listRes, bootRes] = await Promise.allSettled([meP, client.listSessions({ limit: 100 }), client.bootstrap()]);
      if (!aliveRef.current) return;
      setNow(Date.now());
      if (meRes.status === 'fulfilled') {
        setMe(meRes.value);
        if (client.mode === 'demo') setLatencyMs(18 + (Math.floor(Date.now() / 1000) % 9));
        else if (rtt !== null) setLatencyMs(Math.max(1, Math.round(rtt)));
      }
      if (bootRes.status === 'fulfilled') {
        setModels(bootRes.value.models || []);
        if (client.mode === 'live') cacheBootstrap(client.baseUrl, bootRes.value);
      } else if (client.mode === 'live') {
        const cachedBoot = readCachedBootstrap<Bootstrap>(client.baseUrl);
        if (cachedBoot?.models) setModels(cachedBoot.models);
      }
      if (listRes.status === 'fulfilled') {
        const list = listRes.value;
        setSessions(list.sessions);
        setTotal(list.total);
        setError(null);
        setCacheAt(null);
        if (client.mode === 'live') cacheSessions(client.baseUrl, list.sessions);
      } else {
        setError(listRes.reason);
        if (client.mode === 'live') {
          const cached = readCachedSessions(client.baseUrl);
          if (cached && cached.sessions.length) {
            setSessions((prev) => (prev.length ? prev : cached.sessions));
            setCacheAt(cached.savedAt);
          }
        }
      }
      loadedOnceRef.current = true;
      setLoading(false);
      setRefreshing(false);
    },
    [client],
  );

  useEffect(() => {
    aliveRef.current = true;
    void load(false);
    const nowIv = window.setInterval(() => setNow(Date.now()), 30_000);
    // Atualização automática enquanto a Home está visível (turno rodando,
    // sessões concluídas no PC, status do agente).
    const pollIv = window.setInterval(() => {
      if (document.visibilityState === 'visible') void load(true);
    }, client.mode === 'demo' ? 4500 : 5000);
    const onVisible = () => {
      if (document.visibilityState === 'visible') void load(true);
    };
    const onFocus = () => {
      if (Date.now() - lastLoadAtRef.current > 1500) void load(true);
    };
    document.addEventListener('visibilitychange', onVisible);
    window.addEventListener('focus', onFocus);
    const offLifecycle = onNativeLifecycle((state) => {
      if (state === 'active') void load(true);
    });
    return () => {
      aliveRef.current = false;
      window.clearInterval(nowIv);
      window.clearInterval(pollIv);
      document.removeEventListener('visibilitychange', onVisible);
      window.removeEventListener('focus', onFocus);
      offLifecycle();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [load]);

  useEffect(() => {
    if (!loading && !refreshing) lastLoadAtRef.current = Date.now();
  }, [loading, refreshing]);

  const errorCode = error instanceof GatewayError ? error.code : error ? 'network_error' : null;
  const greeting = useMemo(() => {
    const name = client.mode === 'demo' ? DEMO_USER_FIRST_NAME : me?.device?.name ? extractGreetingName(me.device.name) : null;
    return greetingFor(new Date(now), name ? `iPhone de ${name}` : null);
  }, [now, me, client.mode]);

  const runningCount = useMemo(() => sessions.filter((s) => s.running).length, [sessions]);
  const counts = useMemo(
    () => ({
      // "Todas" reflete o total informado pelo PC (pode haver mais sessões do
      // que as 100 carregadas); os demais filtros contam a janela carregada.
      all: Math.max(total, sessions.length),
      running: runningCount,
      archived: sessions.filter((s) => s.archived).length,
    }),
    [sessions, runningCount, total],
  );

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    return sessions.filter((s) => {
      if (filter === 'running' && !s.running) return false;
      if (filter === 'archived' && !s.archived) return false;
      if (!q) return true;
      const modelLabel = modelLabelFor(s.model, models);
      return [s.title, s.preview, s.workspace || '', basename(s.workspace), modelLabel, s.model || ''].some((field) =>
        field.toLowerCase().includes(q),
      );
    });
  }, [sessions, filter, query, models]);

  const groups = useMemo(() => {
    const buckets = new Map<DateGroupKey, SessionSummary[]>();
    for (const s of filtered) {
      const key = dateGroup(s.updatedAt || 0, now);
      if (!buckets.has(key)) buckets.set(key, []);
      buckets.get(key)!.push(s);
    }
    return GROUP_ORDER.filter((g) => buckets.has(g.key)).map((g) => ({ ...g, items: buckets.get(g.key)! }));
  }, [filtered, now]);

  const online = me ? me.agent.online : errorCode === 'agent_offline' ? false : error ? null : true;
  const agentName = me?.agent.name || 'Seu PC';
  const lastSeen = me?.agent.lastSeenAt ? lastSeenLabel(me.agent.lastSeenAt, now) : '';
  const agentSubtitle = !me
    ? loading
      ? 'Verificando conexão…'
      : errorCode === 'agent_offline'
        ? 'Offline'
        : error
          ? 'Gateway indisponível'
          : 'Online'
    : me.agent.online
      ? `Online${latencyMs ? ` · ${latencyMs} ms` : ''}`
      : `Offline${lastSeen ? ` · visto ${lastSeen}` : ''}`;

  const openSession = (session: SessionSummary) => {
    app.haptic('light');
    app.openChat(session.id);
  };

  const clearSearch = () => {
    setQuery('');
    searchRef.current?.focus();
  };

  const retry = () => {
    app.haptic('light');
    void load(false);
  };

  const openNew = () => {
    app.haptic('light');
    app.navigate('/new');
  };

  const showErrorBanner = Boolean(error) && sessions.length > 0;
  const showErrorState = Boolean(error) && sessions.length === 0 && !loading;
  const filterLabel = FILTERS.find((f) => f.key === filter)?.label.toLowerCase() || 'conversas';

  return (
    <div className="screen home-screen">
      <div className="scroll home-scroll" id="home-scroll">
        <header className="home-top">
          <div className="brand-button" aria-label="Zerith">
            <BrandMark size={26} />
            <Wordmark />
          </div>
          <div className="home-top-actions">
            {app.demo ? (
              <span className="demo-chip" aria-label="Modo demonstração">
                demo
              </span>
            ) : null}
            <button
              type="button"
              className="icon-btn icon-btn--glass"
              onClick={() => {
                app.haptic('light');
                app.navigate('/settings');
              }}
              aria-label="Abrir ajustes"
            >
              <Settings size={18} strokeWidth={1.75} />
            </button>
          </div>
        </header>

        <section className="home-hero" aria-labelledby="home-greeting">
          <p className="home-date">{greeting.dateLabel}</p>
          <h1 id="home-greeting" className="home-greeting">
            {greeting.saudacao}
            {greeting.name ? <span className="home-greeting-name">, {greeting.name}</span> : null}.
          </h1>
          <p className="home-sub">
            {loading && !me
              ? 'Conectando ao seu computador…'
              : online === false
                ? 'Seu agente está offline. Estas são as últimas conversas salvas.'
                : online === null
                  ? 'Sem conexão com o gateway. Verifique sua rede e tente novamente.'
                  : runningCount > 0
                    ? `Seu agente está trabalhando em ${plural(runningCount, 'conversa', 'conversas')} agora.`
                    : 'Seu agente está pronto. Escolha uma conversa ou comece uma nova.'}
          </p>
        </section>

        <button
          type="button"
          className={`agent-bar ${online === false ? 'agent-bar--offline' : ''} ${online === null ? 'agent-bar--unknown' : ''}`}
          onClick={() => {
            app.haptic('light');
            app.navigate('/settings');
          }}
          aria-label={`Status do computador: ${agentName}, ${agentSubtitle}. Abrir ajustes de conexão.`}
        >
          <span className="agent-bar-avatar" aria-hidden="true">
            <Laptop size={16} strokeWidth={1.75} />
          </span>
          <span className="agent-bar-text">
            <span className="agent-bar-name">{me ? agentName : loading ? <span className="skeleton skeleton--line" style={{ width: 92, height: 12 }} /> : 'Seu PC'}</span>
            <span className="agent-bar-status">
              <span
                className={`live-dot ${online === false ? 'live-dot--amber' : online === null ? 'live-dot--muted' : 'live-dot--green'}`}
                aria-hidden="true"
              />
              <span>{agentSubtitle}</span>
            </span>
          </span>
          <ChevronRight size={16} strokeWidth={1.75} className="agent-bar-chevron" aria-hidden="true" />
        </button>

        <button type="button" className="fab" onClick={openNew} aria-label="Nova conversa">
          <SquarePen size={16} strokeWidth={1.75} aria-hidden="true" />
          <span className="fab-label">Nova conversa</span>
          <span className="fab-spacer" aria-hidden="true" />
          <ChevronRight size={16} strokeWidth={1.75} className="fab-arrow" aria-hidden="true" />
        </button>

        <div className="home-toolbar">
          <div className="section-head">
            <h2 className="section-title">Conversas</h2>
            <span className="section-count" aria-live="polite">
              {refreshing ? <Loader2 size={12} className="spin" aria-hidden="true" /> : null}
              {loading && !loadedOnceRef.current ? 'carregando…' : plural(total || sessions.length, 'conversa', 'conversas')}
            </span>
          </div>

          <div className={`search-field ${query ? 'has-query' : ''}`}>
            <Search size={16} strokeWidth={1.75} className="search-icon" aria-hidden="true" />
            <input
              ref={searchRef}
              type="search"
              className="search-input"
              placeholder="Buscar por título, workspace ou modelo"
              aria-label="Buscar conversas"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Escape') {
                  e.preventDefault();
                  setQuery('');
                }
              }}
              autoCapitalize="none"
              autoCorrect="off"
              spellCheck={false}
              enterKeyHint="search"
            />
            {query ? (
              <button type="button" className="search-clear" onClick={clearSearch} aria-label="Limpar busca">
                <X size={14} strokeWidth={1.75} />
              </button>
            ) : null}
          </div>

          <div className="filter-chips" role="group" aria-label="Filtrar conversas">
            {FILTERS.map((f) => {
              const active = filter === f.key;
              return (
                <button
                  key={f.key}
                  type="button"
                  className={`chip ${active ? 'chip--active' : ''}`}
                  aria-pressed={active}
                  onClick={() => {
                    app.haptic('selection');
                    setFilter(f.key);
                  }}
                >
                  {f.key === 'running' ? <span className="chip-live" aria-hidden="true" /> : null}
                  {f.key === 'archived' ? <Archive size={12} strokeWidth={1.75} aria-hidden="true" /> : null}
                  <span>{f.label}</span>
                  <span className="chip-count">{counts[f.key]}</span>
                </button>
              );
            })}
          </div>
        </div>

        {showErrorBanner ? (
          <div className={`offline-banner ${errorCode === 'agent_offline' ? 'offline-banner--amber' : ''}`} role="status">
            <span className="offline-banner-icon" aria-hidden="true">
              {errorCode === 'agent_offline' ? <WifiOff size={16} strokeWidth={1.75} /> : <CloudOff size={16} strokeWidth={1.75} />}
            </span>
            <div className="offline-banner-text">
              <strong>{errorCode === 'agent_offline' ? 'Seu PC está offline' : 'Sem conexão com o gateway'}</strong>
              <span>
                Mostrando as últimas conversas salvas{cacheAt ? ` · atualizadas ${relativeTime(cacheAt, now)}` : ''}.
              </span>
            </div>
            <button type="button" className="offline-banner-btn" onClick={retry} disabled={refreshing} aria-label="Tentar atualizar agora">
              <RefreshCw size={14} strokeWidth={1.75} className={refreshing ? 'spin' : ''} aria-hidden="true" />
              <span>Atualizar</span>
            </button>
          </div>
        ) : null}

        {loading && !loadedOnceRef.current ? (
          <div className="session-list session-list--skeleton" aria-busy="true" aria-label="Carregando conversas">
            {CARD_SKELETONS.map((i) => (
              <div className="session-card session-card--skeleton" key={i} aria-hidden="true">
                <div className="skeleton skeleton--line" style={{ width: `${62 - i * 6}%`, height: 14 }} />
                <div className="skeleton skeleton--line" style={{ width: '92%', height: 11, marginTop: 10 }} />
                <div className="skeleton skeleton--line" style={{ width: '68%', height: 11, marginTop: 6 }} />
                <div className="session-foot">
                  <div className="skeleton skeleton--line" style={{ width: 154, height: 10 }} />
                  <div className="skeleton skeleton--line" style={{ width: 44, height: 10 }} />
                </div>
              </div>
            ))}
          </div>
        ) : showErrorState ? (
          <div className="state-card glass" role="alert">
            <div className={`state-icon ${errorCode === 'agent_offline' ? 'state-icon--amber' : errorCode === 'unauthorized' ? 'state-icon--red' : 'state-icon--sapphire'}`} aria-hidden="true">
              {errorCode === 'agent_offline' ? <WifiOff size={20} strokeWidth={1.75} /> : errorCode === 'unauthorized' ? <TriangleAlert size={20} strokeWidth={1.75} /> : <CloudOff size={20} strokeWidth={1.75} />}
            </div>
            <h3 className="state-title">
              {errorCode === 'agent_offline'
                ? 'Seu PC está offline'
                : errorCode === 'unauthorized'
                  ? 'Sua sessão expirou'
                  : 'Não conseguimos falar com o gateway'}
            </h3>
            <p className="state-desc">
              {errorCode === 'agent_offline' ? (
                <>
                  O Zerith precisa do computador ligado e do <code className="mono-inline">zerith mobile serve</code> rodando. Assim que ele
                  voltar, suas conversas aparecem aqui automaticamente.
                </>
              ) : errorCode === 'unauthorized' ? (
                'O gateway não reconhece mais este dispositivo. Pareie o iPhone novamente para continuar.'
              ) : (
                friendlyError(error, 'home')
              )}
            </p>
            <div className="state-actions">
              {errorCode === 'unauthorized' ? (
                <button type="button" className="btn btn--primary" onClick={() => void app.logout({ notice: 'Sua sessão expirou. Pareie o iPhone novamente para continuar.' })}>
                  <RefreshCw size={16} strokeWidth={1.75} aria-hidden="true" /> Parear novamente
                </button>
              ) : (
                <button type="button" className="btn btn--primary" onClick={retry} disabled={refreshing}>
                  <RefreshCw size={16} strokeWidth={1.75} className={refreshing ? 'spin' : ''} aria-hidden="true" /> {refreshing ? 'Tentando…' : 'Tentar novamente'}
                </button>
              )}
              <button type="button" className="btn btn--ghost" onClick={() => app.navigate('/settings')}>
                Abrir ajustes
              </button>
            </div>
            {errorCode !== 'unauthorized' ? (
              <p className="state-foot">
                <span className={`live-dot ${online === false ? 'live-dot--amber' : 'live-dot--muted'}`} aria-hidden="true" />
                Tentamos reconectar sozinhos a cada poucos segundos.
              </p>
            ) : null}
          </div>
        ) : filtered.length === 0 ? (
          <div className="state-card state-card--empty glass" role="status">
            <div className="state-icon" aria-hidden="true">
              {query.trim() ? <SearchX size={20} strokeWidth={1.75} /> : filter === 'archived' ? <Archive size={20} strokeWidth={1.75} /> : filter === 'running' ? <Sparkles size={20} strokeWidth={1.75} /> : <MessageSquare size={20} strokeWidth={1.75} />}
            </div>
            <h3 className="state-title">
              {query.trim()
                ? <>Nada encontrado para “{query.trim()}”</>
                : filter === 'running'
                  ? 'Nenhum turno em andamento'
                  : filter === 'archived'
                    ? 'Nenhuma conversa arquivada'
                    : 'Tudo tranquilo por aqui'}
            </h3>
            <p className="state-desc">
              {query.trim()
                ? 'Tente outro termo, o nome de um workspace ou o modelo usado na conversa.'
                : filter === 'running'
                  ? 'Quando o Zerith estiver trabalhando em algo, você acompanha o progresso por aqui.'
                  : filter === 'archived'
                    ? 'Conversas arquivadas ficam guardadas fora da lista principal, sem serem excluídas.'
                    : 'Comece uma nova conversa para colocar o Zerith para trabalhar no seu PC.'}
            </p>
            <div className="state-actions">
              {query.trim() ? (
                <button type="button" className="btn btn--primary" onClick={clearSearch}>
                  <X size={16} strokeWidth={1.75} aria-hidden="true" /> Limpar busca
                </button>
              ) : filter !== 'all' ? (
                <button type="button" className="btn btn--primary" onClick={() => setFilter('all')}>
                  Ver todas as conversas
                </button>
              ) : (
                <button type="button" className="btn btn--primary" onClick={openNew}>
                  <SquarePen size={16} strokeWidth={1.75} aria-hidden="true" /> Nova conversa
                </button>
              )}
            </div>
          </div>
        ) : (
          <div className="session-groups" role="list" aria-label={`Conversas — ${filterLabel}`}>
            {groups.map((group) => (
              <section className="session-group" key={group.key} aria-label={group.label}>
                <h3 className="session-group-label">{group.label}</h3>
                <div className="session-list">
                  {group.items.map((s) => {
                    const modelLabel = shortModelLabel(modelLabelFor(s.model, models));
                    const provider = s.provider || providerKey(null, s.model);
                    const ws = basename(s.workspace) || 'workspace';
                    return (
                      <button
                        key={s.id}
                        type="button"
                        role="listitem"
                        className={`session-card ${s.running ? 'session-card--running' : ''} ${s.archived ? 'session-card--archived' : ''}`}
                        onClick={() => openSession(s)}
                        aria-label={`${s.title}. ${s.preview}. ${s.running ? 'Respondendo agora.' : ''} ${s.archived ? 'Arquivada.' : ''} ${modelLabel}, workspace ${ws}, ${relativeTime(s.updatedAt, now)}.`}
                      >
                        <div className="session-top">
                          <h3 className="session-title">
                            {s.running ? <span className="session-running-dot" aria-hidden="true" /> : null}
                            {s.sourceProfile === 'voice' ? (
                              <Mic size={13} strokeWidth={2} style={{ marginRight: 5, opacity: 0.85, flexShrink: 0 }} aria-hidden="true" />
                            ) : null}
                            {s.title}
                          </h3>
                          {s.running ? (
                            <span className="session-running-label">Respondendo</span>
                          ) : (
                            <span className="session-time">{relativeTime(s.updatedAt, now)}</span>
                          )}
                        </div>
                        <div className="session-foot">
                          <div className="session-tags">
                            <span className="meta-pill" title={s.workspace || ''}>
                              <FolderClosed size={12} strokeWidth={1.75} aria-hidden="true" />
                              <span className="meta-pill-text">{ws}</span>
                            </span>
                            <span className={`model-tag model-tag--${provider}`} title={modelLabelFor(s.model, models)}>
                              <ProviderDot provider={s.provider} modelId={s.model} />
                              <span>{modelLabel}</span>
                            </span>
                            {s.archived && !s.running ? (
                              <span className="archived-label">
                                <Archive size={11} strokeWidth={1.75} aria-hidden="true" /> Arquivada
                              </span>
                            ) : null}
                          </div>
                        </div>
                      </button>
                    );
                  })}
                </div>
              </section>
            ))}
            {!query && filter === 'all' && total > sessions.length ? (
              <p className="list-footnote">
                Mostrando {formatNumber(sessions.length)} de {formatNumber(total)} conversas · use a busca para encontrar as demais.
              </p>
            ) : null}
          </div>
        )}

        <div className="home-bottom-space" aria-hidden="true" />
      </div>
      {app.demo ? <span className="sr-only" role="status">Modo demonstração ativo. Nenhum dado real é enviado.</span> : null}
    </div>
  );
}

/** Extrai "Marina" de "iPhone de Marina" para a saudação. */
function extractGreetingName(deviceName: string): string | null {
  const clean = (deviceName || '').trim();
  if (!clean) return null;
  const m = clean.match(/^(?:iPhone|iPad|celular|telefone|dispositivo)\s+d[eo]\s+(.+)$/i);
  if (m && m[1]) return m[1].split(/\s+/)[0];
  if (clean.length <= 16 && !/iphone|ipad/i.test(clean)) return clean.split(/\s+/)[0];
  return null;
}
