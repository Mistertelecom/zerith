import { useCallback, useEffect, useMemo, useState } from "react";
import {
  BookOpen,
  Brain,
  Check,
  CircleAlert,
  CircleCheck,
  FolderGit2,
  Heart,
  Import,
  Lightbulb,
  ListChecks,
  Pencil,
  Plus,
  RefreshCw,
  Scale,
  Search,
  SearchX,
  ShieldCheck,
  Sparkles,
  Trash2,
  User,
  X,
  type LucideIcon,
} from "lucide-react";
import { api, type CuratePlan, type Fact, type FactKind, type MemoryPage, type SemanticStatusRow } from "../lib/api";
import { tr, useLang } from "../lib/i18n";
import { askConfirm } from "./ConfirmDialog";
import { Card, EmptyState, Row, Stat, Switch } from "./ui";

const KINDS: [FactKind, string, LucideIcon, string][] = [
  ["instruction", "Instruções", ListChecks, "Regras que o agente sempre segue."],
  ["preference", "Preferências", Heart, "Como você gosta que ele trabalhe."],
  ["fact", "Fatos", Lightbulb, "Coisas que são verdade sobre você."],
  ["decision", "Decisões", Scale, "Escolhas já tomadas; ele não as reabre."],
  ["project", "Projetos", FolderGit2, "O que você está construindo."],
  ["entity", "Entidades", User, "Pessoas, empresas e lugares citados."],
];

/** `paused`/`onPause` come from the window when it wires them; alone, the tab
 * reads and writes the flag itself (the window rereads it when Ajustes closes). */
