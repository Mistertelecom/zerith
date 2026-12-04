import { useCallback, useEffect, useState } from "react";
import {
  Check,
  GitBranch,
  Minus,
  Plus,
  RefreshCw,
  Sparkles,
  Undo2,
  X,
} from "lucide-react";
import { api, type GitFileRow, type GitStatusView } from "../lib/api";
import { tr, useLang } from "../lib/i18n";
import { DiffLines, rows } from "./Changes";
import { askConfirm } from "./ConfirmDialog";

export function GitPanel(props: {
  folder: string;
  onClose: () => void;
  onAskAiCommit: (prompt: string) => void;
  onChanged?: () => void;
}) {
  const lang = useLang();
  const [status, setStatus] = useState<GitStatusView | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [selected, setSelected] = useState<{
    file: string;
    staged: boolean;
  } | null>(null);
  const [diffText, setDiffText] = useState<string | null>(null);
  const [commitMsg, setCommitMsg] = useState("");
  const [notice, setNotice] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const s = await api.gitStatus(props.folder);
      setStatus(s);
    } catch (e) {
      setError(String(e));
    } finally {
      setLoading(false);
    }
  }, [props.folder]);

  useEffect(() => {
    void load();
  }, [load]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") props.onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [props]);

  const openDiff = async (file: string, staged: boolean) => {
    if (selected?.file === file && selected.staged === staged) {
      setSelected(null);
      setDiffText(null);
      return;
    }
    setSelected({ file, staged });
    setDiffText(null);
    try {
      const d = await api.gitFileDiff(props.folder, file, staged);
      setDiffText(d || tr(lang, "Sem diff textual.", "No text diff."));
    } catch (e) {
      setError(String(e));
    }
  };

  const runStage = async (files: string[], unstage: boolean) => {
    setBusy(true);
    setError(null);
    try {
      await api.gitStage(props.folder, files, unstage);
      await load();
      props.onChanged?.();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const runDiscard = async (file: string, untracked: boolean) => {
    const ok = await askConfirm({
      title: tr(lang, "Descartar alteração", "Discard changes"),
      message: untracked
        ? tr(
            lang,
            `Apagar o arquivo não rastreado "${file}"? Isso não pode ser desfeito.`,
            `Delete untracked file "${file}"? This cannot be undone.`,
          )
        : tr(
            lang,
            `Descartar todas as alterações locais em "${file}"?`,
            `Discard all local changes to "${file}"?`,
          ),
      confirmLabel: tr(lang, "Descartar", "Discard"),
      danger: true,
    });
    if (!ok) return;
    setBusy(true);
    setError(null);
    try {
      await api.gitDiscard(props.folder, file, untracked);
      if (selected?.file === file) {
        setSelected(null);
        setDiffText(null);
      }
      await load();
      props.onChanged?.();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const doCommit = async () => {
    const msg = commitMsg.trim();
    if (!msg) return;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      await api.gitCommit(props.folder, msg);
      setCommitMsg("");
      setSelected(null);
      setDiffText(null);
      setNotice(tr(lang, "Commit criado com sucesso.", "Commit created."));
      await load();
      props.onChanged?.();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const askAi = () => {
    if (!status) return;
    const summary = [
      status.staged.length
        ? `Staged (${status.staged.length}): ${status.staged.map((f) => f.path).slice(0, 8).join(", ")}`
        : null,
      status.unstaged.length
        ? `Alterados (${status.unstaged.length}): ${status.unstaged.map((f) => f.path).slice(0, 8).join(", ")}`
        : null,
      status.untracked.length
        ? `Não rastreados (${status.untracked.length}): ${status.untracked.map((f) => f.path).slice(0, 8).join(", ")}`
        : null,
    ]
      .filter(Boolean)
      .join("\n");
    props.onAskAiCommit(
      `Revise as mudanças Git na branch \`${status.branch}\`, faça stage do que fizer sentido (sem incluir arquivos irrelevantes) e crie um commit com mensagem clara:\n${summary}`,
    );
  };

  const totalDirty = status
    ? status.staged.length + status.unstaged.length + status.untracked.length
    : 0;

  const renderGroup = (
    title: string,
    items: GitFileRow[],
    kind: "staged" | "unstaged" | "untracked",
    actionBtn?: { label: string; onClick: () => void },
  ) => {
    if (items.length === 0) return null;
    return (
      <section className="git-group">
        <header className="git-group-head">
          <span>
            {title} ({items.length})
          </span>
          {actionBtn ? (
            <button
              type="button"
              className="btn btn-sm btn-ghost"
              disabled={busy}
              onClick={actionBtn.onClick}
            >
              {actionBtn.label}
            </button>
          ) : null}
        </header>
        <div className="git-file-list">
          {items.map((item) => {
            const isSel =
              selected?.file === item.path && selected.staged === (kind === "staged");
            return (
              <div key={`${kind}:${item.path}`} className="git-file-wrap">
                <div className={"git-file-row" + (isSel ? " on" : "")}>
                  <button
                    type="button"
                    className="git-file-btn"
                    onClick={() => void openDiff(item.path, kind === "staged")}
                  >
                    <span className={"git-st st-" + item.status.toLowerCase()}>
                      {item.status}
                    </span>
                    <span className="git-file-path">{item.path}</span>
                  </button>
                  <div className="git-file-actions">
                    {kind === "staged" ? (
                      <button
                        type="button"
                        className="icon-btn sm"
                        disabled={busy}
                        title={tr(lang, "Remover do stage", "Unstage")}
                        aria-label={`Unstage ${item.path}`}
                        onClick={() => void runStage([item.path], true)}
                      >
                        <Minus size={13} strokeWidth={2} />
                      </button>
                    ) : (
                      <>
                        <button
                          type="button"
                          className="icon-btn sm"
                          disabled={busy}
                          title={tr(lang, "Adicionar ao stage", "Stage")}
                          aria-label={`Stage ${item.path}`}
                          onClick={() => void runStage([item.path], false)}
                        >
                          <Plus size={13} strokeWidth={2} />
                        </button>
                        <button
                          type="button"
                          className="icon-btn sm danger"
                          disabled={busy}
                          title={tr(lang, "Descartar alterações", "Discard")}
                          aria-label={`Discard ${item.path}`}
                          onClick={() =>
                            void runDiscard(item.path, kind === "untracked")
                          }
                        >
                          <Undo2 size={13} strokeWidth={2} />
                        </button>
                      </>
                    )}
                  </div>
                </div>
                {isSel && diffText != null ? (
                  <div className="changes-diff git-inline-diff">
                    <DiffLines list={rows(diffText)} />
                  </div>
                ) : null}
              </div>
            );
          })}
        </div>
      </section>
    );
  };

  return (
    <div
      className="settings-backdrop"
      onMouseDown={(e) => e.target === e.currentTarget && props.onClose()}
    >
      <div
        className="git-panel"
        role="dialog"
        aria-modal="true"
        aria-label={tr(lang, "Painel Git", "Git Panel")}
      >
        <header className="git-head">
          <div className="git-head-title">
            <GitBranch size={16} strokeWidth={2} />
            <strong>{status?.branch || "git"}</strong>
            {status && (status.ahead > 0 || status.behind > 0) ? (
              <span className="badge">
                {status.ahead > 0 ? `↑${status.ahead} ` : ""}
                {status.behind > 0 ? `↓${status.behind}` : ""}
              </span>
            ) : null}
          </div>
          <span className="git-folder mono" title={props.folder}>
            {props.folder}
          </span>
          <button
            type="button"
            className="icon-btn sm"
            onClick={() => void load()}
            disabled={loading || busy}
            title={tr(lang, "Atualizar status", "Refresh")}
          >
            <RefreshCw size={14} strokeWidth={2} className={loading ? "inv-spin" : ""} />
          </button>
          <button
            type="button"
            className="icon-btn sm"
            onClick={props.onClose}
            aria-label={tr(lang, "Fechar", "Close")}
          >
            <X size={16} strokeWidth={2} />
          </button>
        </header>

        <div className="git-body">
          {error ? (
            <div className="toast bad" role="alert">
              <span>{error}</span>
            </div>
          ) : null}
          {notice ? (
            <div className="toast" role="status">
              <span>{notice}</span>
            </div>
          ) : null}

          {loading && !status ? (
            <div className="pn-loading">
              <span className="spinner" /> {tr(lang, "Lendo repositório…", "Reading repository…")}
            </div>
          ) : status && totalDirty === 0 ? (
            <div className="git-clean">
              <Check size={16} strokeWidth={2} />
              <span>{tr(lang, "Árvore de trabalho limpa.", "Working tree clean.")}</span>
            </div>
          ) : status ? (
            <>
              {renderGroup(
                tr(lang, "Em stage", "Staged"),
                status.staged,
                "staged",
                {
                  label: tr(lang, "Tirar todos", "Unstage all"),
                  onClick: () => void runStage([], true),
                },
              )}
              {renderGroup(
                tr(lang, "Alterados", "Modified"),
                status.unstaged,
                "unstaged",
                {
                  label: tr(lang, "Adicionar todos", "Stage all"),
                  onClick: () => void runStage([], false),
                },
              )}
              {renderGroup(
                tr(lang, "Não rastreados", "Untracked"),
                status.untracked,
                "untracked",
                status.unstaged.length === 0
                  ? {
                      label: tr(lang, "Adicionar todos", "Stage all"),
                      onClick: () => void runStage([], false),
                    }
                  : undefined,
              )}
            </>
          ) : null}
        </div>

        <footer className="git-foot">
          <input
            className="input"
            value={commitMsg}
            placeholder={tr(lang, "Mensagem do commit…", "Commit message…")}
            onChange={(e) => setCommitMsg(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && commitMsg.trim() && status?.staged.length) {
                void doCommit();
              }
            }}
          />
          <button
            type="button"
            className="btn btn-sm btn-primary"
            disabled={busy || !commitMsg.trim() || !(status?.staged.length)}
            onClick={() => void doCommit()}
            title={
              status?.staged.length
                ? undefined
                : tr(lang, "Adicione ao menos 1 arquivo ao stage", "Stage at least 1 file first")
            }
          >
            <Check size={14} strokeWidth={2} /> {tr(lang, "Commitar", "Commit")}
          </button>
          <button
            type="button"
            className="btn btn-sm"
            disabled={busy || totalDirty === 0}
            onClick={askAi}
            title={tr(lang, "Pedir à IA para revisar, organizar e commitar", "Ask AI to review and commit")}
          >
            <Sparkles size={14} strokeWidth={2} /> {tr(lang, "Commitar com IA", "Commit with AI")}
          </button>
        </footer>
      </div>
    </div>
  );
}
