import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  CheckCircle2,
  ChevronRight,
  Copy,
  FolderClosed,
  Loader2,
  MessageSquare,
  RefreshCw,
  Search,
  SearchX,
  Server,
  ShieldCheck,
  ShieldX,
  TriangleAlert,
  WifiOff,
  X,
} from 'lucide-react';
import { useApp } from '../app-context';
import { BrandMark, Wordmark } from './Brand';
import { BottomSheet, SheetHeader } from './Sheet';
import { copyText } from '../lib/clipboard';
import { friendlyError, GatewayError } from '../lib/errors';
import { formatNumber, lastSeenLabel, relativeTime } from '../lib/format';
import type { InventoryDevice, InventoryResponse } from '../lib/types';

type StatusKey = 'all' | 'online' | 'offline' | 'unknown';
const STATUS_FILTERS: Array<{ key: StatusKey; label: string }> = [
  { key: 'all', label: 'Todos' },
  { key: 'online', label: 'Online' },
  { key: 'offline', label: 'Offline' },
  { key: 'unknown', label: 'Sem status' },
];

const VENDOR_LABELS: Record<string, string> = {
  mikrotik_router_os: 'MikroTik RouterOS',
  mikrotik: 'MikroTik',
  huawei_olt: 'Huawei OLT',
  cisco_ios: 'Cisco IOS',
  cisco: 'Cisco',
  linux: 'Linux',
  ubiquiti_unifi: 'UniFi',
  fortinet_fortigate: 'FortiGate',
  juniper_junos: 'Juniper Junos',
  snmp: 'SNMP',
};
const ROLE_LABELS: Record<string, string> = {
  border: 'Borda',
  core: 'Core',
  olt: 'OLT',
  access: 'Acesso',
  server: 'Servidor',
  storage: 'Armazenamento',
  firewall: 'Firewall',
  switch: 'Switch',
  router: 'Roteador',
};
const TRANSPORT_LABELS: Record<string, string> = {
  ssh: 'SSH',
  telnet: 'Telnet',
  snmp: 'SNMP',
  https: 'HTTPS',
  winrm: 'WinRM',
  api: 'API',
  local: 'Local',
};

function vendorLabel(v?: string | null): string {
  if (!v) return '—';
  return VENDOR_LABELS[v.toLowerCase()] || v.replace(/_/g, ' ');
}
function roleLabel(v?: string | null): string {
  if (!v) return '—';
  return ROLE_LABELS[v.toLowerCase()] || v.replace(/_/g, ' ');
}
function transportLabel(v?: string | null): string {
  if (!v) return '—';
  return TRANSPORT_LABELS[v.toLowerCase()] || v.toUpperCase();
}
function statusOf(d: InventoryDevice): 'online' | 'offline' | 'unknown' {
  return d.lastReachable === true ? 'online' : d.lastReachable === false ? 'offline' : 'unknown';
}
const STATUS_TEXT: Record<'online' | 'offline' | 'unknown', string> = {
  online: 'Online',
  offline: 'Offline',
  unknown: 'Sem status',
};
function clientLabel(c: string | null | undefined): string {
  if (!c) return 'Sem cliente';
  return c.replace(/[-_]/g, ' ');
}
function normalize(s: string): string {
  return s
    .normalize('NFD')
    .replace(/[\u0300-\u036f]/g, '')
    .toLowerCase();
}
function deviceSearchText(d: InventoryDevice): string {
  return normalize(
    [d.name, d.host, d.client || '', d.site || '', d.vendor || '', d.role || '', d.user || '', d.observedHostname || '', ...(d.tags || [])].join(' '),
  );
}
function rttLabel(ms?: number | null): string {
  if (ms === null || ms === undefined) return '—';
  return `${ms} ms`;
}
function absoluteDate(ts?: number | string | null): string {
  if (!ts) return '—';
  const d = new Date(typeof ts === 'string' ? Number(ts) || ts : ts);
  if (Number.isNaN(d.getTime())) return '—';
  try {
    return d.toLocaleString('pt-BR', { day: '2-digit', month: 'short', year: 'numeric', hour: '2-digit', minute: '2-digit' });
  } catch {
    return d.toLocaleString();
  }
}

