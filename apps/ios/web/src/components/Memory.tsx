import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  BookOpenText,
  Brain,
  ChevronDown,
  FileText,
  Loader2,
  PauseCircle,
  RefreshCw,
  Search,
  SearchX,
  ShieldCheck,
  TriangleAlert,
  WifiOff,
  X,
} from 'lucide-react';
import { useApp } from '../app-context';
import { BrandMark, Wordmark } from './Brand';
import { Markdown } from './Markdown';
import { friendlyError, GatewayError } from '../lib/errors';
import { formatNumber, relativeTime } from '../lib/format';
import type { MemoryFact, MemoryPage, MemoryResponse } from '../lib/types';

type MemTab = 'facts' | 'pages';

const KIND_ORDER = ['preference', 'fact', 'decision', 'project', 'instruction', 'entity'] as const;
const KIND_LABELS: Record<string, string> = {
  preference: 'Preferência',
  fact: 'Fato',
  decision: 'Decisão',
  project: 'Projeto',
  instruction: 'Instrução',
  entity: 'Entidade',
};
const KIND_SHORT: Record<string, string> = {
  preference: 'Preferência',
  fact: 'Fato',
  decision: 'Decisão',
  project: 'Projeto',
  instruction: 'Instrução',
  entity: 'Entidade',
};
const SOURCE_LABELS: Record<string, string> = {
  manual: 'Manual',
  conversation: 'Conversa',
  import: 'Importação',
  imported: 'Importação',
  migration: 'Migração',
  system: 'Sistema',
  inferred: 'Inferido',
};
function kindLabel(kind: string): string {
  return KIND_LABELS[kind] || kind;
}
function sourceLabel(src: string): string {
  if (!src) return 'Origem não informada';
  return SOURCE_LABELS[src.toLowerCase()] || src;
}
function normalize(s: string): string {
  return s
    .normalize('NFD')
    .replace(/[\u0300-\u036f]/g, '')
    .toLowerCase();
}
function factWhen(ts: number, now: number): string {
  if (!ts) return '—';
  return relativeTime(ts, now) || '—';
}
function longDate(ts: number): string {
  if (!ts) return '—';
  try {
    return new Date(ts).toLocaleDateString('pt-BR', { day: '2-digit', month: 'short', year: 'numeric' });
  } catch {
    return '—';
  }
}

/**
 * Memória (v1.2) — Fatos e Páginas, somente leitura. Busca local, filtro por
 * tipo, confiança/provas/origem/data, texto longo recolhível e páginas em
 * Markdown renderizado pelo pipeline seguro (marked + DOMPurify).
 */
