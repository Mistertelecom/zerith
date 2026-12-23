// Open device sessions and background processes: a button in the top bar and
// a side panel with the live console. They used to be one full row each above
// the conversation, and six devices took a third of the chat.
import { memo, useCallback, useEffect, useRef, useState } from "react";
import { Check, CircleStop, Copy, CornerDownLeft, SquareTerminal, X } from "lucide-react";
import { jobsApi, terminalsApi, type BackgroundJob, type Session, type TerminalSnapshot } from "../lib/api";
import { refreshSessions, useSessions } from "../lib/sessions";
import { tr, useLang, type Lang } from "../lib/i18n";
import { DeviceIcon } from "./DeviceTag";

/** Idle this long, "close idle" takes it. */
const IDLE_SECS = 600;

function span(secs: number): string {
  if (secs < 60) return `${secs} s`;
  if (secs < 3600) return `${Math.floor(secs / 60)} min`;
  return `${Math.floor(secs / 3600)} h`;
}

const termName = (t: TerminalSnapshot) => t.device ?? t.host ?? t.command;

export const SessionsButton = memo(function SessionsButton({ open, onToggle }: { open: boolean; onToggle: () => void }) {
  const lang = useLang();
  const { terms, jobs } = useSessions();
  const total = terms.length + jobs.length;
  if (!total && !open) return null;
  const running = terms.filter((t) => t.busy).length + jobs.length;
  const label =
    total === 1 ? tr(lang, "1 sessão aberta", "1 open session") : tr(lang, `${total} sessões abertas`, `${total} open sessions`);
  return (
    <button
      type="button"
      className={"top-pill sess-btn" + (open ? " on" : "")}
      aria-expanded={open}
      aria-label={label}
      title={running ? `${label} · ${tr(lang, `${running} em execução`, `${running} running`)}` : label}
      onClick={onToggle}
    >
      <SquareTerminal size={14} strokeWidth={2} aria-hidden />
      <span>{total}</span>
      {running ? <span className="dot accent live" aria-hidden /> : null}
    </button>
  );
});

type Item = { kind: "term"; id: string; term: TerminalSnapshot } | { kind: "job"; id: string; job: BackgroundJob };

export const SessionsPanel = memo(function SessionsPanel(props: {
  focus: string | null;
  selected: string | null;
  sessions: Session[];
  onClose: () => void;
}) {
  const lang = useLang();
  const { terms, jobs } = useSessions();
  const [picked, setPicked] = useState<string | null>(props.focus);
  useEffect(() => {
    if (props.focus) setPicked(props.focus);
  }, [props.focus]);

  const items: Item[] = [
    ...terms.map((term): Item => ({ kind: "term", id: term.id, term })),
    ...jobs.map((job): Item => ({ kind: "job", id: job.id, job })),
  ];
  const current = items.find((i) => i.id === picked) ?? null;
  const idle = terms.filter((t) => !t.busy && t.idleSecs >= IDLE_SECS);
  const closeAll = (list: TerminalSnapshot[]) =>
    void Promise.allSettled(list.map((t) => terminalsApi.close(t.id))).then(refreshSessions);

  return (
    <aside className={"sess" + (current ? " has-console" : "")} aria-label={tr(lang, "Sessões abertas", "Open sessions")}>
      <header className="sess-head">
        <h3>{tr(lang, "Sessões", "Sessions")}</h3>
        {idle.length ? (
          <button
            type="button"
            className="sess-idle"
            title={tr(lang, "Fecha as sessões paradas há mais de 10 min", "Closes sessions idle for over 10 min")}
            onClick={() => closeAll(idle)}
          >
            {tr(lang, `Fechar ${idle.length} paradas`, `Close ${idle.length} idle`)}
          </button>
        ) : null}
        <button type="button" className="icon-btn sm" onClick={props.onClose} aria-label={tr(lang, "Fechar painel", "Close panel")}>
          <X size={16} strokeWidth={1.75} />
        </button>
      </header>
      {items.length ? (
        <ul className="sess-list">
          {items.map((i) => {
            const on = i.id === current?.id;
            const live = i.kind === "job" || i.term.busy;
            const other =
              i.kind === "job" && i.job.session && i.job.session !== props.selected
                ? (props.sessions.find((s) => s.id === i.job.session)?.title ?? tr(lang, "subagente", "subagent"))
                : null;
            const sub =
              i.kind === "job"
                ? [i.id, other].filter(Boolean).join(" · ")
                : [i.term.device ? i.term.host : null, i.term.vpn ? `VPN ${i.term.vpn}` : null, i.term.transport === "telnet" ? "telnet" : null]
                    .filter(Boolean)
                    .join(" · ");
            return (
              <li key={i.id} className={"sess-item" + (on ? " on" : "")}>
                <button type="button" className="sess-row" aria-pressed={on} onClick={() => setPicked(on ? null : i.id)}>
                  <span className="sess-mark">
                    {i.kind === "job" ? (
                      <SquareTerminal size={15} strokeWidth={1.75} aria-hidden />
                    ) : (
                      <DeviceIcon vendor={i.term.vendor} name={i.term.device} size={15} />
                    )}
                  </span>
                  <span className="sess-text">
                    <span className="sess-name" title={i.kind === "job" ? i.job.command : i.term.command}>
                      {i.kind === "job" ? i.job.command : termName(i.term)}
                    </span>
                    {sub ? <span className="sess-sub">{sub}</span> : null}
                  </span>
                  <span className={"sess-state" + (live ? " live" : "")}>
                    {live ? <span className="dot accent live" aria-hidden /> : null}
                    {i.kind === "job" ? span(i.job.secs) : live ? tr(lang, "executando", "running") : span(i.term.idleSecs)}
                  </span>
                </button>
                <button
                  type="button"
                  className="icon-btn sm sess-close"
                  aria-label={
                    i.kind === "job"
                      ? tr(lang, `Parar ${i.job.command}`, `Stop ${i.job.command}`)
                      : tr(lang, `Fechar ${termName(i.term)}`, `Close ${termName(i.term)}`)
                  }
                  title={i.kind === "job" ? tr(lang, "Encerrar o processo", "Stop the process") : tr(lang, "Fechar a sessão", "Close the session")}
                  onClick={() =>
                    void (i.kind === "job" ? jobsApi.stop(i.id) : terminalsApi.close(i.id))
                      .catch(() => undefined)
                      .then(refreshSessions)
                  }
                >
                  {i.kind === "job" ? <CircleStop size={14} strokeWidth={2} /> : <X size={14} strokeWidth={2} />}
                </button>
              </li>
            );
          })}
        </ul>
      ) : (
        <p className="sess-empty">
          {tr(
            lang,
            "Nada aberto. Os equipamentos em que o Zerith entrar e os processos que deixar rodando aparecem aqui.",
            "Nothing open. Devices Zerith connects to and processes it leaves running show up here.",
          )}
        </p>
      )}
      {current ? <Console key={current.id} item={current} lang={lang} /> : null}
    </aside>
  );
});

