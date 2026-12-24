import { useCallback, useEffect, useRef, useState } from "react";
import { Check, X } from "lucide-react";
import { NAME_MAX } from "../lib/folders";
import { tr, useLang } from "../lib/i18n";

/** The field that names a folder. Enter or leaving it saves, Esc gives up. */
export function FolderName(props: {
  value: string;
  onSave: (name: string) => void;
  onCancel: () => void;
}) {
  const lang = useLang();
  const [text, setText] = useState(props.value);
  const done = useRef(false);
  const end = (save: boolean) => {
    if (done.current) return;
    done.current = true;
    if (save && text.trim()) props.onSave(text);
    else props.onCancel();
  };
  return (
    <div className="list-row side-row side-folder-name on">
      <input
        className="input"
        value={text}
        maxLength={NAME_MAX}
        placeholder={tr(lang, "Nome da pasta", "Folder name")}
        aria-label={tr(lang, "Nome da pasta", "Folder name")}
        autoFocus
        onFocus={(e) => e.target.select()}
        onChange={(e) => setText(e.target.value)}
        onBlur={() => end(true)}
        onKeyDown={(e) => {
          if (e.nativeEvent.isComposing || e.keyCode === 229) return;
          if (e.key === "Enter") end(true);
          else if (e.key === "Escape") {
            e.stopPropagation();
            end(false);
          }
        }}
      />
      <button
        type="button"
        className="icon-btn sm"
        onMouseDown={(e) => e.preventDefault()}
        onClick={() => end(true)}
        title={tr(lang, "Salvar", "Save")}
        aria-label={tr(lang, "Salvar", "Save")}
      >
        <Check size={13} strokeWidth={2.25} />
      </button>
      <button
        type="button"
        className="icon-btn sm"
        onMouseDown={(e) => e.preventDefault()}
        onClick={() => end(false)}
        title={tr(lang, "Cancelar", "Cancel")}
        aria-label={tr(lang, "Cancelar", "Cancel")}
      >
        <X size={13} strokeWidth={2.25} />
      </button>
    </div>
  );
}

export interface Dragged {
  id: string;
  title: string;
  x: number;
  y: number;
  /** `data-drop` under the pointer: a folder id, "" for the open list. */
  over: string | null;
}

/** Dragging a conversation onto a `data-drop` area. Done with the pointer
 *  because the window takes the browser's own drag and drop, for files. */
export function useRowDrag(onDrop: (session: string, folder: string | null) => void) {
  const [drag, setDrag] = useState<Dragged | null>(null);
  const stop = useRef<(() => void) | null>(null);
  const drop = useRef(onDrop);
  drop.current = onDrop;
  useEffect(() => () => stop.current?.(), []);

  const start = useCallback((e: React.PointerEvent, id: string, title: string) => {
    if (e.button !== 0 || e.pointerType === "touch") return;
    const [x0, y0] = [e.clientX, e.clientY];
    let now: Dragged | null = null;
    const move = (ev: PointerEvent) => {
      if (!now && Math.hypot(ev.clientX - x0, ev.clientY - y0) < 6) return;
      const at = document.elementFromPoint(ev.clientX, ev.clientY);
      const area = at?.closest<HTMLElement>("[data-drop]");
      now = { id, title, x: ev.clientX, y: ev.clientY, over: area?.dataset.drop ?? null };
      setDrag(now);
    };
    const end = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", end);
      window.removeEventListener("keydown", key, true);
      stop.current = null;
      setDrag(null);
    };
    const up = () => {
      const last = now;
      end();
      if (!last) return;
      // the click that follows would open the conversation
      const eat = (c: MouseEvent) => c.stopPropagation();
      window.addEventListener("click", eat, { capture: true, once: true });
      setTimeout(() => window.removeEventListener("click", eat, true), 0);
      if (last.over !== null) drop.current(id, last.over || null);
    };
    const key = (k: KeyboardEvent) => {
      if (k.key !== "Escape" || !now) return;
      k.stopPropagation();
      end();
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", end);
    window.addEventListener("keydown", key, true);
    stop.current = end;
  }, []);
  return { drag, start };
}
