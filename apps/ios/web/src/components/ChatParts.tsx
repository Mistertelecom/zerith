import { FileLangBadge } from './FileLangIcon';
import { useEffect, useRef, useState, type ReactNode } from 'react';
import {
  Bot,
  Brain,
  CheckCircle2,
  ChevronDown,
  Circle,
  Copy,
  Database,
  FileText,
  Globe,
  Info,
  ListChecks,
  Loader2,
  MinusCircle,
  Network,
  Pencil,
  Search,
  ShieldCheck,
  ShieldX,
  Sparkles,
  Terminal,
  TriangleAlert,
  Wrench,
  XCircle,
  Zap,
} from 'lucide-react';
import type { ChatPart } from '../lib/chatModel';
import {
  approvalToolLabel,
  prettyArgs,
  savedSummary,
  subagentStateLabel,
  summarizeToolArgs,
  taskVisualState,
  tasksProgress,
  toolVisual,
  type TaskVisualState,
} from '../lib/chatModel';
import { formatNumber, truncate } from '../lib/format';
import { copyText } from '../lib/clipboard';
import { isNative, nativeOpenTerminal } from '../lib/bridge';
import type { ApprovalDecision, TaskItem } from '../lib/types';

// ── Raciocínio recolhível ───────────────────────────────────────────────────
export function ReasoningBlock({ part }: { part: Extract<ChatPart, { kind: 'reasoning' }> }) {
  const streaming = part.state === 'streaming';
  const [open, setOpen] = useState(streaming);
  const touchedRef = useRef(false);
  useEffect(() => {
    if (!touchedRef.current && part.state !== 'streaming') setOpen(false);
  }, [part.state]);
  return (
    <div className={`reasoning ${open ? 'is-open' : ''} ${streaming ? 'is-streaming' : ''}`}>
      <button
        type="button"
        className="reasoning-head"
        aria-expanded={open}
        onClick={() => {
          touchedRef.current = true;
          setOpen((v) => !v);
        }}
      >
        <span className="reasoning-icon" aria-hidden="true">
          <Brain size={15} />
        </span>
        <span className="reasoning-title">Raciocínio</span>
        <span className="reasoning-state">
          {streaming ? (
            <>
              <span className="live-dot live-dot--sapphire" aria-hidden="true" />
              pensando…
            </>
          ) : (
            'concluído'
          )}
        </span>
        <ChevronDown size={16} className="reasoning-chev" aria-hidden="true" />
      </button>
      {open ? (
        <div className="reasoning-body">
          <p>
            {part.text}
            {streaming ? <span className="stream-caret" aria-hidden="true" /> : null}
          </p>
        </div>
      ) : null}
    </div>
  );
}

// ── Card de ferramenta ──────────────────────────────────────────────────────
const TOOL_ICONS = {
  terminal: Terminal,
  file: FileText,
  edit: Pencil,
  search: Search,
  globe: Globe,
  list: ListChecks,
  bot: Bot,
  wrench: Wrench,
  db: Database,
  network: Network,
} as const;

/** The file a tool call works on, when its arguments name one. */
function argPath(args: string): string {
  const found = /"(?:path|file_path|file)"\s*:\s*"([^"]+\.[A-Za-z0-9]{1,8})"/.exec(args || '');
  return found ? found[1] : '';
}