/**
 * Inventário (v1.2) — tela séria e densa no padrão do Desktop: resumo em
 * faixa hairline, busca, chips de status, grupos por cliente e linhas hairline.
 * Toque abre um sheet com os campos do contrato (nunca secretRef etc.).
 */
export function Inventory() {
  const app = useApp();
  const client = app.client;
  const [data, setData] = useState<InventoryResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState<StatusKey>('all');
  const [selected, setSelected] = useState<InventoryDevice | null>(null);
  const [copied, setCopied] = useState(false);
  const [now, setNow] = useState(() => Date.now());
  const aliveRef = useRef(true);
  const loadedRef = useRef(false);

  const load = useCallback(
    async (silent = false) => {
      if (!aliveRef.current) return;
      if (silent) setRefreshing(true);
      else if (!loadedRef.current) setLoading(true);
      try {
        const res = await client.getInventory();
        if (!aliveRef.current) return;
        setData(res);
        setError(null);
        setNow(Date.now());
      } catch (err) {
        if (!aliveRef.current) return;
        setError(err);
      } finally {
        if (aliveRef.current) {
          setLoading(false);
          setRefreshing(false);
          loadedRef.current = true;
        }
      }
    },
    [client],
  );

  useEffect(() => {
    aliveRef.current = true;
    void load(false);
    const iv = window.setInterval(() => setNow(Date.now()), 30_000);
    return () => {
      aliveRef.current = false;
      window.clearInterval(iv);
    };
  }, [load]);

  const errorCode = error instanceof GatewayError ? error.code : error ? 'network_error' : null;

  const summary = data?.summary ?? { total: 0, online: 0, offline: 0, unknown: 0, clients: 0 };
  const q = normalize(query.trim());
  const groups = useMemo(() => {
    if (!data) return [];
    return data.clients
      .map((g) => {
        const devices = g.devices.filter((d) => {
          const st = statusOf(d);
          if (filter !== 'all' && st !== filter) return false;
          if (q && !deviceSearchText(d).includes(q)) return false;
          return true;
        });
        return { ...g, devices, shown: devices.length };
      })
      .filter((g) => g.shown > 0);
  }, [data, filter, q]);
  const shownCount = groups.reduce((n, g) => n + g.shown, 0);
  const hasAny = (data?.summary.total ?? 0) > 0;
  const filterActive = filter !== 'all' || q.length > 0;

  const clearSearch = () => setQuery('');
  const select = (d: InventoryDevice) => {
    app.haptic('light');
    setCopied(false);
    setSelected(d);
  };
  const closeDetail = () => {
    setSelected(null);
    setCopied(false);
  };
  const copyHost = async (host: string) => {
    app.haptic('light');
    const ok = await copyText(host);
    if (ok) {
      setCopied(true);
      app.toast('Host copiado.', 'success');
      window.setTimeout(() => setCopied(false), 1800);
    } else {
      app.toast('Não foi possível copiar o host.', 'warning');
    }
  };

  const refresh = () => {
    app.haptic('light');
    void load(true);
  };

  return (
    <div className="screen inventory-screen">
      <div className="scroll ext-scroll" id="inventory-scroll">
        <header className="ext-top">
          <span className="brand-button" aria-label="Zerith">
            <BrandMark size={26} />
            <Wordmark />
          </span>
          <button type="button" className="icon-btn icon-btn--glass" onClick={refresh} aria-label="Atualizar inventário" disabled={refreshing}>
            <RefreshCw size={18} strokeWidth={1.75} className={refreshing ? 'spin' : ''} />
          </button>
        </header>

        <section className="ext-hero" aria-labelledby="inventory-heading">
          <h1 id="inventory-heading" className="ext-title">
            Inventário
          </h1>
          <p className="ext-lede">
            Equipamentos e credenciais configuradas no seu PC. Somente leitura — o Zerith não altera nada por aqui.
          </p>
        </section>

        {loading && !data ? (
          <>
            <div className="inv-summary inv-summary--skeleton" aria-hidden="true">
              {[0, 1, 2, 3].map((i) => (
                <div className="inv-stat" key={i}>
                  <span className="skeleton skeleton--line" style={{ width: 38, height: 10 }} />
                  <span className="skeleton skeleton--line" style={{ width: 24, height: 20, marginTop: 8 }} />
                </div>
              ))}
            </div>
            <div className="inv-skeleton" aria-busy="true" aria-label="Carregando inventário">
              {[0, 1, 2, 3, 4, 5].map((i) => (
                <div className="inv-row inv-row--skeleton" key={i} aria-hidden="true">
                  <div className="skeleton skeleton--line" style={{ width: `${48 + (i % 3) * 8}%`, height: 14 }} />
                  <div className="skeleton skeleton--line" style={{ width: '72%', height: 11, marginTop: 9 }} />
                  <div className="skeleton skeleton--line" style={{ width: '56%', height: 11, marginTop: 7 }} />
                </div>
              ))}
            </div>
          </>
        ) : error && !data ? (
          <div className="state-card glass inv-state" role="alert">
            <div className={`state-icon ${errorCode === 'agent_offline' ? 'state-icon--amber' : errorCode === 'unauthorized' ? 'state-icon--red' : ''}`} aria-hidden="true">
              {errorCode === 'agent_offline' ? <WifiOff size={20} strokeWidth={1.75} /> : errorCode === 'unauthorized' ? <TriangleAlert size={20} strokeWidth={1.75} /> : <Server size={20} strokeWidth={1.75} />}
            </div>
            <h2 className="state-title">
              {errorCode === 'agent_offline'
                ? 'Seu PC está offline'
                : errorCode === 'unauthorized'
                  ? 'Sua sessão expirou'
                  : 'Não foi possível carregar o inventário'}
            </h2>
            <p className="state-desc">
              {errorCode === 'agent_offline'
                ? 'O inventário fica no computador. Ligue o PC e deixe o agente conectado para consultar os dispositivos.'
                : errorCode === 'unauthorized'
                  ? 'O gateway não reconhece mais este dispositivo. Pareie o iPhone novamente para continuar.'
                  : friendlyError(error, 'home')}
            </p>
            <div className="state-actions">
              {errorCode === 'unauthorized' ? (
                <button type="button" className="btn btn--primary" onClick={() => void app.logout({ notice: 'Sua sessão expirou. Pareie o iPhone novamente para continuar.' })}>
                  <RefreshCw size={16} strokeWidth={1.75} aria-hidden="true" /> Parear novamente
                </button>
              ) : (
                <button type="button" className="btn btn--primary" onClick={() => void load(false)}>
                  <RefreshCw size={16} strokeWidth={1.75} aria-hidden="true" /> Tentar novamente
                </button>
              )}
            </div>
          </div>
        ) : (
          <>
            <section className="inv-summary" aria-label="Resumo do inventário">
              <div className="inv-stat">
                <span className="inv-stat-label">Total</span>
                <span className="inv-stat-value">{formatNumber(summary.total)}</span>
              </div>
              <div className="inv-stat">
                <span className="inv-stat-label">
                  <span className="inv-dot inv-dot--online" aria-hidden="true" /> Online
                </span>
                <span className="inv-stat-value">{formatNumber(summary.online)}</span>
              </div>
              <div className="inv-stat">
                <span className="inv-stat-label">
                  <span className="inv-dot inv-dot--offline" aria-hidden="true" /> Offline
                </span>
                <span className="inv-stat-value">{formatNumber(summary.offline)}</span>
              </div>
              <div className="inv-stat">
                <span className="inv-stat-label">
                  <span className="inv-dot inv-dot--unknown" aria-hidden="true" /> Sem status
                </span>
                <span className="inv-stat-value">{formatNumber(summary.unknown)}</span>
              </div>
              <div className="inv-stat inv-stat--clients">
                <span className="inv-stat-label">Clientes</span>
                <span className="inv-stat-value">{formatNumber(summary.clients)}</span>
              </div>
            </section>

            {error ? (
              <div className="inv-inline-warn" role="status">
                <TriangleAlert size={14} strokeWidth={1.75} aria-hidden="true" />
                <span>Não foi possível atualizar agora. Os dados abaixo são da última leitura.</span>
                <button type="button" className="offline-banner-btn" onClick={refresh} disabled={refreshing}>
                  <RefreshCw size={13} strokeWidth={1.75} className={refreshing ? 'spin' : ''} aria-hidden="true" /> Atualizar
                </button>
              </div>
            ) : null}

            <div className="inv-toolbar">
              <div className={`search-field ${query ? 'has-query' : ''}`}>
                <Search size={16} strokeWidth={1.75} className="search-icon" aria-hidden="true" />
                <input
                  type="search"
                  className="search-input"
                  placeholder="Buscar por nome, host, tag, cliente ou vendor"
                  aria-label="Buscar no inventário"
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

              <div className="filter-chips inv-chips" role="group" aria-label="Filtrar por status">
                {STATUS_FILTERS.map((f) => {
                  const active = filter === f.key;
                  const count = f.key === 'all' ? summary.total : summary[f.key];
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
                      {f.key !== 'all' ? <span className={`inv-dot inv-dot--${f.key}`} aria-hidden="true" /> : null}
                      <span>{f.label}</span>
                      <span className="chip-count">{count}</span>
                    </button>
                  );
                })}
              </div>
            </div>

            {!hasAny ? (
              <div className="state-card glass inv-state" role="status">
                <div className="state-icon" aria-hidden="true">
                  <Server size={20} strokeWidth={1.75} />
                </div>
                <h2 className="state-title">Nenhum dispositivo no inventário</h2>
                <p className="state-desc">
                  Cadastre seus equipamentos no <code className="mono-inline">inventory.toml</code> do PC e rode o agente novamente. Eles aparecem aqui
                  automaticamente, com estado e detalhes.
                </p>
                <div className="state-actions">
                  <button type="button" className="btn btn--ghost" onClick={refresh} disabled={refreshing}>
                    <RefreshCw size={16} strokeWidth={1.75} className={refreshing ? 'spin' : ''} aria-hidden="true" /> Atualizar
                  </button>
                </div>
              </div>
            ) : groups.length === 0 ? (
              <div className="state-card glass inv-state" role="status">
                <div className="state-icon" aria-hidden="true">
                  <SearchX size={20} strokeWidth={1.75} />
                </div>
                <h2 className="state-title">{q ? <>Nada encontrado para “{query.trim()}”</> : 'Nenhum dispositivo com esse status'}</h2>
                <p className="state-desc">
                  {q
                    ? 'Tente outro termo. A busca cobre nome, host, cliente, tags, vendor, papel e descrição.'
                    : filter === 'online'
                      ? 'Nenhum equipamento respondeu na última leitura. Verifique a conectividade do PC com a rede de gerência.'
                      : filter === 'offline'
                        ? 'Nenhum equipamento está marcado como offline na última leitura.'
                        : 'Nenhum equipamento está sem status. Todos já foram observados pelo menos uma vez.'}
                </p>
                <div className="state-actions">
                  <button
                    type="button"
                    className="btn btn--primary"
                    onClick={() => {
                      setQuery('');
                      setFilter('all');
                    }}
                  >
                    {q ? 'Limpar busca e filtros' : 'Ver todos os dispositivos'}
                  </button>
                </div>
              </div>
            ) : (
              <div className="inv-groups" role="list" aria-label={`Inventário — ${shownCount} de ${summary.total} dispositivos`}>
                {groups.map((group) => (
                  <section className="inv-group" key={group.client ?? '__sem_cliente'} aria-label={clientLabel(group.client)}>
                    <h2 className="inv-group-label">
                      <FolderClosed size={13} strokeWidth={1.75} aria-hidden="true" />
                      <span>{clientLabel(group.client)}</span>
                      <span className="inv-group-count">{group.shown}</span>
                    </h2>
                    <div className="inv-list">
                      {group.devices.map((d) => {
                        const st = statusOf(d);
                        const seen = d.lastSeenAt ? lastSeenLabel(d.lastSeenAt, now) : 'sem contato';
                        const tags = d.tags || [];
                        return (
                          <button
                            key={d.id}
                            type="button"
                            role="listitem"
                            className={`inv-row inv-row--${st}`}
                            onClick={() => select(d)}
                            aria-label={`${d.name}, ${STATUS_TEXT[st]}, ${vendorLabel(d.vendor)}, ${d.host}:${d.port}. Ver detalhes.`}
                          >
                            <span className="inv-row-main">
                              <span className="inv-row-top">
                                <span className={`inv-dot inv-dot--${st}`} aria-hidden="true" />
                                <span className="inv-name">{d.name}</span>
                                <span className={`inv-state inv-state--${st}`}>
                                  {STATUS_TEXT[st]}
                                  {st !== 'unknown' && d.lastSeenAt ? <span className="inv-state-sep"> · {seen}</span> : null}
                                </span>
                              </span>
                              <span className="inv-row-sub">
                                <span className="inv-host mono">
                                  {d.host}:{d.port}
                                </span>
                                <span className="sep" aria-hidden="true">·</span>
                                <span>{vendorLabel(d.vendor)}</span>
                                <span className="sep" aria-hidden="true">·</span>
                                <span>{roleLabel(d.role)}</span>
                                {d.transport ? (
                                  <>
                                    <span className="sep" aria-hidden="true">·</span>
                                    <span className="inv-transport">{transportLabel(d.transport)}</span>
                                  </>
                                ) : null}
                              </span>
                              <span className="inv-row-foot">
                                <span className="inv-tags">
                                  {tags.length ? (
                                    <>
                                      {tags.slice(0, 3).map((t) => (
                                        <span className="inv-tag" key={t}>
                                          {t}
                                        </span>
                                      ))}
                                      {tags.length > 3 ? <span className="inv-tag inv-tag--more">+{tags.length - 3}</span> : null}
                                    </>
                                  ) : (
                                    <span className="inv-notag">sem tags</span>
                                  )}
                                </span>
                                <span className="inv-row-seen">{st === 'unknown' && !d.lastSeenAt ? 'nunca observado' : seen}</span>
                              </span>
                            </span>
                            <ChevronRight size={16} strokeWidth={1.75} className="inv-chev" aria-hidden="true" />
                          </button>
                        );
                      })}
                    </div>
                  </section>
                ))}
                <p className="list-footnote">
                  {filterActive
                    ? `Mostrando ${shownCount} de ${formatNumber(summary.total)} dispositivos.`
                    : `Atualizado ${relativeTime(data?.generatedAt || now, now)} · toque em um dispositivo para ver os detalhes.`}
                </p>
              </div>
            )}
            <div className="ext-bottom-space" aria-hidden="true" />
          </>
        )}
      </div>

      {selected ? (
        <InventoryDetail
          device={selected}
          now={now}
          copied={copied}
          onCopyHost={() => void copyHost(selected.host)}
          onClose={closeDetail}
        />
      ) : null}
    </div>
  );
}