function Console({ item, lang }: { item: Item; lang: Lang }) {
  const [tail, setTail] = useState("");
  const [cmd, setCmd] = useState("");
  const [copied, setCopied] = useState(false);
  const past = useRef<string[]>([]);
  const at = useRef(-1);
  const pre = useRef<HTMLPreElement>(null);
  const follow = useRef(true);
  const { id, kind } = item;

  const pull = useCallback(
    () =>
      void (kind === "job" ? jobsApi.tail(id) : terminalsApi.tail(id, 16384))
        .then((t) => setTail(t ?? ""))
        .catch(() => undefined),
    [id, kind],
  );
  useEffect(() => {
    pull();
    const t = setInterval(pull, 1000);
    return () => clearInterval(t);
  }, [pull]);
  useEffect(() => {
    if (follow.current && pre.current) pre.current.scrollTop = pre.current.scrollHeight;
  }, [tail]);

  const send = (raw: string) =>
    void terminalsApi
      .send(id, raw)
      .then(() => setTimeout(pull, 150))
      .catch(() => undefined);

  return (
    <section className="sess-console" aria-label={tr(lang, "Console ao vivo", "Live console")}>
      <pre
        ref={pre}
        className="sess-tail"
        onScroll={(e) => {
          const el = e.currentTarget;
          follow.current = el.scrollHeight - el.scrollTop - el.clientHeight < 24;
        }}
      >
        {tail || tr(lang, "(sem saída recente)", "(no recent output)")}
      </pre>
      <div className="sess-keys">
        {kind === "term" ? (
          <>
            <button type="button" title={tr(lang, "Interromper o comando", "Interrupt the command")} onClick={() => void terminalsApi.interrupt(id).catch(() => undefined)}>
              Ctrl+C
            </button>
            <button type="button" title={tr(lang, "Ajuda da CLI", "CLI help")} onClick={() => send("?")}>
              ?
            </button>
            <button type="button" title={tr(lang, "Próxima página (--More--)", "Next page (--More--)")} onClick={() => send(" ")}>
              {tr(lang, "Espaço", "Space")}
            </button>
          </>
        ) : null}
        <button
          type="button"
          className="end"
          disabled={!tail}
          onClick={() => {
            void navigator.clipboard?.writeText(tail);
            setCopied(true);
            setTimeout(() => setCopied(false), 1400);
          }}
        >
          {copied ? <Check size={12} strokeWidth={2} /> : <Copy size={12} strokeWidth={2} />}
          {copied ? tr(lang, "Copiado", "Copied") : tr(lang, "Copiar saída", "Copy output")}
        </button>
      </div>
      {kind === "term" ? (
        <form
          className="sess-input"
          onSubmit={(e) => {
            e.preventDefault();
            const line = cmd.trim();
            if (!line) return;
            past.current = [line, ...past.current.filter((x) => x !== line)].slice(0, 40);
            at.current = -1;
            follow.current = true;
            setCmd("");
            send(cmd + "\n");
          }}
        >
          <span aria-hidden>›</span>
          <input
            value={cmd}
            spellCheck={false}
            autoComplete="off"
            onChange={(e) => setCmd(e.target.value)}
            onKeyDown={(e) => {
              if (e.key !== "ArrowUp" && e.key !== "ArrowDown") return;
              e.preventDefault();
              const step = e.key === "ArrowUp" ? 1 : -1;
              at.current = Math.max(-1, Math.min(at.current + step, past.current.length - 1));
              setCmd(past.current[at.current] ?? "");
            }}
            placeholder={tr(lang, "Digitar no equipamento…", "Type on the device…")}
            aria-label={tr(lang, "Enviar comando a esta sessão", "Send a command to this session")}
          />
          <button type="submit" className="icon-btn sm" disabled={!cmd.trim()} aria-label={tr(lang, "Enviar", "Send")}>
            <CornerDownLeft size={14} strokeWidth={2} />
          </button>
        </form>
      ) : null}
    </section>
  );
}