export function ToolCard({ part }: { part: Extract<ChatPart, { kind: 'tool' }> }) {
  const visual = toolVisual(part.name);
  const Icon = TOOL_ICONS[visual.icon] || Wrench;
  const running = part.status === 'running';
  const [open, setOpen] = useState(running);
  const touchedRef = useRef(false);
  useEffect(() => {
    if (!touchedRef.current && part.status !== 'running') setOpen(part.status === 'error');
  }, [part.status]);
  const summary = summarizeToolArgs(part.name, part.args);
  const argsPretty = prettyArgs(part.args);
  const filePath = argPath(part.args);
  const liveOutput = (part.progress || '').trim();
  const resultOutput = (part.preview || '').trim();
  const output = running ? liveOutput || resultOutput : resultOutput || liveOutput;
  const statusLabel = running ? 'Executando' : part.status === 'ok' ? 'Concluído' : 'Falhou';
  return (
    <div className={`tool-card tool-card--${part.status} tool-card--${visual.tone} ${open ? 'is-open' : ''}`}>
      <button
        type="button"
        className="tool-head"
        aria-expanded={open}
        aria-label={`${visual.label}: ${summary}. ${statusLabel}. ${open ? 'Recolher detalhes' : 'Ver detalhes'}`}
        onClick={() => {
          touchedRef.current = true;
          setOpen((v) => !v);
        }}
      >
        <span className={`tool-icon tool-icon--${visual.tone}`} aria-hidden="true">
          <Icon size={16} />
        </span>
        <span className="tool-main">
          <span className="tool-name-row">
            <span className="tool-name">{visual.label}</span>
            <span className={`tool-status tool-status--${part.status}`}>
              {running ? <Loader2 size={11} className="spin" aria-hidden="true" /> : part.status === 'ok' ? <CheckCircle2 size={11} aria-hidden="true" /> : <XCircle size={11} aria-hidden="true" />}
              {statusLabel}
            </span>
          </span>
          <span className="tool-summary" title={summary}>
            {filePath ? <FileLangBadge path={filePath} /> : null}
            {summary}
          </span>
        </span>
        <ChevronDown size={16} className="tool-chev" aria-hidden="true" />
      </button>
      {open ? (
        <div className="tool-body">
          {argsPretty ? (
            <div className="tool-section">
              <span className="tool-section-label">Argumentos</span>
              <pre className="tool-pre tool-pre--args" tabIndex={0}>
                {argsPretty}
              </pre>
            </div>
          ) : null}
          {output ? (
            <div className="tool-section">
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8, marginBottom: 4 }}>
                <span className="tool-section-label" style={{ marginBottom: 0 }}>
                  {running ? 'Saída ao vivo' : part.status === 'error' ? 'Erro' : 'Saída'}
                  {running ? <span className="stream-caret" aria-hidden="true" /> : null}
                </span>
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                  <button
                    type="button"
                    onClick={() => void copyText(output)}
                    style={{
                      display: 'inline-flex',
                      alignItems: 'center',
                      gap: 4,
                      fontSize: 11,
                      fontWeight: 600,
                      padding: '2px 7px',
                      borderRadius: 6,
                      background: 'rgba(255,255,255,0.06)',
                      color: 'var(--label-secondary)',
                      border: '1px solid var(--line)',
                    }}
                    aria-label="Copiar saída"
                  >
                    <Copy size={10} aria-hidden="true" /> Copiar
                  </button>
                  {isNative() ? (
                    <button
                      type="button"
                      onClick={() => nativeOpenTerminal(`${visual.label} · ${summary}`, output)}
                      style={{
                        display: 'inline-flex',
                        alignItems: 'center',
                        gap: 4,
                        fontSize: 11,
                        fontWeight: 600,
                        padding: '2px 7px',
                        borderRadius: 6,
                        background: 'rgba(255,255,255,0.08)',
                        color: 'var(--label-primary)',
                        border: '1px solid var(--line)',
                      }}
                      aria-label="Ver saída no Terminal ANSI"
                    >
                      <Terminal size={10} aria-hidden="true" /> Terminal
                    </button>
                  ) : null}
                </span>
              </div>
              <pre className={`tool-pre tool-pre--out ${part.status === 'error' ? 'is-error' : ''}`} tabIndex={0}>
                {output}
              </pre>
            </div>
          ) : running ? (
            <div className="tool-waiting">
              <Loader2 size={14} className="spin" aria-hidden="true" /> Aguardando saída…
            </div>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

// ── Tarefas ─────────────────────────────────────────────────────────────────
function TaskIcon({ state }: { state: TaskVisualState }) {
  switch (state) {
    case 'done':
      return <CheckCircle2 size={17} className="task-icon task-icon--done" aria-hidden="true" />;
    case 'active':
      return <Loader2 size={17} className="task-icon task-icon--active spin" aria-hidden="true" />;
    case 'cancelled':
      return <MinusCircle size={17} className="task-icon task-icon--cancelled" aria-hidden="true" />;
    case 'failed':
      return <XCircle size={17} className="task-icon task-icon--failed" aria-hidden="true" />;
    default:
      return <Circle size={17} className="task-icon task-icon--pending" aria-hidden="true" />;
  }
}

const TASK_STATE_LABEL: Record<TaskVisualState, string> = {
  done: 'concluída',
  active: 'em andamento',
  pending: 'pendente',
  cancelled: 'cancelada',
  failed: 'falhou',
};

export function TasksCard({ part }: { part: Extract<ChatPart, { kind: 'tasks' }> }) {
  const items: TaskItem[] = part.items || [];
  if (!items.length) return null;
  const { done, total } = tasksProgress(items);
  const pct = total ? Math.round((done / total) * 100) : 0;
  return (
    <section className="tasks-card" aria-label={`Tarefas: ${done} de ${total} concluídas`}>
      <header className="tasks-head">
        <span className="tasks-head-icon" aria-hidden="true">
          <ListChecks size={15} />
        </span>
        <span className="tasks-title">Tarefas</span>
        <span className="tasks-count">
          {done} de {total}
        </span>
      </header>
      <div className="tasks-progress" role="progressbar" aria-valuemin={0} aria-valuemax={total} aria-valuenow={done} aria-label="Progresso das tarefas">
        <span style={{ width: `${pct}%` }} />
      </div>
      <ul className="tasks-list">
        {items.map((item) => {
          const state = taskVisualState(item.status);
          return (
            <li key={item.id} className={`task-item task-item--${state}`}>
              <TaskIcon state={state} />
              <span className="task-subject">{item.subject}</span>
              <span className="task-status-text">{TASK_STATE_LABEL[state]}</span>
            </li>
          );
        })}
      </ul>
    </section>
  );
}

// ── Subagente ───────────────────────────────────────────────────────────────
export function SubagentCard({ part }: { part: Extract<ChatPart, { kind: 'subagent' }> }) {
  const st = subagentStateLabel(part.state);
  const running = st.tone === 'sapphire';
  return (
    <div className={`subagent-card subagent-card--${st.tone}`}>
      <span className="subagent-icon" aria-hidden="true">
        <Bot size={16} />
      </span>
      <div className="subagent-main">
        <div className="subagent-top">
          <span className="subagent-name">{part.name}</span>
          <span className={`subagent-state subagent-state--${st.tone}`}>
            {running ? <Loader2 size={11} className="spin" aria-hidden="true" /> : st.tone === 'green' ? <CheckCircle2 size={11} aria-hidden="true" /> : null}
            {st.label}
          </span>
        </div>
        {part.summary ? <p className="subagent-summary">{part.summary}</p> : null}
        <div className="subagent-meta">
          <span>Subagente</span>
          {part.model ? (
            <>
              <span className="sep" aria-hidden="true">·</span>
              <span>{part.model}</span>
            </>
          ) : null}
        </div>
      </div>
    </div>
  );
}

// ── Aprovação / pergunta resolvidas inline ──────────────────────────────────
const DECISION_LABEL: Record<ApprovalDecision, string> = {
  allow: 'Permitida uma vez',
  allow_session: 'Permitida nesta sessão',
  allow_project: 'Permitida sempre neste projeto',
  deny: 'Negada',
};

export function ApprovalInline({ part }: { part: Extract<ChatPart, { kind: 'approval' }> }) {
  if (part.state === 'pending') return null;
  const denied = part.decision === 'deny';
  const expired = part.state === 'expired';
  return (
    <div className={`decision-chip ${denied ? 'decision-chip--deny' : expired ? 'decision-chip--expired' : 'decision-chip--allow'}`}>
      <span className="decision-chip-icon" aria-hidden="true">
        {denied || expired ? <ShieldX size={15} /> : <ShieldCheck size={15} />}
      </span>
      <span className="decision-chip-text">
        <strong>{expired ? 'Aprovação expirada' : denied ? 'Ação negada' : 'Ação aprovada'}</strong>
        <span>
          {expired ? 'O turno seguiu sem essa decisão.' : part.decision ? DECISION_LABEL[part.decision] : ''} · {approvalToolLabel(part.tool)}:{' '}
          {truncate(part.summary.replace(/\s+/g, ' '), 96)}
        </span>
      </span>
    </div>
  );
}

export function QuestionInline({ part }: { part: Extract<ChatPart, { kind: 'question' }> }) {
  if (part.state === 'pending') return null;
  if (part.state === 'expired') {
    return (
      <div className="decision-chip decision-chip--expired">
        <span className="decision-chip-icon" aria-hidden="true">
          <ShieldX size={15} />
        </span>
        <span className="decision-chip-text">
          <strong>Pergunta expirada</strong>
          <span>O turno seguiu sem a sua resposta.</span>
        </span>
      </div>
    );
  }
  return (
    <div className="decision-chip decision-chip--allow">
      <span className="decision-chip-icon" aria-hidden="true">
        <ShieldCheck size={15} />
      </span>
      <span className="decision-chip-text">
        <strong>Respostas enviadas</strong>
        <span>{(part.answers || []).map((a) => truncate(a, 48)).join(' · ') || '—'}</span>
      </span>
    </div>
  );
}

// ── Avisos e eventos discretos ──────────────────────────────────────────────
export function NoticePart({ part }: { part: Extract<ChatPart, { kind: 'notice' }> }) {
  return (
    <div className="notice-part" role="note">
      <Info size={14} aria-hidden="true" />
      <span>{part.text}</span>
    </div>
  );
}

export function InlineEvent({ icon, children, tone = 'default' }: { icon?: ReactNode; children: ReactNode; tone?: 'default' | 'green' | 'violet' }) {
  return (
    <div className={`inline-event inline-event--${tone}`}>
      {icon ? (
        <span className="inline-event-icon" aria-hidden="true">
          {icon}
        </span>
      ) : null}
      <span>{children}</span>
    </div>
  );
}

export function CompactedPart({ part }: { part: Extract<ChatPart, { kind: 'compacted' }> }) {
  return (
    <InlineEvent icon={<Sparkles size={13} />}>
      Contexto compactado · {formatNumber(part.before)} → {formatNumber(part.after)} tokens
    </InlineEvent>
  );
}

export function SavedPart({ part }: { part: Extract<ChatPart, { kind: 'saved' }> }) {
  return (
    <InlineEvent icon={<Zap size={13} />} tone="green">
      {savedSummary(part.tool, part.beforeBytes, part.afterBytes)}
    </InlineEvent>
  );
}

export function SkillsPart({ part }: { part: Extract<ChatPart, { kind: 'skills' }> }) {
  return (
    <div className="skills-row" aria-label="Habilidades carregadas">
      <span className="skills-label">
        <Sparkles size={12} aria-hidden="true" /> Skills
      </span>
      {part.names.map((n) => (
        <span key={n} className="skill-chip">
          {n}
        </span>
      ))}
    </div>
  );
}

export function SteerBubble({ part }: { part: Extract<ChatPart, { kind: 'steer' }> }) {
  return (
    <div className="msg-row msg-row--user msg-row--steer">
      <div className="msg-user-bubble msg-user-bubble--steer">
        <span className="steer-label">Orientação</span>
        <p className="msg-user-text">{part.text}</p>
      </div>
    </div>
  );
}

export function StreamCaret() {
  return <span className="stream-caret" aria-hidden="true" />;
}

export { TriangleAlert };
