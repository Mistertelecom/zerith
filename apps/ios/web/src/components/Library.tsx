import { useCallback, useEffect, useMemo, useState } from 'react';
import { ChevronRight, MessageSquarePlus, RefreshCw, Search, Workflow } from 'lucide-react';
import { useApp } from '../app-context';
import type { RoutineInfo, SkillDetailInfo, SkillInfo } from '../lib/types';
import { friendlyError } from '../lib/errors';
import { BottomSheet } from './Sheet';
import { BrandMark, Wordmark } from './Brand';
import { Markdown } from './Markdown';
import { Memory } from './Memory';

type Section = 'routines' | 'skills' | 'memory';

const SECTIONS: Array<{ key: Section; label: string }> = [
  { key: 'routines', label: 'Rotinas' },
  { key: 'skills', label: 'Skills' },
  { key: 'memory', label: 'Memória' },
];

// Lembra a aba entre uma visita e outra.
let lastSection: Section = 'routines';

export function openLibraryAt(section: Section): void {
  lastSection = section;
}

function originLabel(source: string): string {
  if (source === 'plugin') return 'Plugin';
  if (source.startsWith('bundled:')) return 'Zerith';
  if (source.startsWith('agent')) return 'Criada pelo Zerith';
  if (source.startsWith('github:')) return 'GitHub';
  return 'Sua';
}

/** O que vai para o chat: o agente roda, com as aprovações de sempre. */
export function routinePrompt(routine: RoutineInfo, values: Record<string, string>): string {
  const given = routine.params
    .map((p) => [p.name, (values[p.name] ?? '').trim()])
    .filter(([, v]) => v)
    .map(([k, v]) => `${k}=${v}`);
  return `Rode a rotina "${routine.name}"${given.length ? ` com ${given.join(', ')}` : ''}.`;
}

export function Library() {
  const [section, setSection] = useState<Section>(lastSection);
  const app = useApp();
  const pick = (key: Section) => {
    app.haptic('selection');
    lastSection = key;
    setSection(key);
  };
  const tabs = (
    <div className="lib-tabs" role="tablist" aria-label="Biblioteca">
      {SECTIONS.map((s) => (
        <button
          key={s.key}
          type="button"
          role="tab"
          aria-selected={section === s.key}
          className={`lib-tab ${section === s.key ? 'is-active' : ''}`}
          onClick={() => pick(s.key)}
        >
          {s.label}
        </button>
      ))}
    </div>
  );
  if (section === 'memory') return <Memory top={tabs} />;
  return <Catalog key={section} section={section} tabs={tabs} />;
}

