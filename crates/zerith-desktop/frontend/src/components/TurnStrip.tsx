import { Fragment, memo, type ReactNode } from "react";
import { Bot, Gauge } from "lucide-react";
import type { Todo } from "../lib/api";
import { tr, useLang } from "../lib/i18n";
import type { SubagentRun } from "../lib/turn";

const STEP_RING_R = 5.5;
const STEP_RING_C = 2 * Math.PI * STEP_RING_R;

export function StepRing({ completed, total }: { completed: number; total: number }) {
  const ratio = total > 0 ? Math.min(1, Math.max(0, completed / total)) : 0;
  const allDone = total > 0 && completed >= total;
  return (
    <svg width={14} height={14} viewBox="0 0 14 14" className="steps-ring" aria-hidden="true">
      <circle cx={7} cy={7} r={STEP_RING_R} fill="none" stroke="var(--line-strong)" strokeWidth={1.75} />
      <circle
        cx={7}
        cy={7}
        r={STEP_RING_R}
        fill="none"
        stroke={allDone ? "var(--ok-text)" : "var(--accent)"}
        strokeWidth={1.75}
        strokeLinecap="round"
        strokeDasharray={STEP_RING_C}
        strokeDashoffset={STEP_RING_C * (1 - ratio)}
        transform="rotate(-90 7 7)"
        className="steps-ring-progress"
      />
    </svg>
  );
}

/** The turn's state in one line above the composer: steps, context and
 * subagents. They used to be cards in the middle of the conversation; here
 * they stay in sight without pushing the answer down, and a click opens the
 * detail in the right panel. */
export const TurnStrip = memo(function TurnStrip(props: {
  tasks?: Todo[];
  subagents?: SubagentRun[];
  gauge?: { used: number; limit: number; cacheHitPct?: number } | null;
  busy: boolean;
  onCompact: () => void;
  /** Opens the right panel, where steps and subagents are listed in full. */
  onDetails?: () => void;
}) {
  const lang = useLang();
  const tasks = props.tasks ?? [];
  const subs = props.subagents ?? [];
  const gauge = props.gauge && props.gauge.used > 0 ? props.gauge : null;
  if (tasks.length === 0 && subs.length === 0 && !gauge) return null;

  const items: ReactNode[] = [];
  if (tasks.length > 0) {
    const done = tasks.filter((t) => t.status === "completed").length;
    const now = props.busy ? tasks.find((t) => t.status === "in_progress") : undefined;
    items.push(
      <button
        key="steps"
        type="button"
        className={"turn-strip-item" + (done >= tasks.length ? " done" : "")}
        onClick={props.onDetails}
        title={tr(lang, "Ver as etapas no painel da direita", "See the steps in the right panel")}
      >
        <StepRing completed={done} total={tasks.length} />
        <span className="turn-strip-label">
          {tr(lang, "Etapas", "Steps")} {done}/{tasks.length}
        </span>
        {now ? <span className="turn-strip-now">{now.subject}</span> : null}
      </button>,
    );
  }
  if (gauge) {
    const pct = Math.min(100, Math.round((100 * gauge.used) / Math.max(1, gauge.limit)));
    const tone = pct >= 85 ? " danger" : pct >= 70 ? " warn" : "";
    items.push(
      <button
        key="ctx"
        type="button"
        className={"turn-strip-item ctx" + tone}
        disabled={props.busy}
        onClick={props.onCompact}
        title={
          `${gauge.used.toLocaleString("pt-BR")} / ${gauge.limit.toLocaleString("pt-BR")} tokens` +
          (gauge.cacheHitPct ? ` · cache ${gauge.cacheHitPct}%` : "") +
          tr(lang, " — clique para compactar (/compact)", " — click to compact (/compact)")
        }
      >
        <Gauge size={12} strokeWidth={2} aria-hidden />
        <span className="turn-strip-label">
          {tr(lang, "contexto", "context")} {pct}%
        </span>
      </button>,
    );
  }
  if (subs.length > 0) {
    const running = subs.filter((s) => s.state === "running").length;
    const label =
      running === 0
        ? tr(lang, "nenhum subagente rodando", "no subagent running")
        : running === 1
          ? tr(lang, "1 subagente rodando", "1 subagent running")
          : tr(lang, `${running} subagentes rodando`, `${running} subagents running`);
    items.push(
      <button
        key="subs"
        type="button"
        className={"turn-strip-item" + (running > 0 ? " live" : "")}
        onClick={props.onDetails}
        title={tr(lang, "Ver os subagentes no painel da direita", "See the subagents in the right panel")}
      >
        {running > 0 ? <span className="activity-live-dot" aria-hidden /> : <Bot size={12} strokeWidth={2} aria-hidden />}
        <span className="turn-strip-label">{label}</span>
      </button>,
    );
  }
  return (
    <div className="turn-strip" aria-label={tr(lang, "Estado do turno", "Turn state")}>
      {items.map((item, i) => (
        <Fragment key={i}>
          {i > 0 ? (
            <span className="turn-strip-sep" aria-hidden>
              ·
            </span>
          ) : null}
          {item}
        </Fragment>
      ))}
    </div>
  );
});
