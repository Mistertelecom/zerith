import { useEffect, useRef, useState } from "react";
import { Check, CircleAlert, CornerDownLeft, HelpCircle, PenLine, ShieldAlert, ShieldCheck } from "lucide-react";
import type { Question } from "../lib/api";
import { tr, useLang } from "../lib/i18n";
import { HighlightedCode, toolIcon } from "./Transcript";

export function ApprovalCard(props: {
  tool: string;
  summary: string;
  /** The allow rule "Sempre neste projeto" saves; absent: not offered. */
  always?: string | null;
  onAnswer: (d: "once" | "session" | "project" | "deny") => void | Promise<unknown>;
}) {
  const lang = useLang();
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const Icon = toolIcon(props.tool);
  // Focus "Negar" once, when the card appears (keyed by approval id in App).
  const deny = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    deny.current?.focus();
  }, []);

  const submit = async (d: "once" | "session" | "project" | "deny") => {
    if (busy) return;
    setBusy(true);
    setErr(null);
    try {
      await props.onAnswer(d);
    } catch (e) {
      setErr(String(e));
    } finally {
      setBusy(false);
    }
  };

  const title = tr(lang, "Pedido de permissão", "Permission request");
  const codeLang = /^(net_|terminal_)/i.test(props.tool)
    ? "net"
    : /bash|shell|exec|command|powershell/i.test(props.tool)
      ? "sh"
      : "";

  return (
    <div className="ask" role="alertdialog" aria-label={title}>
      <div className="ask-head">
        <span className="ask-icon warn">
          <ShieldAlert size={16} strokeWidth={1.75} />
        </span>
        <div className="ask-title">
          <strong>{title}</strong>
          <p>
            {tr(
              lang,
              "O assistente quer usar uma ferramenta que precisa da sua aprovação.",
              "The assistant wants to use a tool that needs your approval.",
            )}
          </p>
        </div>
        <span className="badge mono">
          <Icon size={12} strokeWidth={2} />
          {props.tool}
        </span>
      </div>
      {/* O pedido mostra o texto exato (nada de markdown, que esconderia `*` ou
          um link); ganha realce conforme shell ou rede/terminal. */}
      <pre className="ask-body">
        <HighlightedCode lang={codeLang} text={props.summary} />
      </pre>
      {props.always ? (
        <p className="ask-rule">
          {lang === "pt-BR" ? (
            <>
              "Sempre neste projeto" grava a regra <code>{props.always}</code> nas suas permissões deste projeto.
            </>
          ) : (
            <>
              "Always in this project" saves rule <code>{props.always}</code> to your project permissions.
            </>
          )}
        </p>
      ) : null}
      {err ? (
        <div className="toast bad" role="alert">
          <CircleAlert size={15} strokeWidth={1.75} />
          <span>{err}</span>
        </div>
      ) : null}
      <div className="ask-actions">
        <button ref={deny} className="btn btn-ghost" disabled={busy} onClick={() => void submit("deny")}>
          {tr(lang, "Negar", "Deny")}
        </button>
        <span className="spacer" />
        {props.always ? (
          <button
            className="btn"
            disabled={busy}
            title={tr(
              lang,
              `Grava a regra ${props.always} para este projeto`,
              `Saves rule ${props.always} for this project`,
            )}
            onClick={() => void submit("project")}
          >
            {tr(lang, "Sempre neste projeto", "Always in this project")}
          </button>
        ) : null}
        <button className="btn" disabled={busy} onClick={() => void submit("session")}>
          {tr(lang, "Permitir nesta conversa", "Allow in this chat")}
        </button>
        <button className="btn btn-primary" disabled={busy} onClick={() => void submit("once")}>
          <ShieldCheck size={16} strokeWidth={1.75} />
          {tr(lang, "Permitir uma vez", "Allow once")}
        </button>
      </div>
    </div>
  );
}

