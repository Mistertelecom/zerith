import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  BarChart3,
  Coins,
  Gauge,
  Loader2,
  RefreshCw,
  TriangleAlert,
  WifiOff,
} from 'lucide-react';
import { useApp } from '../app-context';
import { BrandMark, ProviderDot, Wordmark } from './Brand';
import { friendlyError, GatewayError } from '../lib/errors';
import { formatNumber, providerLabel, relativeTime } from '../lib/format';
import type { AccountQuota, QuotaBucket, QuotasResponse, UsageAccount, UsageModel, UsageResponse, UsageTotals } from '../lib/types';

const WINDOWS: Array<{ hours: number; label: string; short: string }> = [
  { hours: 24, label: '24 h', short: 'últimas 24 horas' },
  { hours: 168, label: '7 dias', short: 'últimos 7 dias' },
  { hours: 720, label: '30 dias', short: 'últimos 30 dias' },
];

const ROLE_LABELS: Record<string, string> = {
  main: 'Principal',
  subagent: 'Subagente',
  title: 'Título',
  summary: 'Resumo',
  compaction: 'Compactação',
  embedding: 'Embedding',
};

function compactTokens(n: number): string {
  const v = Number.isFinite(n) ? n : 0;
  if (v >= 1_000_000_000) return `${(v / 1_000_000_000).toLocaleString('pt-BR', { maximumFractionDigits: 2 })} bi`;
  if (v >= 1_000_000) return `${(v / 1_000_000).toLocaleString('pt-BR', { maximumFractionDigits: 2 })} mi`;
  if (v >= 1_000) return `${(v / 1_000).toLocaleString('pt-BR', { maximumFractionDigits: 1 })} mil`;
  return formatNumber(v);
}
function exact(n: number): string {
  return formatNumber(Number.isFinite(n) ? n : 0);
}
function providerName(p?: string | null): string {
  if (!p) return '—';
  return providerLabel(p) || p;
}
function roleLabel(r?: string | null): string {
  if (!r) return '';
  return ROLE_LABELS[r.toLowerCase()] || r;
}
function pct(value: number, max: number): number {
  if (!max || !Number.isFinite(value) || value <= 0) return 0;
  return Math.max(2, Math.min(100, Math.round((value / max) * 100)));
}
function formatQuotaPct(n: number): string {
  const clamped = Math.min(100, Math.max(0, n));
  if ((clamped > 0 && clamped < 1) || (clamped > 99 && clamped < 100)) return clamped.toFixed(1);
  return String(Math.round(clamped));
}
function formatResetUntil(b: QuotaBucket, now: number): string {
  const ms =
    b.resetsAtEpoch != null && Number.isFinite(b.resetsAtEpoch)
      ? b.resetsAtEpoch * 1000
      : b.resetsAt
        ? Date.parse(b.resetsAt)
        : NaN;
  if (!Number.isFinite(ms)) return '';
  const diff = Math.max(0, ms - now);
  if (diff < 60_000) return 'reseta em breve';
  const totalMin = Math.floor(diff / 60_000);
  const days = Math.floor(totalMin / 1440);
  const hrs = Math.floor((totalMin % 1440) / 60);
  const mins = totalMin % 60;
  if (days > 0) return `reseta em ${days}d ${hrs}h`;
  if (hrs > 0) return `reseta em ${hrs}h ${mins}min`;
  return `reseta em ${mins}min`;
}

/**
 * Uso (v1.2) — consumo agregado pelo PC em 24 h / 7 dias / 30 dias e cotas dos planos.
 * Só totais: nunca prompts, respostas, chaves ou lastError. Acento
 * monocromático; verde apenas para "Economizados".
 */