function Catalog({ section, tabs }: { section: 'routines' | 'skills'; tabs: JSX.Element }) {
  const app = useApp();
  const client = app.client;
  const [routines, setRoutines] = useState<RoutineInfo[] | null>(null);
  const [skills, setSkills] = useState<SkillInfo[] | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [loading, setLoading] = useState(true);
  const [query, setQuery] = useState('');
  const [routine, setRoutine] = useState<RoutineInfo | null>(null);
  const [values, setValues] = useState<Record<string, string>>({});
  const [skill, setSkill] = useState<SkillInfo | null>(null);
  const [detail, setDetail] = useState<SkillDetailInfo | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      if (section === 'routines') setRoutines((await client.getRoutines()).routines);
      else setSkills((await client.getSkills()).skills);
      setError(null);
    } catch (e) {
      setError(e);
    } finally {
      setLoading(false);
    }
  }, [client, section]);

  useEffect(() => {
    void load();
  }, [load]);

  useEffect(() => {
    if (!skill) return;
    let cancelled = false;
    setDetail(null);
    client
      .getSkill(skill.name)
      .then((d) => !cancelled && setDetail(d))
      .catch((e) => !cancelled && app.toast(friendlyError(e, 'home'), 'error'));
    return () => {
      cancelled = true;
    };
  }, [skill, client, app]);

  const q = query.trim().toLowerCase();
  const match = (name: string, description: string) => !q || `${name} ${description}`.toLowerCase().includes(q);
  const shownRoutines = useMemo(() => (routines ?? []).filter((r) => match(r.name, r.description)), [routines, q]);
  const shownSkills = useMemo(() => (skills ?? []).filter((s) => match(s.name, s.description)), [skills, q]);
  const total = section === 'routines' ? routines?.length : skills?.length;
  const shown = section === 'routines' ? shownRoutines.length : shownSkills.length;

  return (
    <div className="screen library-screen">
      <div className="scroll ext-scroll">
        <header className="ext-top">
          <span className="brand-button" aria-label="Zerith">
            <BrandMark size={26} />
            <Wordmark />
          </span>
          <button type="button" className="icon-btn icon-btn--glass" onClick={() => void load()} aria-label="Atualizar" disabled={loading}>
            <RefreshCw size={18} strokeWidth={1.75} className={loading ? 'spin' : ''} />
          </button>
        </header>

        <section className="ext-hero">
          <h1 className="ext-title">Biblioteca</h1>
          <p className="ext-lede">
            {section === 'routines'
              ? 'Tarefas que o Zerith já sabe fazer sozinho, sem refazer o caminho.'
              : 'Instruções que o Zerith carrega quando o pedido combina com elas.'}
          </p>
        </section>

        {tabs}

        <div className="search-field">
          <Search size={16} strokeWidth={1.75} className="search-icon" aria-hidden="true" />
          <input
            type="search"
            className="search-input"
            placeholder={section === 'routines' ? 'Buscar rotina' : 'Buscar skill'}
            aria-label={section === 'routines' ? 'Buscar rotina' : 'Buscar skill'}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            autoCapitalize="none"
            autoCorrect="off"
            spellCheck={false}
          />
        </div>

        {error ? (
          <div className="state-card glass ext-state" role="alert">
            <h2 className="state-title">Não foi possível carregar</h2>
            <p className="state-desc">{friendlyError(error, 'home')}</p>
            <div className="state-actions">
              <button type="button" className="btn btn--primary" onClick={() => void load()}>
                Tentar novamente
              </button>
            </div>
          </div>
        ) : loading && total === undefined ? (
          <div className="lib-list" aria-busy="true">
            {[0, 1, 2, 3].map((i) => (
              <div key={i} className="skeleton skeleton--line" style={{ width: '100%', height: 68, borderRadius: 12 }} />
            ))}
          </div>
        ) : shown === 0 ? (
          <div className="state-card glass ext-state" role="status">
            <h2 className="state-title">{q ? 'Nada encontrado' : section === 'routines' ? 'Nenhuma rotina ainda' : 'Nenhuma skill'}</h2>
            <p className="state-desc">
              {q
                ? 'Tente outro termo.'
                : section === 'routines'
                  ? 'Quando um script resolver uma tarefa, peça “salve como rotina” e ela aparece aqui.'
                  : 'As skills instaladas no PC aparecem aqui.'}
            </p>
          </div>
        ) : (
          <div className="lib-list">
            {section === 'routines'
              ? shownRoutines.map((r) => (
                  <button
                    key={r.name}
                    type="button"
                    className="lib-item"
                    onClick={() => {
                      app.haptic('light');
                      setValues({});
                      setRoutine(r);
                    }}
                  >
                    <span className="lib-icon" aria-hidden="true">
                      <Workflow size={17} strokeWidth={1.75} />
                    </span>
                    <span className="lib-text">
                      <span className="lib-name">{r.name}</span>
                      <span className="lib-desc">{r.description}</span>
                    </span>
                    <ChevronRight size={16} className="lib-chevron" aria-hidden="true" />
                  </button>
                ))
              : shownSkills.map((s) => (
                  <button
                    key={s.name}
                    type="button"
                    className={`lib-item ${s.enabled ? '' : 'is-off'}`}
                    onClick={() => {
                      app.haptic('light');
                      setSkill(s);
                    }}
                  >
                    <span className="lib-text">
                      <span className="lib-name">{s.name}</span>
                      <span className="lib-desc">{s.description}</span>
                      <span className="lib-meta">
                        {originLabel(s.source)}
                        {s.enabled ? '' : ' · desligada'}
                      </span>
                    </span>
                    <ChevronRight size={16} className="lib-chevron" aria-hidden="true" />
                  </button>
                ))}
          </div>
        )}
        <div className="home-bottom-space" aria-hidden="true" />
      </div>

      {routine ? (
        <BottomSheet dismissible onDismiss={() => setRoutine(null)} ariaLabel={`Rotina ${routine.name}`} className="sheet--library">
          <h2 className="lib-sheet-title">{routine.name}</h2>
          <p className="lib-sheet-desc">{routine.description}</p>
          <form
            className="lib-form"
            onSubmit={(e) => {
              e.preventDefault();
              setRoutine(null);
              app.openNewChat({ title: routine.name, prompt: routinePrompt(routine, values) });
            }}
          >
            {routine.params.map((p) => (
              <label key={p.name} className="lib-field">
                <span>
                  {p.name}
                  {p.optional ? <em> opcional</em> : null}
                </span>
                <input
                  value={values[p.name] ?? ''}
                  onChange={(e) => setValues((v) => ({ ...v, [p.name]: e.target.value }))}
                  required={!p.optional}
                  autoCapitalize="none"
                  autoCorrect="off"
                  spellCheck={false}
                />
              </label>
            ))}
            <button type="submit" className="btn btn--primary">
              <MessageSquarePlus size={16} strokeWidth={1.75} aria-hidden="true" /> Usar no chat
            </button>
          </form>
          <details className="lib-code">
            <summary>Ver o código</summary>
            <pre>{routine.code}</pre>
          </details>
        </BottomSheet>
      ) : null}

      {skill ? (
        <BottomSheet dismissible onDismiss={() => setSkill(null)} ariaLabel={`Skill ${skill.name}`} className="sheet--library">
          <h2 className="lib-sheet-title">{skill.name}</h2>
          <p className="lib-sheet-desc">{skill.description}</p>
          {detail ? (
            <Markdown text={detail.body} className="lib-body" />
          ) : (
            <div className="skeleton skeleton--line" style={{ width: '100%', height: 140, borderRadius: 12 }} />
          )}
        </BottomSheet>
      ) : null}
    </div>
  );
}