export function QuestionCard(props: {
  questions: Question[];
  onAnswer: (answers: string[]) => void | Promise<unknown>;
}) {
  const lang = useLang();
  const [picked, setPicked] = useState<Record<number, string[]>>({});
  const [customOn, setCustomOn] = useState<Record<number, boolean>>({});
  const [customText, setCustomText] = useState<Record<number, string>>({});
  const customInputs = useRef<Record<number, HTMLInputElement | null>>({});
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);

  const focusCustom = (qi: number) => {
    requestAnimationFrame(() => customInputs.current[qi]?.focus());
  };

  const activateCustom = (qi: number) => {
    const q = props.questions[qi];
    setCustomOn((prev) => (prev[qi] ? prev : { ...prev, [qi]: true }));
    if (!q.multi_select) {
      setPicked((prev) => ((prev[qi] ?? []).length ? { ...prev, [qi]: [] } : prev));
    }
  };

  const toggleCustom = (qi: number) => {
    const q = props.questions[qi];
    if (q.multi_select) {
      const next = !customOn[qi];
      setCustomOn((prev) => ({ ...prev, [qi]: next }));
      if (next) focusCustom(qi);
      return;
    }
    activateCustom(qi);
    focusCustom(qi);
  };

  const changeCustom = (qi: number, value: string) => {
    setCustomText((prev) => ({ ...prev, [qi]: value }));
    if (value.length > 0) activateCustom(qi);
  };

  const pick = (qi: number, label: string) => {
    const q = props.questions[qi];
    setPicked((prev) => {
      const cur = prev[qi] ?? [];
      if (q.multi_select) {
        return {
          ...prev,
          [qi]: cur.includes(label) ? cur.filter((l) => l !== label) : [...cur, label],
        };
      }
      return { ...prev, [qi]: [label] };
    });
    if (!q.multi_select) {
      setCustomOn((prev) => (prev[qi] ? { ...prev, [qi]: false } : prev));
    }
  };

  const answerFor = (qi: number): string => {
    const q = props.questions[qi];
    const typed = (customText[qi] ?? "").trim();
    const isCustom = !!customOn[qi];
    if (!q.multi_select) {
      return isCustom ? typed : (picked[qi] ?? []).join(", ");
    }
    const base = picked[qi] ?? [];
    return (isCustom && typed ? [...base, typed] : base).join(", ");
  };

  const complete = props.questions.every((_, i) => answerFor(i).length > 0);
  const answeredCount = props.questions.filter((_, i) => answerFor(i).length > 0).length;
  const multi = props.questions.some((q) => q.multi_select);

  const submit = async () => {
    if (!complete || busy) return;
    setBusy(true);
    setErr(null);
    try {
      await props.onAnswer(props.questions.map((_, i) => answerFor(i)));
    } catch (e) {
      setErr(String(e));
    } finally {
      setBusy(false);
    }
  };

  useEffect(() => {
    if (props.questions.length !== 1 || busy) return;
    const q = props.questions[0];
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.metaKey || e.ctrlKey || e.altKey) return;
      const active = document.activeElement;
      if (
        active instanceof HTMLElement &&
        (active.tagName === "INPUT" || active.tagName === "TEXTAREA" || active.isContentEditable)
      ) {
        return;
      }
      if (/^[1-9]$/.test(e.key)) {
        const idx = Number(e.key) - 1;
        if (idx < q.options.length) {
          e.preventDefault();
          pick(0, q.options[idx].label);
        } else if (idx === q.options.length) {
          e.preventDefault();
          toggleCustom(0);
        }
        return;
      }
      if (e.key === "Enter" && complete) {
        e.preventDefault();
        void submit();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  });

  return (
    <div className="ask ask-question" role="group" aria-label={tr(lang, "Pergunta do assistente", "Assistant question")}>
      <div className="ask-q-head">
        <span className="ask-icon">
          <HelpCircle size={15} strokeWidth={1.75} />
        </span>
        <div className="ask-title">
          <strong>{tr(lang, "O assistente precisa de uma resposta", "The assistant needs an answer")}</strong>
          <p>
            {multi
              ? tr(
                  lang,
                  "Marque uma ou mais opções ou escreva outra resposta para ele continuar.",
                  "Select one or more options or type another answer to continue.",
                )
              : tr(
                  lang,
                  "Escolha uma opção ou escreva outra resposta para ele continuar.",
                  "Choose an option or type another answer to continue.",
                )}
          </p>
        </div>
        {props.questions.length > 1 ? (
          <span className={"ask-q-progress" + (complete ? " done" : "")}>
            {answeredCount}/{props.questions.length}
          </span>
        ) : null}
      </div>
      <div className="ask-q-body">
        {props.questions.map((q, qi) => {
          const isCustomOn = !!customOn[qi];
          const hasTypedCustom = (customText[qi] ?? "").trim().length > 0;
          return (
            <div className="question" key={qi}>
              <div className="question-head">
                {q.header ? <span className="badge">{q.header}</span> : null}
                <span className="question-prompt">{q.question}</span>
                {q.multi_select ? (
                  <span className="question-mode">{tr(lang, "Múltipla escolha", "Multi-select")}</span>
                ) : null}
              </div>
              <div className="question-options" role={q.multi_select ? "group" : "radiogroup"}>
                {q.options.map((o, oi) => {
                  const on = (picked[qi] ?? []).includes(o.label);
                  return (
                    <button
                      key={o.label}
                      role={q.multi_select ? "checkbox" : "radio"}
                      aria-checked={on}
                      disabled={busy}
                      className={"option" + (on ? " option-on" : "")}
                      onClick={() => pick(qi, o.label)}
                    >
                      <span className={"option-key" + (q.multi_select ? " multi" : "")}>
                        {on ? <Check size={12} strokeWidth={2.75} /> : oi + 1}
                      </span>
                      <span className="option-text">
                        <strong>{o.label}</strong>
                        {o.description ? <span>{o.description}</span> : null}
                      </span>
                    </button>
                  );
                })}
                <div
                  role={q.multi_select ? "checkbox" : "radio"}
                  aria-checked={isCustomOn}
                  tabIndex={busy ? -1 : 0}
                  className={"option option-custom" + (isCustomOn ? " option-on" : "")}
                  onClick={() => {
                    if (!busy) toggleCustom(qi);
                  }}
                  onKeyDown={(e) => {
                    if (busy) return;
                    if ((e.key === " " || e.key === "Enter") && e.target === e.currentTarget) {
                      e.preventDefault();
                      toggleCustom(qi);
                    }
                  }}
                >
                  <span className={"option-key" + (q.multi_select ? " multi" : "")}>
                    {isCustomOn && hasTypedCustom ? (
                      <Check size={12} strokeWidth={2.75} />
                    ) : isCustomOn ? (
                      <PenLine size={11} strokeWidth={2.25} />
                    ) : (
                      q.options.length + 1
                    )}
                  </span>
                  <span className="option-text option-custom-body">
                    <strong>{tr(lang, "Outra resposta", "Other")}</strong>
                    <input
                      ref={(el) => {
                        customInputs.current[qi] = el;
                      }}
                      type="text"
                      className="option-custom-input"
                      value={customText[qi] ?? ""}
                      disabled={busy}
                      aria-label={tr(lang, "Outra resposta", "Other")}
                      placeholder={tr(
                        lang,
                        "Escreva sua própria opção ou instrução...",
                        "Type your own option or instruction...",
                      )}
                      onClick={(e) => {
                        e.stopPropagation();
                        activateCustom(qi);
                      }}
                      onFocus={() => activateCustom(qi)}
                      onChange={(e) => changeCustom(qi, e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" && !e.shiftKey) {
                          e.preventDefault();
                          if (complete && !busy) void submit();
                        }
                      }}
                    />
                  </span>
                </div>
              </div>
            </div>
          );
        })}
        {err ? (
          <div className="toast bad" role="alert">
            <CircleAlert size={15} strokeWidth={1.75} />
            <span>{err}</span>
          </div>
        ) : null}
      </div>
      <div className="ask-q-foot">
        <span className="ask-q-hint">
          {tr(lang, "Enter para enviar · ou responda direto no chat", "Enter to submit · or reply directly in chat")}
        </span>
        <button
          className="btn btn-primary ask-q-submit"
          disabled={!complete || busy}
          onClick={() => void submit()}
        >
          <span>{tr(lang, "Responder", "Submit")}</span>
          <CornerDownLeft size={13} strokeWidth={2} />
        </button>
      </div>
    </div>
  );
}