export function MemoryTab(props: { paused?: boolean; onPause?: (paused: boolean) => void } = {}) {
  const lang = useLang();
  const [subTab, setSubTab] = useState<"facts" | "pages">("facts");
  const [facts, setFacts] = useState<Fact[] | null>(null);
  const [pages, setPages] = useState<MemoryPage[]>([]);
  const [pageDrafts, setPageDrafts] = useState<Record<number, string>>({});
  const [addingPage, setAddingPage] = useState(false);
  const [newPageScope, setNewPageScope] = useState("user:local");
  const [newPageSlug, setNewPageSlug] = useState("");
  const [newPageTitle, setNewPageTitle] = useState("");
  const [newPageQuery, setNewPageQuery] = useState("");
  const [newPageContent, setNewPageContent] = useState("");
  const [busyPageId, setBusyPageId] = useState<number | null>(null);
  const [hits, setHits] = useState<number[] | null>(null);
  const [query, setQuery] = useState("");
  const [editing, setEditing] = useState<{ id: number; text: string } | null>(null);
  const [adding, setAdding] = useState(false);
  const [newKind, setNewKind] = useState<FactKind>("fact");
  const [newText, setNewText] = useState("");
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [ownPaused, setOwnPaused] = useState(false);
  // "Revisar memória": o plano aparece aqui e só é aplicado com confirmação.
  const [plan, setPlan] = useState<CuratePlan | null>(null);
  const [curating, setCurating] = useState(false);
  const [semantic, setSemantic] = useState<SemanticStatusRow | null>(null);
  const [semanticBusy, setSemanticBusy] = useState(false);

  const load = useCallback(() => {
    setError(null);
    void api.memorySemanticStatus().then(setSemantic).catch(() => {});
    api
      .memoryFacts()
      .then((list) => {
        setFacts(list);
        setError(null);
      })
      .catch((e) => setError(String(e)));
    api
      .memoryPages()
      .then((list) => {
        setPages(list);
        setPageDrafts((prev) => {
          const next: Record<number, string> = {};
          for (const p of list) {
            next[p.id] = prev[p.id] ?? p.content;
          }
          return next;
        });
      })
      .catch(() => undefined);
  }, []);

  useEffect(load, [load]);

  useEffect(() => {
    if (props.paused === undefined) api.memoryPaused().then(setOwnPaused).catch(() => undefined);
  }, [props.paused]);

  const paused = props.paused ?? ownPaused;
  const pause = (v: boolean) => {
    if (props.onPause) return props.onPause(v);
    setOwnPaused(v);
    api.setMemoryPaused(v).catch((e) => setError(String(e)));
  };

  // The store keeps the order the search returned; the groups only decide
  // where each row is drawn.
  const groups = useMemo(() => {
    if (!facts) return [];
    const shown =
      hits === null ? facts : (hits.map((id) => facts.find((f) => f.id === id)).filter(Boolean) as Fact[]);
    return KINDS.map(([kind, label, icon, hint]) => ({
      kind,
      label,
      icon,
      hint,
      rows: shown.filter((f) => f.kind === kind),
    })).filter((g) => g.rows.length);
  }, [facts, hits]);

  const search = async () => {
    const q = query.trim();
    if (!q) {
      setHits(null);
      return;
    }
    try {
      setHits(await api.memorySearch(q));
    } catch (e) {
      setError(String(e));
    }
  };

  const save = async () => {
    if (!editing) return;
    const text = editing.text.trim();
    if (!text) return;
    try {
      await api.memoryUpdate(editing.id, text);
      setFacts((prev) =>
        prev ? prev.map((f) => (f.id === editing.id ? { ...f, text } : f)) : prev,
      );
      setEditing(null);
      setError(null);
    } catch (e) {
      setError(String(e));
    }
  };

  const forget = async (id: number) => {
    try {
      await api.memoryForget(id);
      setFacts((prev) => (prev ? prev.filter((f) => f.id !== id) : prev));
      setHits((prev) => (prev ? prev.filter((h) => h !== id) : prev));
      setError(null);
    } catch (e) {
      setError(String(e));
    }
  };

  const addFact = async () => {
    const clean = newText.trim();
    if (!clean) return;
    try {
      const created = await api.memoryAdd(newKind, clean);
      setFacts((prev) => [created, ...(prev ?? []).filter((f) => f.id !== created.id)]);
      setNewText("");
      setAdding(false);
      setNotice("Fato salvo na memória.");
      setError(null);
    } catch (e) {
      setError(String(e));
    }
  };

  const importHermes = async () => {
    try {
      const count = await api.memoryImportHermes();
      load();
      setNotice(
        count > 0
          ? `${count} fatos importados da memória do Hermes (MEMORY.md / USER.md).`
          : "Nenhum arquivo MEMORY.md / USER.md encontrado em ~/.hermes/memories.",
      );
      setError(null);
    } catch (e) {
      setError(String(e));
    }
  };

  const initSemantic = async () => {
    setSemanticBusy(true);
    try {
      const res = await api.memorySemanticInit();
      setSemantic(res.status);
      setNotice(
        `Índice semântico offline atualizado: ${res.indexed_now} fato(s) indexado(s) (${res.status.indexed_facts}/${res.status.total_active_facts}).`,
      );
      setError(null);
    } catch (e) {
      setError(String(e));
    } finally {
      setSemanticBusy(false);
    }
  };

  const review = async () => {
    setCurating(true);
    try {
      const p = await api.memoryCuratePlan();
      if (!p.merges.length && !p.archives.length) {
        setPlan(null);
        setNotice("Memória em ordem: nada para fundir ou arquivar.");
      } else {
        setPlan(p);
        setNotice(null);
      }
      setError(null);
    } catch (e) {
      setError(String(e));
    } finally {
      setCurating(false);
    }
  };

  const applyPlan = async () => {
    if (!plan) return;
    setCurating(true);
    try {
      const done = await api.memoryCurateApply(plan);
      setPlan(null);
      load();
      setNotice(
        `${done.merged} fusão(ões) e ${done.archived} arquivado(s). Nada foi apagado: arquivados voltam com "zerith memory unarchive <id>".`,
      );
      setError(null);
    } catch (e) {
      setError(String(e));
    } finally {
      setCurating(false);
    }
  };

  const refreshPage = async (p: MemoryPage) => {
    setBusyPageId(p.id);
    try {
      const updated = await api.memoryPageRefresh(p.scope, p.slug, p.title, p.source_query);
      setPages((prev) => prev.map((x) => (x.id === updated.id ? updated : x)));
      setPageDrafts((prev) => ({ ...prev, [updated.id]: updated.content }));
      setNotice(`Página "${updated.title}" atualizada a partir dos fatos.`);
      setError(null);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusyPageId(null);
    }
  };

  const savePage = async (p: MemoryPage) => {
    setBusyPageId(p.id);
    try {
      const text = pageDrafts[p.id] ?? p.content;
      const saved = await api.memoryPageSave(p.scope, p.slug, p.title, p.source_query, text);
      setPages((prev) => prev.map((x) => (x.id === saved.id ? saved : x)));
      setPageDrafts((prev) => ({ ...prev, [saved.id]: saved.content }));
      setNotice(`Página "${saved.title}" salva.`);
      setError(null);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusyPageId(null);
    }
  };

  const createPage = async () => {
    const scope = newPageScope.trim() || "user:local";
    const slug = newPageSlug.trim() || newPageTitle.trim();
    const title = newPageTitle.trim() || slug;
    if (!slug) return;
    try {
      const created = newPageContent.trim()
        ? await api.memoryPageSave(scope, slug, title, newPageQuery.trim(), newPageContent.trim())
        : await api.memoryPageRefresh(scope, slug, title, newPageQuery.trim());
      setPages((prev) => [...prev.filter((x) => x.id !== created.id), created]);
      setPageDrafts((prev) => ({ ...prev, [created.id]: created.content }));
      setAddingPage(false);
      setNewPageSlug("");
      setNewPageTitle("");
      setNewPageQuery("");
      setNewPageContent("");
      setNotice(`Página "${created.title}" criada.`);
      setError(null);
    } catch (e) {
      setError(String(e));
    }
  };

  const generateProfilePage = async () => {
    try {
      const created = await api.memoryPageRefresh("user:local", "perfil", "Perfil do usuário", "");
      setPages((prev) => [created, ...prev.filter((x) => x.id !== created.id)]);
      setPageDrafts((prev) => ({ ...prev, [created.id]: created.content }));
      setNotice("Página de perfil sintetizada a partir dos fatos atuais.");
      setError(null);
    } catch (e) {
      setError(String(e));
    }
  };

  const deletePage = async (p: MemoryPage) => {
    try {
      await api.memoryPageDelete(p.id);
      setPages((prev) => prev.filter((x) => x.id !== p.id));
      setNotice(`Página "${p.title}" removida.`);
      setError(null);
    } catch (e) {
      setError(String(e));
    }
  };
  if (!facts && error)
    return (
      <div className="page pn">
        <div className="toast bad" role="alert">
          <CircleAlert size={16} strokeWidth={1.75} />
          <span>{error}</span>
          <button type="button" className="btn btn-sm" onClick={load}>
            <RefreshCw size={14} strokeWidth={2} /> Tentar de novo
          </button>
        </div>
      </div>
    );
  if (!facts)
    return (
      <div className="pn-loading">
        <span className="spinner" /> Lendo a memória…
      </div>
    );

  const confirmed = facts.filter((f) => f.confidence === "confirmed").length;

  return (
    <div className="page pn">
      {error ? (
        <div className="toast bad" role="alert">
          <CircleAlert size={16} strokeWidth={1.75} />
          <span>{error}</span>
          <button type="button" className="icon-btn" aria-label="Fechar aviso" onClick={() => setError(null)}>
            <X size={14} strokeWidth={2} />
          </button>
        </div>
      ) : null}
      <div className="pn-inline">
        <div className="segmented" role="tablist" aria-label="Visão da memória">
          <button
            type="button"
            role="tab"
            aria-selected={subTab === "facts"}
            className={"seg" + (subTab === "facts" ? " on" : "")}
            onClick={() => setSubTab("facts")}
          >
            <Brain size={13} strokeWidth={2} />
            <span>Fatos</span>
            <span className="pn-count">{facts.length}</span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={subTab === "pages"}
            className={"seg" + (subTab === "pages" ? " on" : "")}
            onClick={() => setSubTab("pages")}
          >
            <BookOpen size={13} strokeWidth={2} />
            <span>{tr(lang, "Páginas vivas", "Living pages")}</span>
            <span className="pn-count">{pages.length}</span>
          </button>
        </div>
      </div>

      {subTab === "pages" ? (
        <>
          <div className="pn-toolbar">
            <span className="pn-hint">
              {tr(
                lang,
                "Modelos mentais sintetizados por escopo: injetados em O(1) no início da conversa sem custo de busca.",
                "Scope-synthesized mental models: injected in O(1) at conversation start with zero search cost.",
              )}
            </span>
            <span className="pn-spacer" />
            <button type="button" className="btn btn-sm" onClick={() => void generateProfilePage()}>
              <Sparkles size={14} strokeWidth={2} /> {tr(lang, "Sintetizar perfil", "Synthesize profile")}
            </button>
            <button
              type="button"
              className={"btn btn-sm " + (addingPage ? "btn-ghost" : "btn-primary")}
              onClick={() => setAddingPage((v) => !v)}
            >
              {addingPage ? <X size={14} strokeWidth={2} /> : <Plus size={14} strokeWidth={2} />}
              {addingPage ? tr(lang, "Cancelar", "Cancel") : tr(lang, "Nova página", "New page")}
            </button>
          </div>

          {notice ? (
            <div className="toast" role="status">
              <CircleCheck size={16} strokeWidth={1.75} />
              <span>{notice}</span>
            </div>
          ) : null}

          {addingPage ? (
            <Card
              title={tr(lang, "Nova página viva", "New living page")}
              icon={BookOpen}
              description={tr(
                lang,
                "Deixe o conteúdo em branco para gerar automaticamente a partir dos fatos do escopo.",
                "Leave content empty to synthesize automatically from facts in this scope.",
              )}
            >
              <div className="pn" style={{ gap: 10 }}>
                <div className="pn-inline wrap">
                  <input
                    className="input"
                    style={{ width: 160 }}
                    placeholder={tr(lang, "Escopo (user:local)", "Scope (user:local)")}
                    value={newPageScope}
                    onChange={(e) => setNewPageScope(e.target.value)}
                  />
                  <input
                    className="input"
                    style={{ width: 150 }}
                    placeholder={tr(lang, "Slug (ex: perfil)", "Slug (e.g. profile)")}
                    value={newPageSlug}
                    onChange={(e) => setNewPageSlug(e.target.value)}
                  />
                  <input
                    className="input"
                    style={{ flex: 1, minWidth: 180 }}
                    placeholder={tr(lang, "Título (ex: Arquitetura & Convenções)", "Title (e.g. Architecture & Conventions)")}
                    value={newPageTitle}
                    onChange={(e) => setNewPageTitle(e.target.value)}
                  />
                </div>
                <input
                  className="input"
                  placeholder={tr(lang, "Filtro opcional (source_query, ex: MikroTik BGP OLT)", "Optional filter (source_query, e.g. MikroTik BGP OLT)")}
                  value={newPageQuery}
                  onChange={(e) => setNewPageQuery(e.target.value)}
                />
                <textarea
                  className="input"
                  rows={4}
                  placeholder={tr(
                    lang,
                    "Conteúdo em Markdown (opcional: deixe vazio para sintetizar automaticamente)",
                    "Markdown content (optional: leave empty to synthesize automatically)",
                  )}
                  value={newPageContent}
                  onChange={(e) => setNewPageContent(e.target.value)}
                />
                <div className="pn-inline pn-end">
                  <button type="button" className="btn btn-primary btn-sm" onClick={() => void createPage()}>
                    <Check size={14} strokeWidth={2} /> {tr(lang, "Criar página", "Create page")}
                  </button>
                </div>
              </div>
            </Card>
          ) : null}

          {pages.length === 0 ? (
            <div className="card">
              <EmptyState
                icon={BookOpen}
                title={tr(lang, "Nenhuma página viva ainda", "No living pages yet")}
                text={tr(
                  lang,
                  'Clique em "Sintetizar perfil" ou crie uma página por projeto/tópico.',
                  'Click "Synthesize profile" or create a page per project/topic.',
                )}
              />
            </div>
          ) : (
            pages.map((p) => {
              const draft = pageDrafts[p.id] ?? p.content;
              const modified = draft !== p.content;
              const busy = busyPageId === p.id;
              return (
                <Card
                  key={p.id}
                  title={p.title}
                  icon={BookOpen}
                  description={`${p.scope} / ${p.slug}${p.source_query ? ` · ${tr(lang, "filtro", "filter")}: "${p.source_query}"` : ""}`}
                  actions={
                    <div className="pn-inline">
                      {p.dirty ? <span className="badge warn">{tr(lang, "desatualizada", "stale")}</span> : null}
                      <button
                        type="button"
                        className="btn btn-sm"
                        disabled={busy}
                        onClick={() => void refreshPage(p)}
                        title={tr(lang, "Re-sintetizar esta página a partir dos fatos atuais", "Re-synthesize this page from current facts")}
                      >
                        <RefreshCw size={13} strokeWidth={2} /> {tr(lang, "Atualizar", "Refresh")}
                      </button>
                      {modified ? (
                        <button
                          type="button"
                          className="btn btn-primary btn-sm"
                          disabled={busy}
                          onClick={() => void savePage(p)}
                        >
                          <Check size={13} strokeWidth={2} /> Salvar
                        </button>
                      ) : null}
                      <button
                        type="button"
                        className="icon-btn sm danger"
                        title="Remover página"
                        aria-label="Remover página"
                        onClick={async () => {
                          if (
                            await askConfirm({
                              title: "Remover página",
                              message: `Remover a página viva "${p.title}"? Os fatos originais continuam salvos.`,
                              confirmLabel: "Remover",
                              danger: true,
                            })
                          ) {
                            void deletePage(p);
                          }
                        }}
                      >
                        <Trash2 size={14} strokeWidth={2} />
                      </button>
                    </div>
                  }
                >
                  <textarea
                    className="input mono"
                    style={{ width: "100%", minHeight: 110, resize: "vertical", fontSize: 12.5, lineHeight: 1.55 }}
                    value={draft}
                    onChange={(e) => setPageDrafts((prev) => ({ ...prev, [p.id]: e.target.value }))}
                  />
                </Card>
              );
            })
          )}
        </>
      ) : (
      <>
      <div className="pn-stats">
        <Stat icon={Brain} value={String(facts.length)} label="Fatos guardados" tone="accent" />
        <Stat icon={CircleCheck} value={String(confirmed)} label="Confirmados por você" />
        <Stat icon={Sparkles} value={String(facts.length - confirmed)} label="Inferidos pela IA" />
      </div>

      <Card
        title="Gravação"
        icon={ShieldCheck}
        description="O agente aprende com as conversas e usa o que sabe nas próximas. Tudo fica neste computador."
        actions={
          <span className={"badge" + (paused ? " warn" : " ok")}>
            <span className={"dot" + (paused ? " warn" : " ok")} />
            {paused ? "Pausada" : "Ativa"}
          </span>
        }
      >
        <Row label="Pausar memória" hint="Enquanto ligado, as conversas não leem nem gravam lembranças.">
          <Switch label="Pausar memória" checked={paused} onChange={pause} />
        </Row>
      </Card>

      {semantic ? (
        <Card
          title={tr(lang, "Busca Semântica Offline", "Offline Semantic Search")}
          icon={Sparkles}
          description={
            semantic.enabled
              ? `${semantic.indexed_facts}/${semantic.total_active_facts} fatos vetorizados${semantic.vec_version ? ` · sqlite-vec ${semantic.vec_version}` : ""}${semantic.model ? ` · ${semantic.model}` : ""}`
              : tr(
                  lang,
                  "Compilado sem suporte ONNX (`semantic-fastembed`); apenas FTS5/BM25 ativo.",
                  "Built without ONNX (`semantic-fastembed`); only FTS5/BM25 active.",
                )
          }
          actions={
            <div className="pn-inline">
              <span className={"badge" + (semantic.embedder_cached ? " ok" : " warn")}>
                <span className={"dot" + (semantic.embedder_cached ? " ok" : " warn")} />
                {semantic.embedder_cached
                  ? tr(lang, "Modelo em cache", "Model cached")
                  : tr(lang, "Cache pendente", "Not cached")}
              </span>
              {semantic.enabled ? (
                <button
                  type="button"
                  className="btn btn-sm"
                  disabled={semanticBusy}
                  onClick={() => void initSemantic()}
                >
                  <RefreshCw size={13} strokeWidth={2} className={semanticBusy ? "inv-spin" : ""} />
                  {semanticBusy
                    ? tr(lang, "Indexando…", "Indexing…")
                    : tr(lang, "Inicializar / Reindexar", "Initialize / Reindex")}
                </button>
              ) : null}
            </div>
          }
        >
          <Row
            label={tr(lang, "Cache local de modelos", "Local model cache")}
            hint={semantic.cache_dir}
          >
            <span className="pn-hint">
              {semantic.reranker_cached
                ? tr(lang, "Embedder + Reranker prontos", "Embedder + Reranker ready")
                : semantic.embedder_cached
                  ? tr(lang, "Embedder pronto", "Embedder ready")
                  : tr(lang, "Aguardando inicialização", "Awaiting initialization")}
            </span>
          </Row>
        </Card>
      ) : null}

      <div className="pn-toolbar">
        <label className="pn-affix">
          <span className="pn-affix-icon">
            <Search size={16} strokeWidth={1.75} />
          </span>
          <input
            className="input"
            value={query}
            placeholder="Buscar na memória"
            aria-label="Buscar na memória"
            onChange={(e) => {
              setQuery(e.target.value);
              if (!e.target.value.trim()) setHits(null);
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter") void search();
            }}
          />
          <span className="kbd">Enter</span>
        </label>
        {hits === null ? null : (
          <span className="pn-hint">
            {hits.length} {hits.length === 1 ? "resultado" : "resultados"}
          </span>
        )}
        <span className="pn-spacer" />
        <button type="button" className="btn btn-sm" disabled={curating} onClick={() => void review()}>
          <Sparkles size={14} strokeWidth={2} /> Revisar memória
        </button>
        <button type="button" className="btn btn-sm" onClick={() => void importHermes()}>
          <Import size={14} strokeWidth={2} /> Importar do Hermes
        </button>
        <button
          type="button"
          className={"btn btn-sm " + (adding ? "btn-ghost" : "btn-primary")}
          onClick={() => setAdding((v) => !v)}
        >
          {adding ? <X size={14} strokeWidth={2} /> : <Plus size={14} strokeWidth={2} />}
          {adding ? "Cancelar" : "Novo fato"}
        </button>
      </div>

      {notice ? (
        <div className="toast" role="status">
          <CircleCheck size={16} strokeWidth={1.75} />
          <span>{notice}</span>
        </div>
      ) : null}

      {plan ? (
        <Card
          title="Revisão da memória"
          icon={Sparkles}
          description="Plano proposto. Nada muda até você aplicar; fundir e arquivar são reversíveis e nada é apagado."
          actions={
            <>
              <button type="button" className="btn btn-sm btn-ghost" disabled={curating} onClick={() => setPlan(null)}>
                <X size={14} strokeWidth={2} /> Descartar
              </button>
              <button type="button" className="btn btn-sm btn-primary" disabled={curating} onClick={() => void applyPlan()}>
                <Check size={14} strokeWidth={2} /> Aplicar
              </button>
            </>
          }
        >
          {plan.merges.map((m) => (
            <Row
              key={`m-${m.keep}`}
              label={`Fundir #${[m.keep, ...m.drop.map((d) => d[0])].join(" + #")}`}
              hint={m.drop.map((d) => `#${d[0]} sai: ${d[1]}`).join(" · ")}
            >
              <span className="pn-hint">{m.text}</span>
            </Row>
          ))}
          {plan.archives.map((a) => (
            <Row key={`a-${a.id}`} label={`Arquivar #${a.id}`} hint={`sem uso há ${a.idle_days} dias`}>
              <span className="pn-hint">{a.text}</span>
            </Row>
          ))}
        </Card>
      ) : null}

      {adding ? (
        <Card title="Novo fato" icon={Brain} description="Adicione uma instrução, preferência, cliente/entidade ou fato durável.">
          <div className="pn-item on" style={{ gap: 8 }}>
            <select
              className="select"
              style={{ width: 150 }}
              value={newKind}
              onChange={(e) => setNewKind(e.target.value as FactKind)}
            >
              {KINDS.map(([k, lbl]) => (
                <option key={k} value={k}>
                  {lbl}
                </option>
              ))}
            </select>
            <input
              className="input"
              style={{ flex: 1 }}
              autoFocus
              placeholder="Ex.: O usuário se chama João e gerencia a Mistertelecom"
              value={newText}
              onChange={(e) => setNewText(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") void addFact();
                if (e.key === "Escape") {
                  // only this input, not the whole Settings (window keydown)
                  e.stopPropagation();
                  e.nativeEvent.stopImmediatePropagation();
                  setAdding(false);
                }
              }}
            />
            <button type="button" className="btn btn-primary btn-sm" onClick={() => void addFact()}>
              <Check size={14} strokeWidth={2} /> Salvar
            </button>
          </div>
        </Card>
      ) : null}

      {groups.length === 0 ? (
        <div className="card">
          {hits === null ? (
            <EmptyState
              icon={Brain}
              title="Memória vazia"
              text='Diga "lembre que …" numa conversa para guardar um fato.'
            />
          ) : (
            <EmptyState icon={SearchX} title="Nada encontrado" text="Nenhum fato corresponde à busca." />
          )}
        </div>
      ) : null}

      {groups.map((g) => (
        <Card
          key={g.kind}
          title={g.label}
          icon={g.icon}
          description={g.hint}
          actions={<span className="badge mono">{g.rows.length}</span>}
        >
          <div className="pn-list">
            {g.rows.map((f) =>
              editing?.id === f.id ? (
                <div key={f.id} className="pn-item on">
                  <input
                    className="input"
                    value={editing.text}
                    autoFocus
                    aria-label="Texto do fato"
                    onChange={(e) => setEditing({ id: f.id, text: e.target.value })}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") void save();
                      if (e.key === "Escape") {
                        e.stopPropagation();
                        e.nativeEvent.stopImmediatePropagation();
                        setEditing(null);
                      }
                    }}
                  />
                  <button type="button" className="btn btn-primary btn-sm" onClick={() => void save()}>
                    <Check size={14} strokeWidth={2} /> Salvar
                  </button>
                  <button type="button" className="btn btn-ghost btn-sm" onClick={() => setEditing(null)}>
                    <X size={14} strokeWidth={2} /> Cancelar
                  </button>
                </div>
              ) : (
                <div key={f.id} className="pn-item">
                  <span className="pn-body pn-text">{f.text}</span>
                  <span className="pn-meta">
                    {f.confidence === "confirmed" ? (
                      <span className="badge" title="Você confirmou este fato">
                        <CircleCheck size={12} strokeWidth={2} /> Confirmado
                      </span>
                    ) : (
                      <span className="badge" title="A IA deduziu da conversa">
                        <Sparkles size={12} strokeWidth={2} /> Inferido
                      </span>
                    )}
                  </span>
                  <span className="pn-actions">
                    <button
                      type="button"
                      className="icon-btn sm"
                      title="Editar"
                      aria-label="Editar fato"
                      onClick={() => setEditing({ id: f.id, text: f.text })}
                    >
                      <Pencil size={14} strokeWidth={2} />
                    </button>
                    <button
                      type="button"
                      className="icon-btn sm danger"
                      title="Apagar"
                      aria-label="Apagar fato"
                      onClick={async () => {
                        if (
                          await askConfirm({
                            title: "Apagar fato",
                            message: `Apagar este fato da memória?\n\n"${f.text}"`,
                            confirmLabel: "Apagar",
                            danger: true,
                          })
                        )
                          void forget(f.id);
                      }}
                    >
                      <Trash2 size={14} strokeWidth={2} />
                    </button>
                  </span>
                </div>
              ),
            )}
          </div>
        </Card>
      ))}
      </>
      )}
    </div>
  );
}