export function Usage() {
  const app = useApp();
  const client = app.client;
  const [hours, setHours] = useState<number>(24);
  const [data, setData] = useState<UsageResponse | null>(null);
  const [quotas, setQuotas] = useState<QuotasResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const [now, setNow] = useState(() => Date.now());
  const aliveRef = useRef(true);
  const seqRef = useRef(0);
  const loadedRef = useRef(false);

  const load = useCallback(
    async (h: number, silent = false) => {
      if (!aliveRef.current) return;
      const seq = ++seqRef.current;
      if (silent) setRefreshing(true);
      else if (!loadedRef.current) setLoading(true);
      try {
        const [usageRes, quotaRes] = await Promise.allSettled([client.getUsage(h), client.getQuotas()]);
        if (!aliveRef.current || seq !== seqRef.current) return;
        if (quotaRes.status === 'fulfilled') {
          setQuotas(quotaRes.value);
        }
        if (usageRes.status === 'fulfilled') {
          setData(usageRes.value);
          setError(null);
          setNow(Date.now());
        } else {
          setError(usageRes.reason);
        }
      } finally {
        if (aliveRef.current && seq === seqRef.current) {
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
    void load(hours, loadedRef.current);
    const iv = window.setInterval(() => setNow(Date.now()), 30_000);
    return () => {
      aliveRef.current = false;
      window.clearInterval(iv);
    };
  }, [hours, load]);

  const errorCode = error instanceof GatewayError ? error.code : error ? 'network_error' : null;
  const win = WINDOWS.find((w) => w.hours === hours) || WINDOWS[0];
  const totals: UsageTotals = data?.totals || {
    promptTokens: 0,
    completionTokens: 0,
    totalTokens: 0,
    cacheReadTokens: 0,
    cacheWriteTokens: 0,
    savedTokens: 0,
    requests: 0,
  };
  const models = useMemo(() => [...(data?.models || [])].sort((a, b) => b.totalTokens - a.totalTokens), [data]);
  const accounts = useMemo(() => [...(data?.accounts || [])].sort((a, b) => b.totalTokens - a.totalTokens), [data]);
  const quotaAccounts = useMemo(() => quotas?.accounts || [], [quotas]);
  const maxModel = models.reduce((m, x) => Math.max(m, x.totalTokens), 0);
  const maxAccount = accounts.reduce((m, x) => Math.max(m, x.totalTokens), 0);
  const empty = !loading && data !== null && totals.requests === 0 && totals.totalTokens === 0;
  const switching = loading && data !== null;

  const pickWindow = (h: number) => {
    if (h === hours) return;
    app.haptic('selection');
    setHours(h);
  };
  const refresh = () => {
    app.haptic('light');
    void load(hours, true);
  };

  return (
    <div className="screen usage-screen">
      <div className="scroll ext-scroll" id="usage-scroll">
        <header className="ext-top">
          <span className="brand-button" aria-label="Zerith">
            <BrandMark size={26} />
            <Wordmark />
          </span>
          <button type="button" className="icon-btn icon-btn--glass" onClick={refresh} aria-label="Atualizar uso" disabled={refreshing || loading}>
            <RefreshCw size={18} strokeWidth={1.75} className={refreshing || loading ? 'spin' : ''} />
          </button>
        </header>

        <section className="ext-hero" aria-labelledby="usage-heading">
          <h1 id="usage-heading" className="ext-title">
            Uso
          </h1>
          <p className="ext-lede">Consumo do seu agente no PC, agregado por modelo e por conta. Sem prompts, respostas ou chaves — só totais.</p>
        </section>

        <div className="ext-seg usage-seg" role="radiogroup" aria-label="Janela de tempo">
          {WINDOWS.map((w) => {
            const active = w.hours === hours;
            return (
              <button
                key={w.hours}
                type="button"
                role="radio"
                aria-checked={active}
                className={`ext-seg-item ${active ? 'is-active' : ''}`}
                onClick={() => pickWindow(w.hours)}
              >
                {w.label}
              </button>
            );
          })}
        </div>

        {loading && !data ? (
          <div className="usage-skeleton" aria-busy="true" aria-label="Carregando uso">
            <div className="skeleton" style={{ width: '100%', height: 164, borderRadius: 12 }} />
            <div className="skeleton skeleton--line" style={{ width: 110, height: 13, marginTop: 22 }} />
            {[0, 1, 2].map((i) => (
              <div key={i} className="usage-sk-row" aria-hidden="true">
                <div className="skeleton skeleton--line" style={{ width: '46%', height: 13 }} />
                <div className="skeleton skeleton--line" style={{ width: '100%', height: 2, marginTop: 10 }} />
                <div className="skeleton skeleton--line" style={{ width: '64%', height: 10, marginTop: 8 }} />
              </div>
            ))}
          </div>
        ) : error && !data ? (
          <div className="state-card glass ext-state" role="alert">
            <div className={`state-icon ${errorCode === 'agent_offline' ? 'state-icon--amber' : errorCode === 'unauthorized' ? 'state-icon--red' : ''}`} aria-hidden="true">
              {errorCode === 'agent_offline' ? <WifiOff size={20} strokeWidth={1.75} /> : errorCode === 'unauthorized' ? <TriangleAlert size={20} strokeWidth={1.75} /> : <BarChart3 size={20} strokeWidth={1.75} />}
            </div>
            <h2 className="state-title">
              {errorCode === 'agent_offline' ? 'Seu PC está offline' : errorCode === 'unauthorized' ? 'Sua sessão expirou' : 'Não foi possível carregar o uso'}
            </h2>
            <p className="state-desc">
              {errorCode === 'agent_offline'
                ? 'As estatísticas de uso ficam no banco do PC. Ligue o computador e reconecte o agente para consultar.'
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
                <button type="button" className="btn btn--primary" onClick={() => void load(hours, false)}>
                  <RefreshCw size={16} strokeWidth={1.75} aria-hidden="true" /> Tentar novamente
                </button>
              )}
            </div>
          </div>
        ) : empty ? (
          <>
            {quotaAccounts.length > 0 ? <QuotasSection accounts={quotaAccounts} now={now} /> : null}
            <div className="state-card glass ext-state" role="status">
              <div className="state-icon" aria-hidden="true">
                <BarChart3 size={20} strokeWidth={1.75} />
              </div>
              <h2 className="state-title">Sem uso neste período</h2>
              <p className="state-desc">
                Nenhuma requisição foi registrada {win.short}. Escolha uma janela maior ou volte depois de usar o Zerith no PC.
              </p>
              <div className="state-actions">
                {hours !== 720 ? (
                  <button type="button" className="btn btn--primary" onClick={() => pickWindow(720)}>
                    Ver 30 dias
                  </button>
                ) : null}
                <button type="button" className="btn btn--ghost" onClick={refresh} disabled={refreshing}>
                  <RefreshCw size={16} strokeWidth={1.75} className={refreshing ? 'spin' : ''} aria-hidden="true" /> Atualizar
                </button>
              </div>
            </div>
          </>
        ) : (
          <>
            {error ? (
              <div className="inv-inline-warn" role="status">
                <TriangleAlert size={14} strokeWidth={1.75} aria-hidden="true" />
                <span>Não foi possível atualizar agora. Mostrando os últimos números conhecidos.</span>
                <button type="button" className="offline-banner-btn" onClick={refresh} disabled={refreshing}>
                  <RefreshCw size={13} strokeWidth={1.75} className={refreshing ? 'spin' : ''} aria-hidden="true" /> Atualizar
                </button>
              </div>
            ) : null}

            {quotaAccounts.length > 0 ? <QuotasSection accounts={quotaAccounts} now={now} /> : null}

            <section className={`usage-summary ${switching ? 'is-switching' : ''}`} aria-label={`Totais de ${win.short}`} aria-busy={switching}>
              <div className="usage-summary-top">
                <div className="usage-stat usage-stat--lg">
                  <span className="usage-stat-label">Tokens no período</span>
                  <span className="usage-stat-value" title={`${exact(totals.totalTokens)} tokens`}>
                    {compactTokens(totals.totalTokens)}
                  </span>
                  <span className="usage-stat-sub">{exact(totals.totalTokens)} tokens · entrada + saída</span>
                </div>
                <div className="usage-stat usage-stat--lg">
                  <span className="usage-stat-label">Requisições</span>
                  <span className="usage-stat-value">{exact(totals.requests)}</span>
                  <span className="usage-stat-sub">{win.short}</span>
                </div>
              </div>
              <div className="usage-grid">
                <div className="usage-cell">
                  <span className="usage-stat-label">Entrada</span>
                  <span className="usage-cell-value" title={`${exact(totals.promptTokens)} tokens`}>{compactTokens(totals.promptTokens)}</span>
                  <span className="usage-cell-sub">{exact(totals.promptTokens)} tokens</span>
                </div>
                <div className="usage-cell">
                  <span className="usage-stat-label">Saída</span>
                  <span className="usage-cell-value" title={`${exact(totals.completionTokens)} tokens`}>{compactTokens(totals.completionTokens)}</span>
                  <span className="usage-cell-sub">{exact(totals.completionTokens)} tokens</span>
                </div>
                <div className="usage-cell">
                  <span className="usage-stat-label">Cache lido</span>
                  <span className="usage-cell-value" title={`${exact(totals.cacheReadTokens)} tokens`}>{compactTokens(totals.cacheReadTokens)}</span>
                  <span className="usage-cell-sub">{exact(totals.cacheReadTokens)} tokens</span>
                </div>
                <div className="usage-cell">
                  <span className="usage-stat-label">Cache escrito</span>
                  <span className="usage-cell-value" title={`${exact(totals.cacheWriteTokens)} tokens`}>{compactTokens(totals.cacheWriteTokens)}</span>
                  <span className="usage-cell-sub">{exact(totals.cacheWriteTokens)} tokens</span>
                </div>
              </div>
              <div className="usage-saved">
                <span className="usage-saved-icon" aria-hidden="true">
                  <Coins size={16} strokeWidth={1.75} />
                </span>
                <div className="usage-saved-text">
                  <span className="usage-stat-label">Economizados com cache</span>
                  <span className="usage-saved-sub">tokens que não precisaram ser reprocessados</span>
                </div>
                <span className={`usage-saved-value ${totals.savedTokens > 0 ? 'has-saving' : ''}`} title={`${exact(totals.savedTokens)} tokens`}>
                  {compactTokens(totals.savedTokens)}
                </span>
              </div>
              <p className="usage-updated">
                {switching ? (
                  <>
                    <Loader2 size={12} className="spin" aria-hidden="true" /> Atualizando janela…
                  </>
                ) : (
                  <>Atualizado {relativeTime(data?.generatedAt || now, now)} · janela de {win.short}</>
                )}
              </p>
            </section>

            <section className="usage-section" aria-labelledby="usage-models-heading">
              <div className="usage-section-head">
                <h2 id="usage-models-heading" className="usage-section-title">
                  Por modelo
                </h2>
                <span className="usage-section-count">{models.length} {models.length === 1 ? 'modelo' : 'modelos'}</span>
              </div>
              {models.length === 0 ? (
                <p className="usage-empty-line">Nenhum modelo registrou uso nesta janela.</p>
              ) : (
                <ul className="usage-list">
                  {models.map((m) => (
                    <UsageModelRow key={`${m.provider}-${m.model}-${m.roleKind || ''}`} model={m} max={maxModel} account={m.provider} />
                  ))}
                </ul>
              )}
            </section>

            <section className="usage-section" aria-labelledby="usage-accounts-heading">
              <div className="usage-section-head">
                <h2 id="usage-accounts-heading" className="usage-section-title">
                  Por conta
                </h2>
                <span className="usage-section-count">{accounts.length} {accounts.length === 1 ? 'conta' : 'contas'}</span>
              </div>
              {accounts.length === 0 ? (
                <p className="usage-empty-line">Nenhuma conta registrou uso nesta janela.</p>
              ) : (
                <ul className="usage-list">
                  {accounts.map((a) => (
                    <UsageAccountRow key={a.accountId} account={a} max={maxAccount} now={now} active={Boolean(data?.activeAccount && data.activeAccount === a.accountId)} activeModel={data?.activeModel || null} />
                  ))}
                </ul>
              )}
            </section>

            <p className="mem-readonly">
              <BarChart3 size={13} strokeWidth={1.75} aria-hidden="true" />
              Totais agregados pelo PC. O app não recebe prompts, respostas nem chaves — e não altera nada.
            </p>
            <div className="ext-bottom-space" aria-hidden="true" />
          </>
        )}
      </div>
    </div>
  );
}

function QuotasSection({ accounts, now }: { accounts: AccountQuota[]; now: number }) {
  return (
    <section className="usage-section usage-quotas" aria-labelledby="usage-quotas-heading">
      <div className="usage-section-head">
        <h2 id="usage-quotas-heading" className="usage-section-title">
          Cotas dos planos
        </h2>
        <span className="usage-section-count">
          <Gauge size={12} strokeWidth={1.75} aria-hidden="true" /> {accounts.length}{' '}
          {accounts.length === 1 ? 'conta' : 'contas'}
        </span>
      </div>
      <div className="usage-quota-list">
        {accounts.map((acc) => {
          const title = acc.label || acc.id;
          const subtitle = [acc.email, acc.plan, providerName(acc.provider)].filter(Boolean).join(' · ');
          const cooldownActive = acc.cooldownUntil && acc.cooldownUntil > now;
          return (
            <article key={acc.id} className="usage-quota-card">
              <div className="usage-quota-head">
                <div className="usage-quota-title-wrap">
                  <ProviderDot provider={acc.provider} />
                  <strong className="usage-quota-title">{title}</strong>
                  <span className="usage-role mono">{acc.id}</span>
                </div>
                {acc.plan ? <span className="usage-role">{acc.plan}</span> : null}
              </div>
              {subtitle ? <p className="usage-quota-sub">{subtitle}</p> : null}

              {acc.rateLimited || cooldownActive ? (
                <div className="usage-quota-banner" role="status">
                  <TriangleAlert size={13} strokeWidth={1.75} aria-hidden="true" />
                  <span>
                    {acc.rateLimitNotice ||
                      (cooldownActive
                        ? `Em espera temporária até ${new Date(acc.cooldownUntil!).toLocaleTimeString('pt-BR', { hour: '2-digit', minute: '2-digit' })}.`
                        : 'Limite do plano atingido no momento.')}
                  </span>
                </div>
              ) : null}

              {acc.error && !acc.rateLimited ? (
                <p className="usage-quota-err">{acc.error}</p>
              ) : acc.buckets.length > 0 ? (
                <div className="usage-qbar-grid">
                  {acc.buckets.map((b) => {
                    const used = Math.min(100, Math.max(0, b.utilization));
                    const tone = used >= 90 ? 'danger' : used >= 70 ? 'warn' : 'ok';
                    const resetTxt = formatResetUntil(b, now);
                    return (
                      <div key={`${b.group}-${b.label}`} className="usage-qbar">
                        <div className="usage-qbar-head">
                          <span className="usage-qbar-label">{b.label}</span>
                          <span className={`usage-qbar-left is-${tone}`}>{formatQuotaPct(100 - used)}% livre</span>
                        </div>
                        <div
                          className="usage-qbar-track"
                          role="meter"
                          aria-valuemin={0}
                          aria-valuemax={100}
                          aria-valuenow={Math.round(used)}
                          aria-label={b.label}
                        >
                          {used > 0 ? (
                            <span
                              className={`usage-qbar-fill is-${tone}`}
                              style={{ width: `${Math.max(used, 2)}%` }}
                            />
                          ) : null}
                        </div>
                        <div className="usage-qbar-foot">
                          <span>{formatQuotaPct(used)}% usado</span>
                          {resetTxt ? <span>{resetTxt}</span> : null}
                        </div>
                      </div>
                    );
                  })}
                </div>
              ) : acc.auth === 'apikey' && acc.quotaTokens ? (
                <p className="usage-quota-sub mono">
                  Cota local: {compactTokens(acc.quotaTokens)} tokens ({acc.windowHours || 24} h)
                </p>
              ) : !acc.rateLimited ? (
                <p className="usage-quota-sub">Sem limites reportados pelo provedor.</p>
              ) : null}
            </article>
          );
        })}
      </div>
    </section>
  );
}

function UsageModelRow({ model, max, account }: { model: UsageModel; max: number; account?: string | null }) {
  const role = roleLabel(model.roleKind);
  return (
    <li className="usage-row">
      <div className="usage-row-top">
        <span className="usage-row-name">
          <ProviderDot provider={model.provider} modelId={model.model} />
          <span className="usage-row-title">{model.model}</span>
          {role ? <span className="usage-role">{role}</span> : null}
        </span>
        <span className="usage-row-value" title={`${exact(model.totalTokens)} tokens`}>
          {compactTokens(model.totalTokens)}
        </span>
      </div>
      <div className="usage-bar" aria-hidden="true">
        <span style={{ width: `${pct(model.totalTokens, max)}%` }} />
      </div>
      <div className="usage-row-meta">
        <span>{providerName(model.provider)}</span>
        <span className="sep" aria-hidden="true">·</span>
        <span>{exact(model.requests)} {model.requests === 1 ? 'requisição' : 'requisições'}</span>
        <span className="sep" aria-hidden="true">·</span>
        <span title={`${exact(model.promptTokens)} de entrada`}>{compactTokens(model.promptTokens)} entrada</span>
        <span className="sep" aria-hidden="true">·</span>
        <span title={`${exact(model.completionTokens)} de saída`}>{compactTokens(model.completionTokens)} saída</span>
        {model.cacheReadTokens > 0 ? (
          <>
            <span className="sep" aria-hidden="true">·</span>
            <span title={`${exact(model.cacheReadTokens)} tokens lidos do cache`}>{compactTokens(model.cacheReadTokens)} em cache</span>
          </>
        ) : null}
      </div>
    </li>
  );
}

function UsageAccountRow({
  account,
  max,
  now,
  active,
  activeModel,
}: {
  account: UsageAccount;
  max: number;
  now: number;
  active: boolean;
  activeModel: string | null;
}) {
  return (
    <li className="usage-row">
      <div className="usage-row-top">
        <span className="usage-row-name">
          <ProviderDot provider={account.provider} modelId={account.lastModel} />
          <span className="usage-row-title mono">{account.accountId}</span>
          {active ? <span className="usage-role usage-role--active">Conta ativa</span> : null}
        </span>
        <span className="usage-row-value" title={`${exact(account.totalTokens)} tokens`}>
          {compactTokens(account.totalTokens)}
        </span>
      </div>
      <div className="usage-bar" aria-hidden="true">
        <span style={{ width: `${pct(account.totalTokens, max)}%` }} />
      </div>
      <div className="usage-row-meta">
        <span>{providerName(account.provider)}</span>
        <span className="sep" aria-hidden="true">·</span>
        <span>{exact(account.requests)} {account.requests === 1 ? 'requisição' : 'requisições'}</span>
        {account.lastModel ? (
          <>
            <span className="sep" aria-hidden="true">·</span>
            <span title={account.lastModel}>
              último modelo: {active && activeModel ? activeModel : account.lastModel}
            </span>
          </>
        ) : null}
        {account.lastUsedAt ? (
          <>
            <span className="sep" aria-hidden="true">·</span>
            <span>usado {relativeTime(account.lastUsedAt, now)}</span>
          </>
        ) : null}
      </div>
    </li>
  );
}