export function Memory({ top }: { top?: JSX.Element }) {
  const app = useApp();
  const client = app.client;
  const [data, setData] = useState<MemoryResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const [tab, setTab] = useState<MemTab>('facts');
  const [query, setQuery] = useState('');
  const [kind, setKind] = useState<string>('all');
  const [expanded, setExpanded] = useState<Set<number>>(() => new Set());
  const [openPages, setOpenPages] = useState<Set<number>>(() => new Set());
  const [now, setNow] = useState(() => Date.now());
  const aliveRef = useRef(true);
  const loadedRef = useRef(false);

  const load = useCallback(
    async (silent = false) => {
      if (!aliveRef.current) return;
      if (silent) setRefreshing(true);
      else if (!loadedRef.current) setLoading(true);
      try {
        const res = await client.getMemory(200);
        if (!aliveRef.current) return;
        setData((prev) => {
          if (!prev && res.pages.length) {
            // primeira página aberta por padrão para leitura imediata
            setOpenPages(new Set([res.pages[0].id]));
          }
          return res;
        });
        setError(null);
        setNow(Date.now());
      } catch (err) {
        if (!aliveRef.current) return;
        setError(err);
        if (loadedRef.current) app.toast('Não foi possível atualizar a memória.', 'warning');
      } finally {
        if (aliveRef.current) {
          setLoading(false);
          setRefreshing(false);
          loadedRef.current = true;
        }
      }
    },
    [app, client],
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

  useEffect(() => {
    if (tab !== 'facts') setKind('all');
  }, [tab]);

  const errorCode = error instanceof GatewayError ? error.code : error ? 'network_error' : null;
  const facts = data?.facts || [];
  const pages = data?.pages || [];
  const counts = data?.counts || { facts: facts.length, pages: pages.length };
  const q = normalize(query.trim());

  const kindCounts = useMemo(() => {
    const m: Record<string, number> = {};
    for (const f of facts) m[f.kind] = (m[f.kind] || 0) + 1;
    return m;
  }, [facts]);

  const filteredFacts = useMemo(() => {
    return facts.filter((f) => {
      if (kind !== 'all' && f.kind !== kind) return false;
      if (!q) return true;
      return normalize([f.text, f.source, f.kind, KIND_LABELS[f.kind] || '', f.confidence === 'confirmed' ? 'confirmado' : 'inferido'].join(' ')).includes(q);
    });
  }, [facts, kind, q]);

  const filteredPages = useMemo(() => {
    if (!q) return pages;
    return pages.filter((p) => normalize([p.title, p.slug, p.content].join(' ')).includes(q));
  }, [pages, q]);

  const clearSearch = () => setQuery('');
  const toggleFact = (id: number) =>
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  const togglePage = (id: number) =>
    setOpenPages((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  const refresh = () => {
    app.haptic('light');
    void load(true);
  };
  const hasContent = counts.facts > 0 || counts.pages > 0;
  const filtersActive = q.length > 0 || kind !== 'all';

  return (
    <div className="screen memory-screen">
      <div className="scroll ext-scroll" id="memory-scroll">
        <header className="ext-top">
          <span className="brand-button" aria-label="Zerith">
            <BrandMark size={26} />
            <Wordmark />
          </span>
          <button type="button" className="icon-btn icon-btn--glass" onClick={refresh} aria-label="Atualizar memória" disabled={refreshing || loading}>
            <RefreshCw size={18} strokeWidth={1.75} className={refreshing ? 'spin' : ''} />
          </button>
        </header>

        <section className="ext-hero" aria-labelledby="memory-heading">
          <h1 id="memory-heading" className="ext-title">
            Biblioteca
          </h1>
          <p className="ext-lede">O que o Zerith aprendeu sobre você, seus projetos e sua infraestrutura. Somente leitura.</p>
        </section>

        {top}

        {loading && !data ? (
          <div className="mem-skeleton" aria-busy="true" aria-label="Carregando memória">
            <div className="skeleton skeleton--line" style={{ width: '100%', height: 44, borderRadius: 8 }} />
            <div className="skeleton skeleton--line" style={{ width: '100%', height: 44, marginTop: 10, borderRadius: 8 }} />
            {[0, 1, 2, 3].map((i) => (
              <div className="mem-sk-row" key={i} aria-hidden="true">
                <div className="skeleton skeleton--line" style={{ width: 92, height: 11 }} />
                <div className="skeleton skeleton--line" style={{ width: '94%', height: 13, marginTop: 10 }} />
                <div className="skeleton skeleton--line" style={{ width: '72%', height: 13, marginTop: 7 }} />
              </div>
            ))}
          </div>
        ) : error && !data ? (
          <div className="state-card glass ext-state" role="alert">
            <div className={`state-icon ${errorCode === 'agent_offline' ? 'state-icon--amber' : errorCode === 'unauthorized' ? 'state-icon--red' : ''}`} aria-hidden="true">
              {errorCode === 'agent_offline' ? <WifiOff size={20} strokeWidth={1.75} /> : errorCode === 'unauthorized' ? <TriangleAlert size={20} strokeWidth={1.75} /> : <Brain size={20} strokeWidth={1.75} />}
            </div>
            <h2 className="state-title">
              {errorCode === 'agent_offline' ? 'Seu PC está offline' : errorCode === 'unauthorized' ? 'Sua sessão expirou' : 'Não foi possível carregar a memória'}
            </h2>
            <p className="state-desc">
              {errorCode === 'agent_offline'
                ? 'A memória fica no banco do PC. Ligue o computador e reconecte o agente para consultar fatos e páginas.'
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
        ) : !hasContent ? (
          <div className="state-card glass ext-state" role="status">
            <div className="state-icon" aria-hidden="true">
              <Brain size={20} strokeWidth={1.75} />
            </div>
            <h2 className="state-title">A memória ainda está vazia</h2>
            <p className="state-desc">
              O Zerith aprende fatos e páginas conforme conversa com você e executa runbooks. Quando houver algo, aparece aqui — em modo somente leitura.
            </p>
            <div className="state-actions">
              <button type="button" className="btn btn--ghost" onClick={refresh} disabled={refreshing}>
                <RefreshCw size={16} strokeWidth={1.75} className={refreshing ? 'spin' : ''} aria-hidden="true" /> Atualizar
              </button>
            </div>
          </div>
        ) : (
          <>
            {data?.paused ? (
              <div className="mem-paused" role="status">
                <PauseCircle size={16} strokeWidth={1.75} aria-hidden="true" />
                <div>
                  <strong>Memória pausada no PC</strong>
                  <p>Novos fatos não estão sendo aprendidos agora. Você ainda pode consultar tudo o que já foi salvo.</p>
                </div>
              </div>
            ) : null}

            <div className="ext-seg" role="tablist" aria-label="Seções da memória">
              <button
                type="button"
                role="tab"
                id="mem-tab-facts"
                aria-selected={tab === 'facts'}
                aria-controls="mem-panel-facts"
                className={`ext-seg-item ${tab === 'facts' ? 'is-active' : ''}`}
                onClick={() => {
                  app.haptic('selection');
                  setTab('facts');
                }}
              >
                <span>Fatos</span>
                <span className="ext-seg-count">{formatNumber(counts.facts)}</span>
              </button>
              <button
                type="button"
                role="tab"
                id="mem-tab-pages"
                aria-selected={tab === 'pages'}
                aria-controls="mem-panel-pages"
                className={`ext-seg-item ${tab === 'pages' ? 'is-active' : ''}`}
                onClick={() => {
                  app.haptic('selection');
                  setTab('pages');
                }}
              >
                <span>Páginas</span>
                <span className="ext-seg-count">{formatNumber(counts.pages)}</span>
              </button>
            </div>

            <div className="mem-toolbar">
              <div className={`search-field ${query ? 'has-query' : ''}`}>
                <Search size={16} strokeWidth={1.75} className="search-icon" aria-hidden="true" />
                <input
                  type="search"
                  className="search-input"
                  placeholder={tab === 'facts' ? 'Buscar nos fatos, tipos e origens' : 'Buscar nas páginas e no conteúdo'}
                  aria-label="Buscar na memória"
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

              {tab === 'facts' ? (
                <div className="mem-kinds" role="group" aria-label="Filtrar por tipo de memória">
                  <button type="button" className={`mem-kind ${kind === 'all' ? 'is-active' : ''}`} aria-pressed={kind === 'all'} onClick={() => setKind('all')}>
                    Todos <span className="mem-kind-count">{facts.length}</span>
                  </button>
                  {KIND_ORDER.map((k) => (
                    <button
                      key={k}
                      type="button"
                      className={`mem-kind ${kind === k ? 'is-active' : ''}`}
                      aria-pressed={kind === k}
                      onClick={() => {
                        app.haptic('selection');
                        setKind(k);
                      }}
                    >
                      {kindLabel(k)} <span className="mem-kind-count">{kindCounts[k] || 0}</span>
                    </button>
                  ))}
                </div>
              ) : null}
            </div>

            {tab === 'facts' ? (
              <section id="mem-panel-facts" role="tabpanel" aria-labelledby="mem-tab-facts" className="mem-panel">
                {filteredFacts.length === 0 ? (
                  <div className="state-card glass ext-state ext-state--compact" role="status">
                    <div className="state-icon" aria-hidden="true">
                      <SearchX size={20} strokeWidth={1.75} />
                    </div>
                    <h2 className="state-title">{q ? <>Nenhum fato para “{query.trim()}”</> : `Nenhum fato do tipo ${kindLabel(kind).toLowerCase()}`}</h2>
                    <p className="state-desc">A memória guarda preferências, fatos, decisões, projetos, instruções e entidades. Ajuste a busca ou o filtro para ver outros registros.</p>
                    <div className="state-actions">
                      <button
                        type="button"
                        className="btn btn--primary"
                        onClick={() => {
                          setQuery('');
                          setKind('all');
                        }}
                      >
                        Limpar busca e filtros
                      </button>
                    </div>
                  </div>
                ) : (
                  <ul className="mem-facts" aria-label={`${filteredFacts.length} fatos`}>
                    {filteredFacts.map((f) => (
                      <FactRow
                        key={f.id}
                        fact={f}
                        now={now}
                        open={expanded.has(f.id)}
                        onToggle={() => toggleFact(f.id)}
                      />
                    ))}
                  </ul>
                )}
              </section>
            ) : (
              <section id="mem-panel-pages" role="tabpanel" aria-labelledby="mem-tab-pages" className="mem-panel">
                {filteredPages.length === 0 ? (
                  <div className="state-card glass ext-state ext-state--compact" role="status">
                    <div className="state-icon" aria-hidden="true">
                      <SearchX size={20} strokeWidth={1.75} />
                    </div>
                    <h2 className="state-title">
                      {q ? <>Nenhuma página para “{query.trim()}”</> : pages.length === 0 ? 'Nenhuma página de memória ainda' : 'Nada encontrado'}
                    </h2>
                    <p className="state-desc">
                      {pages.length === 0
                        ? 'As páginas são resumos vivos que o Zerith mantém sobre você, seus projetos e sua infraestrutura. Elas aparecem aqui assim que forem criadas no PC.'
                        : 'A busca cobre título, slug e conteúdo em Markdown. Tente um termo mais curto ou limpe a busca.'}
                    </p>
                    <div className="state-actions">
                      {q ? (
                        <button type="button" className="btn btn--primary" onClick={clearSearch}>
                          Limpar busca
                        </button>
                      ) : (
                        <button type="button" className="btn btn--ghost" onClick={refresh} disabled={refreshing}>
                          <RefreshCw size={16} strokeWidth={1.75} className={refreshing ? 'spin' : ''} aria-hidden="true" /> Atualizar
                        </button>
                      )}
                    </div>
                  </div>
                ) : (
                  <div className="mem-pages">
                    {filteredPages.map((p) => {
                      const open = openPages.has(p.id) || Boolean(q);
                      return (
                        <PageCard
                          key={p.id}
                          page={p}
                          now={now}
                          open={open}
                          onToggle={() => togglePage(p.id)}
                          onNotice={(message, tone) => app.toast(message, tone || 'success')}
                          onOpenLink={(url) => void app.openLink(url)}
                        />
                      );
                    })}
                  </div>
                )}
              </section>
            )}

            {filtersActive && (tab === 'facts' ? filteredFacts.length : filteredPages.length) > 0 ? (
              <p className="list-footnote">
                {tab === 'facts'
                  ? `Mostrando ${filteredFacts.length} de ${counts.facts} fatos.`
                  : `Mostrando ${filteredPages.length} de ${counts.pages} páginas.`}
              </p>
            ) : null}

            <p className="mem-readonly">
              <BookOpenText size={13} strokeWidth={1.75} aria-hidden="true" />
              Somente leitura. O iPhone nunca cria, edita ou apaga fatos e páginas — isso é feito no PC.
            </p>
            <div className="ext-bottom-space" aria-hidden="true" />
          </>
        )}
      </div>
    </div>
  );
}

function FactRow({ fact, now, open, onToggle }: { fact: MemoryFact; now: number; open: boolean; onToggle: () => void }) {
  const long = fact.text.length > 170;
  const confirmed = fact.confidence === 'confirmed';
  const superseded = fact.superseded === true;
  return (
    <li className={`mem-fact ${superseded ? 'mem-fact--superseded' : ''}`}>
      <div className="mem-fact-top">
        <span className="mem-badge">{kindLabel(fact.kind)}</span>
        <span className={`mem-conf ${confirmed ? 'mem-conf--confirmed' : 'mem-conf--inferred'}`}>
          <span className="mem-conf-dot" aria-hidden="true" />
          {confirmed ? 'Confirmado' : 'Inferido'}
        </span>
        {superseded ? <span className="mem-superseded">Substituído</span> : null}
        <time className="mem-date" dateTime={new Date(fact.updatedAt).toISOString()} title={longDate(fact.updatedAt)}>
          {factWhen(fact.updatedAt, now)}
        </time>
      </div>
      <p className={`mem-text ${long && !open ? 'is-clamped' : ''}`}>{fact.text}</p>
      {long ? (
        <button type="button" className="mem-toggle" onClick={onToggle} aria-expanded={open}>
          <span>{open ? 'Recolher' : 'Ler tudo'}</span>
          <ChevronDown size={14} strokeWidth={1.75} className={open ? 'is-open' : ''} aria-hidden="true" />
        </button>
      ) : null}
      <div className="mem-fact-meta">
        <span className="mem-proof">
          <ShieldCheck size={12} strokeWidth={1.75} aria-hidden="true" />
          {fact.proofCount} {fact.proofCount === 1 ? 'prova' : 'provas'}
        </span>
        <span className="sep" aria-hidden="true">·</span>
        <span>Origem: {sourceLabel(fact.source)}</span>
        {fact.occurredAt ? (
          <>
            <span className="sep" aria-hidden="true">·</span>
            <span>Ocorreu em {longDate(fact.occurredAt)}</span>
          </>
        ) : null}
      </div>
    </li>
  );
}

function PageCard({
  page,
  now,
  open,
  onToggle,
  onNotice,
  onOpenLink,
}: {
  page: MemoryPage;
  now: number;
  open: boolean;
  onToggle: () => void;
  onNotice: (message: string, tone?: 'success' | 'warning' | 'error' | 'info' | 'default') => void;
  onOpenLink: (url: string) => void;
}) {
  return (
    <article className={`mem-page ${open ? 'is-open' : ''}`}>
      <button type="button" className="mem-page-head" onClick={onToggle} aria-expanded={open} aria-label={`${open ? 'Recolher' : 'Ler'} página ${page.title}`}>
        <span className="mem-page-icon" aria-hidden="true">
          <FileText size={16} strokeWidth={1.75} />
        </span>
        <span className="mem-page-titles">
          <span className="mem-page-title">{page.title}</span>
          <span className="mem-page-meta">
            <span className="mono">{page.slug}</span>
            <span className="sep" aria-hidden="true">·</span>
            <span>atualizada {factWhen(page.updatedAt, now)}</span>
            {page.dirty ? (
              <>
                <span className="sep" aria-hidden="true">·</span>
                <span className="mem-dirty">alterações não salvas</span>
              </>
            ) : null}
          </span>
        </span>
        <ChevronDown size={16} strokeWidth={1.75} className={`mem-page-chev ${open ? 'is-open' : ''}`} aria-hidden="true" />
      </button>
      {open ? (
        <div className="mem-page-body">
          <Markdown text={page.content} onNotice={onNotice} onOpenLink={onOpenLink} />
        </div>
      ) : null}
    </article>
  );
}
