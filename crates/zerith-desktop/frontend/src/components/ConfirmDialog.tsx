import { useEffect, useState } from "react";
import { AlertTriangle, X } from "lucide-react";
import { tr, useLang } from "../lib/i18n";

export interface ConfirmOptions {
  title?: string;
  message: string;
  confirmLabel?: string;
  cancelLabel?: string;
  danger?: boolean;
}

interface PendingConfirm {
  opts: ConfirmOptions;
  resolve: (ok: boolean) => void;
}

type Listener = (item: PendingConfirm | null) => void;

const queue: PendingConfirm[] = [];
const listeners = new Set<Listener>();

function notify() {
  const head = queue[0] ?? null;
  for (const fn of listeners) fn(head);
}

/**
 * Shows a themed confirmation modal styled with Zerith tokens and resolves to
 * true when confirmed or false when cancelled. Serializes concurrent calls.
 */
export function askConfirm(input: string | ConfirmOptions): Promise<boolean> {
  const opts: ConfirmOptions = typeof input === "string" ? { message: input } : input;
  return new Promise((resolve) => {
    queue.push({ opts, resolve });
    if (queue.length === 1) notify();
  });
}

function settle(ok: boolean) {
  const item = queue.shift();
  if (item) item.resolve(ok);
  notify();
}

export function ConfirmHost() {
  const lang = useLang();
  const [current, setCurrent] = useState<PendingConfirm | null>(() => queue[0] ?? null);

  useEffect(() => {
    const fn: Listener = (item) => setCurrent(item);
    listeners.add(fn);
    return () => {
      listeners.delete(fn);
    };
  }, []);

  useEffect(() => {
    if (!current) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        settle(false);
      } else if (e.key === "Enter") {
        e.preventDefault();
        settle(true);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [current]);

  if (!current) return null;
  const { title, message, confirmLabel, cancelLabel, danger } = current.opts;
  const heading = title ?? tr(lang, "Confirmar ação", "Confirm action");
  const okText = confirmLabel ?? (danger ? tr(lang, "Remover", "Delete") : tr(lang, "Confirmar", "Confirm"));
  const noText = cancelLabel ?? tr(lang, "Cancelar", "Cancel");

  return (
    <div className="confirm-backdrop" onMouseDown={() => settle(false)}>
      <div
        className="confirm-modal"
        role="alertdialog"
        aria-modal="true"
        aria-labelledby="confirm-dialog-title"
        onMouseDown={(e) => e.stopPropagation()}
      >
        <header className="confirm-head">
          <div className="confirm-title-wrap">
            <span className={"confirm-ico" + (danger ? " danger" : "")} aria-hidden="true">
              <AlertTriangle size={16} strokeWidth={2} />
            </span>
            <h3 id="confirm-dialog-title">{heading}</h3>
          </div>
          <button
            type="button"
            className="icon-btn"
            aria-label={noText}
            onClick={() => settle(false)}
          >
            <X size={15} strokeWidth={2} />
          </button>
        </header>
        <p className="confirm-msg">{message}</p>
        <footer className="confirm-foot">
          <button type="button" className="btn btn-sm" autoFocus onClick={() => settle(false)}>
            {noText}
          </button>
          <button
            type="button"
            className={"btn btn-sm " + (danger ? "danger" : "btn-primary")}
            onClick={() => settle(true)}
          >
            {okText}
          </button>
        </footer>
      </div>
    </div>
  );
}