/** Sheet de detalhe — usa SOMENTE campos do contrato (allowlist explícita). */
function InventoryDetail({
  device: d,
  now,
  copied,
  onCopyHost,
  onClose,
}: {
  device: InventoryDevice;
  now: number;
  copied: boolean;
  onCopyHost: () => void;
  onClose: () => void;
}) {
  const app = useApp();
  const st = statusOf(d);
  const seen = d.lastSeenAt ? lastSeenLabel(d.lastSeenAt, now) : 'sem contato';
  const tags = d.tags || [];
  const description = (d.description || '').trim();
  const investigate = () => {
    app.haptic('light');
    const summaryParts = [
      `Investigue o equipamento ${d.name} (${clientLabel(d.client)}) em ${d.host}:${d.port}`,
      `vendor=${vendorLabel(d.vendor)}, papel=${roleLabel(d.role)}, status=${STATUS_TEXT[st]}`,
      d.lastDetail ? `último detalhe: "${d.lastDetail}"` : null,
    ].filter(Boolean);
    onClose();
    app.openNewChat({
      title: `Investigar ${d.name}`,
      prompt: `${summaryParts.join(', ')}. Faça um diagnóstico inicial e diga os próximos passos.`,
    });
  };
  return (
    <BottomSheet
      dismissible
      onDismiss={onClose}
      ariaLabel={`Detalhes de ${d.name}`}
      labelledBy="inv-detail-title"
      initialFocus=".inv-close-btn"
      className="sheet--inventory-detail"
      layerClassName="sheet-layer--detail"
    >
      <SheetHeader
        icon={<Server size={18} strokeWidth={1.75} />}
        tone={st === 'online' ? 'green' : st === 'offline' ? 'red' : 'sapphire'}
        eyebrow={clientLabel(d.client)}
        title={d.name}
        id="inv-detail-title"
        description={
          <span className="inv-detail-sub">
            <span className={`inv-dot inv-dot--${st}`} aria-hidden="true" />
            <span className={`inv-state inv-state--${st}`}>{STATUS_TEXT[st]}</span>
            <span className="sep" aria-hidden="true">·</span>
            <span className="mono">{d.host}:{d.port}</span>
          </span>
        }
      />

      <div className="inv-copy-row">
        <span className="inv-copy-value mono">{d.host}</span>
        <button type="button" className="btn btn--ghost btn--sm inv-copy-btn" onClick={onCopyHost} aria-label={`Copiar host ${d.host}`}>
          {copied ? <CheckCircle2 size={14} strokeWidth={1.75} aria-hidden="true" /> : <Copy size={14} strokeWidth={1.75} aria-hidden="true" />}
          <span>{copied ? 'Copiado' : 'Copiar host'}</span>
        </button>
      </div>

      <dl className="detail-list">
        <DetailRow label="Cliente" value={clientLabel(d.client)} />
        <DetailRow label="Host" value={d.host} mono />
        <DetailRow label="Porta" value={String(d.port)} mono />
        <DetailRow label="Usuário" value={d.user || '—'} mono={Boolean(d.user)} />
        <DetailRow label="Vendor" value={vendorLabel(d.vendor)} />
        <DetailRow label="Papel" value={roleLabel(d.role)} />
        <DetailRow label="Transporte" value={transportLabel(d.transport)} />
        <DetailRow label="Jump host" value={d.jumpHost || '—'} mono={Boolean(d.jumpHost)} />
        <DetailRow label="VPN" value={d.vpn || 'Não informada'} />
        <DetailRow label="Hostname detectado" value={d.observedHostname || '—'} mono={Boolean(d.observedHostname)} />
        <DetailRow label="Sistema operacional" value={d.detectedOs || '—'} />
        <DetailRow label="RTT" value={rttLabel(d.lastRttMs)} mono={d.lastRttMs !== null && d.lastRttMs !== undefined} />
        <DetailRow label="Último contato" value={d.lastSeenAt ? `${seen} · ${absoluteDate(d.lastSeenAt)}` : 'Sem contato registrado'} />
        <DetailRow
          label="Credencial configurada"
          value={
            d.credentialConfigured ? (
              <span className="detail-ok">
                <ShieldCheck size={14} strokeWidth={1.75} aria-hidden="true" /> Configurada no cofre do PC
              </span>
            ) : (
              <span className="detail-muted">
                <ShieldX size={14} strokeWidth={1.75} aria-hidden="true" /> Não configurada
              </span>
            )
          }
        />
        <div className="detail-row detail-row--block">
          <dt>Tags</dt>
          <dd>
            {tags.length ? (
              <span className="inv-tags inv-tags--detail">
                {tags.map((t) => (
                  <span className="inv-tag" key={t}>
                    {t}
                  </span>
                ))}
              </span>
            ) : (
              <span className="detail-muted">Sem tags</span>
            )}
          </dd>
        </div>
        <div className="detail-row detail-row--block">
          <dt>Descrição redigida</dt>
          <dd>
            {description ? (
              <p className="detail-description">{description}</p>
            ) : (
              <span className="detail-muted">Sem descrição cadastrada para este dispositivo.</span>
            )}
          </dd>
        </div>
        {d.lastDetail ? (
          <div className="detail-row detail-row--block">
            <dt>Último detalhe da leitura</dt>
            <dd>
              <p className="detail-description detail-description--mono">{d.lastDetail}</p>
            </dd>
          </div>
        ) : null}
      </dl>

      <p className="sheet-foot-note inv-detail-note">
        <ShieldCheck size={13} strokeWidth={1.75} aria-hidden="true" />
        Dados somente leitura. Senhas e referências do cofre nunca saem do PC.
      </p>

      <div className="form-sheet-actions inv-detail-actions">
        <button type="button" className="btn btn--primary inv-investigate-btn" onClick={investigate}>
          <MessageSquare size={15} strokeWidth={1.75} aria-hidden="true" />
          <span>Investigar no chat</span>
        </button>
        <button type="button" className="btn btn--ghost inv-close-btn" onClick={onClose}>
          Fechar
        </button>
      </div>
    </BottomSheet>
  );
}

function DetailRow({ label, value, mono = false }: { label: string; value: React.ReactNode; mono?: boolean }) {
  return (
    <div className="detail-row">
      <dt>{label}</dt>
      <dd className={mono ? 'mono' : undefined}>{value}</dd>
    </div>
  );
}
