// What changed in a version: opens by itself once after an update, and from
// the version number or the update notice.
import { useEffect, useRef, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import { X } from "lucide-react";
import changelog from "../../../../../CHANGELOG.md?raw";
import { noteGroups, versionNotes } from "../lib/changelog";
import { tr, useLang } from "../lib/i18n";

const SEEN = "zerith.seenVersion";
const OPEN = "zerith:news";

interface News {
  version: string;
  notes: string;
}

/** Whether there is something to show for these notes. */
export const hasNews = (notes: string) => noteGroups(notes, true).length > 0;

export function openNews(version: string, notes = versionNotes(changelog, version)): void {
  window.dispatchEvent(new CustomEvent<News>(OPEN, { detail: { version, notes } }));
}

export function WhatsNew() {
  const lang = useLang();
  const [news, setNews] = useState<News | null>(null);
  const dialog = useRef<HTMLElement>(null);

  useEffect(() => {
    const open = (e: Event) => setNews((e as CustomEvent<News>).detail);
    window.addEventListener(OPEN, open);
    // A first install has nothing stored yet: no "what changed" to greet it.
    const used = localStorage.length > 0;
    getVersion()
      .then((version) => {
        const seen = localStorage.getItem(SEEN);
        localStorage.setItem(SEEN, version);
        const notes = versionNotes(changelog, version);
        if (used && seen !== version && hasNews(notes)) setNews({ version, notes });
      })
      .catch(() => undefined);
    return () => window.removeEventListener(OPEN, open);
  }, []);

  useEffect(() => {
    if (!news) return;
    const before = document.activeElement as HTMLElement | null;
    dialog.current?.focus();
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.stopPropagation();
      setNews(null);
    };
    window.addEventListener("keydown", key, true);
    return () => {
      window.removeEventListener("keydown", key, true);
      before?.focus();
    };
  }, [news]);

  if (!news) return null;
  const title = tr(lang, `Novidades da versão ${news.version}`, `What's new in ${news.version}`);
  return (
    <div className="palette-backdrop" onMouseDown={() => setNews(null)}>
      <section ref={dialog} tabIndex={-1} className="news" role="dialog" aria-modal="true" aria-label={title} onMouseDown={(e) => e.stopPropagation()}>
        <header>
          <h2>{title}</h2>
          <button type="button" className="icon-btn sm" onClick={() => setNews(null)} aria-label={tr(lang, "Fechar", "Close")}>
            <X size={16} strokeWidth={1.75} />
          </button>
        </header>
        <div className="news-body">
          {noteGroups(news.notes, lang === "pt-BR").map((g) => (
            <div key={g.title}>
              <h3>{g.title}</h3>
              <ul>
                {g.items.map((i) => (
                  <li key={i}>{i}</li>
                ))}
              </ul>
            </div>
          ))}
        </div>
      </section>
    </div>
  );
}
