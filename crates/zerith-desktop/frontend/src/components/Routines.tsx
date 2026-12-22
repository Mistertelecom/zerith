/* The scripts kept to be run again: see them, fill their args, run them in the chat. */
import { useCallback, useEffect, useState } from "react";
import { CircleAlert, FolderOpen, MessageSquareShare, Repeat2, Search, Trash2 } from "lucide-react";
import { api, type RoutineView } from "../lib/api";
import { askConfirm } from "./ConfirmDialog";
import { LibraryCard, LibraryDetail, kindIcon } from "./Library";
import { Markdown } from "./Transcript";
import { EmptyState, Field } from "./ui";

/** What goes to the composer: the agent runs it, with its usual approvals. */
const prompt = (r: RoutineView, values: Record<string, string>) => {
  const given = r.params
    .map((p) => [p.name, (values[p.name] ?? "").trim()])
    .filter(([, v]) => v)
    .map(([k, v]) => `${k}=${v}`);
  return `Rode a rotina "${r.name}"${given.length ? " com " + given.join(", ") : ""}.`;
};

// The args have their own place on screen; the sentence that declares them goes.
const summary = (description: string) => description.replace(/[;,.]?\s*args:[^.;]*/, "");

const day = (ms: number) => new Date(ms).toLocaleDateString("pt-BR", { day: "2-digit", month: "2-digit" });

export function RoutinesTab({ onOpenInChat }: { onOpenInChat?: (prompt: string) => void }) {
  const [list, setList] = useState<RoutineView[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [opened, setOpened] = useState<string | null>(null);
  const [find, setFind] = useState("");
  const [values, setValues] = useState<Record<string, string>>({});

  const load = useCallback(() => {
    api
      .routinesList()
      .then((l) => {
        setList(l);
        setError(null);
      })
      .catch((e) => setError(String(e)));
  }, []);
  useEffect(load, [load]);

  const alert = error ? (
    <div className="toast bad" role="alert">
      <CircleAlert size={16} strokeWidth={1.75} />
      <span>{error}</span>
    </div>
  ) : null;

  const detail = list?.find((r) => r.name === opened);
  if (detail) {
    const Icon = kindIcon(detail.name, detail.description, Repeat2);
    const remove = async () => {
      const ok = await askConfirm({
        title: "Excluir rotina",
        message: `Excluir a rotina ${detail.name}? Uma cópia fica ao lado, como ${detail.name}.py.bak.`,
        confirmLabel: "Excluir",
        danger: true,
      });
      if (!ok) return;
      try {
        setList(await api.routineRemove(detail.name));
        setOpened(null);
      } catch (e) {
        setError(String(e));
      }
    };
    return (
      <div className="page pn">
        {alert}
        <LibraryDetail back="Rotinas" onBack={() => setOpened(null)} icon={Icon} title={detail.name} description={summary(detail.description)}>
          {detail.params.length ? (
            <div className="lib-fields">
              {detail.params.map((p) => (
                <Field
                  key={p.name}
                  label={p.optional ? `${p.name} (opcional)` : p.name}
                  value={values[p.name] ?? ""}
                  onChange={(value) => setValues((v) => ({ ...v, [p.name]: value }))}
                />
              ))}
            </div>
          ) : null}
          {onOpenInChat ? (
            <div className="pn-inline wrap">
              <button type="button" className="btn btn-primary" onClick={() => onOpenInChat(prompt(detail, values))}>
                <MessageSquareShare size={16} strokeWidth={1.75} /> Usar no chat
              </button>
              <span className="pn-hint">O pedido vai para o campo de mensagem; nada roda antes de você enviar.</span>
            </div>
          ) : null}
          <p className="lib-path">
            <FolderOpen size={14} strokeWidth={2} />
            <span>{detail.path}</span>
          </p>
          <Markdown text={"``````python\n" + detail.code + "\n``````"} streaming={false} />
          <div className="pn-detail-foot">
            <button type="button" className="btn btn-danger btn-sm" onClick={() => void remove()}>
              <Trash2 size={14} strokeWidth={2} /> Excluir
            </button>
          </div>
        </LibraryDetail>
      </div>
    );
  }

  const needle = find.trim().toLowerCase();
  const shown = (list ?? []).filter((r) => !needle || (r.name + " " + r.description).toLowerCase().includes(needle));

  return (
    <div className="page pn">
      {alert}
      {list === null && !error ? (
        <div className="pn-loading">
          <span className="spinner" /> Lendo as rotinas…
        </div>
      ) : null}
      {list?.length === 0 ? (
        <div className="card">
          <EmptyState
            icon={Repeat2}
            title="Nenhuma rotina ainda"
            text="Quando um script resolver uma tarefa, peça “salve como rotina”. Da próxima vez o Zerith roda direto, sem refazer o passo a passo."
          >
            {onOpenInChat ? (
              <button type="button" className="btn btn-primary btn-sm" onClick={() => onOpenInChat("Crie uma rotina para ")}>
                <MessageSquareShare size={14} strokeWidth={2} /> Criar pelo chat
              </button>
            ) : null}
          </EmptyState>
        </div>
      ) : null}
      {list?.length ? (
        <>
          <div className="pn-toolbar">
            <label className="pn-affix">
              <span className="pn-affix-icon">
                <Search size={16} strokeWidth={1.75} />
              </span>
              <input
                className="input"
                type="search"
                value={find}
                placeholder="Buscar rotina"
                aria-label="Buscar rotina"
                onChange={(e) => setFind(e.target.value)}
              />
            </label>
          </div>
          {shown.length ? (
            <div className="lib-grid">
              {shown.map((r) => (
                <LibraryCard
                  key={r.name}
                  icon={kindIcon(r.name, r.description, Repeat2)}
                  title={r.name}
                  description={summary(r.description)}
                  onOpen={() => {
                    setValues({});
                    setOpened(r.name);
                  }}
                  meta={
                    <>
                      {r.params.length ? <span className="mono">{r.params.map((p) => p.name).join(" · ")}</span> : null}
                      {r.updatedAt ? <span>alterada em {day(r.updatedAt)}</span> : null}
                    </>
                  }
                />
              ))}
            </div>
          ) : (
            <div className="card">
              <EmptyState icon={Search} title="Nada encontrado" text="Tente outro termo." />
            </div>
          )}
        </>
      ) : null}
    </div>
  );
}
