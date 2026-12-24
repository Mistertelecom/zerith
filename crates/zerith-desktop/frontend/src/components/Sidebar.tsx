import { memo, useEffect, useMemo, useRef, useState } from "react";
import {
  Archive,
  Bot,
  Brain,
  Check,
  ChevronRight,
  Folder as FolderIcon,
  FolderInput,
  FolderMinus,
  FolderOpen,
  FolderPlus,
  Gauge,
  Loader,
  MessageSquare,
  Network,
  Pencil,
  Pin,
  PinOff,
  Plus,
  Search,
  Settings,
  SquarePen,
  Trash2,
  Workflow,
  X,
} from "lucide-react";
import type { AgentView, Session } from "../lib/api";
import {
  addFolder,
  folderOf,
  moveTo,
  removeFolder,
  renameFolder,
  toggleFolder,
  type Folder,
} from "../lib/folders";
import { translateText, tr, useLang } from "../lib/i18n";
import { BotEmblem, emblemForAgent } from "./BotEmblem";
import { askConfirm } from "./ConfirmDialog";
import { FolderName, useRowDrag } from "./SidebarFolders";
import type { AppView } from "./TitleBar";
import { Logo } from "./ui";
import { useServerTrouble } from "./Servers";

const DAY = 86_400_000;
const GROUPS_PT = ["Hoje", "Ontem", "Últimos 7 dias", "Mais antigas"] as const;
const CLOSED_KEY = "zerith.sidebar.closed.v1";
const NO_FOLDERS: Folder[] = [];

interface Row {
  s: Session;
  time: string;
  isPinned: boolean;
}

/** Date groups the user minimized, by their Portuguese name. */
function loadClosed(): string[] {
  try {
    const v: unknown = JSON.parse(localStorage.getItem(CLOSED_KEY) ?? "[]");
    return Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : [];
  } catch {
    return [];
  }
}

/** Which date group a session falls in, counted from local midnight. */
function group(ms: number, today: number): number {
  if (ms >= today) return 0;
  if (ms >= today - DAY) return 1;
  if (ms >= today - 7 * DAY) return 2;
  return 3;
}

function when(ms: number, g: number): string {
  const d = new Date(ms);
  if (g <= 1)
    return d.toLocaleTimeString(undefined, {
      hour: "2-digit",
      minute: "2-digit",
    });
  if (g === 2)
    return d
      .toLocaleDateString(undefined, { weekday: "short" })
      .replace(".", "");
  return d.toLocaleDateString(undefined, { day: "2-digit", month: "2-digit" });
}

function matchesBotSession(title: string, name: string): boolean {
  return (
    title === `@${name}` ||
    title.startsWith(`@${name} · `) ||
    title.startsWith(`@${name} `)
  );
}

function stripBotPrefix(title: string, name: string): string {
  const prefix = `@${name}`;
  if (title === prefix) return "";
  if (title.startsWith(`${prefix} · `)) return title.slice(prefix.length + 3).trim();
  if (title.startsWith(`${prefix} `)) return title.slice(prefix.length + 1).trim();
  return title.trim();
}

export const Sidebar = memo(function Sidebar(props: {
  sessions: Session[];
  selected: string | null;
  query: string;
  onQuery: (q: string) => void;
  onSelect: (id: string) => void;
  onNew: () => void;
  onSettings: () => void;
  onQuotas: () => void;
  onWorkflows?: () => void;
  onInventory?: () => void;
  view?: AppView;
  onView?: (v: AppView) => void;
  agents?: AgentView[];
  activeBot?: string | null;
  onSelectBot?: (bot: AgentView) => void;
  onSelectBotSession?: (id: string) => void;
  onCreateBot?: () => void;
  onEditBot?: (bot: AgentView) => void;
  onNewBotChat?: () => void;
  memoryPaused: boolean;
  onToggleMemory: () => void;
  pinned?: string[];
  onTogglePin?: (id: string, pinned: boolean) => void;
  folders?: Folder[];
  onFolders?: (next: Folder[]) => void;
  onNewInFolder?: (folder: string) => void;
  onRename?: (id: string, title: string) => void;
  onArchive?: (id: string) => void;
  onDelete?: (id: string) => void;
  /** Live turn of a conversation: `busy` or `waiting` (approval/question). */
  status?: (id: string) => "busy" | "waiting" | null;
}) {
  const { onNew, onNewBotChat, view } = props;
  const lang = useLang();
  const serverTrouble = useServerTrouble();
  const [menu, setMenu] = useState<{
    id: string;
    title: string;
    x: number;
    y: number;
    /** The menu of a folder, or the "move to" step of a conversation's. */
    kind?: "folder" | "move";
  } | null>(null);
  const [renaming, setRenaming] = useState<{ id: string; text: string } | null>(
    null,
  );
  const menuRef = useRef<HTMLDivElement>(null);
  const folders = props.folders ?? NO_FOLDERS;
  const setFolders = (next: Folder[]) => props.onFolders?.(next);
  /** The folder being named: an id, or "" for a new one (with `session`). */
  const [naming, setNaming] = useState<{ id: string; session?: string } | null>(null);
  const [closed, setClosed] = useState(loadClosed);
  const { drag, start: startDrag } = useRowDrag((session, folder) => {
    if (folderOf(folders, session) !== folder) setFolders(moveTo(folders, session, folder));
  });
  const toggleGroup = (key: string) => {
    const next = closed.includes(key) ? closed.filter((k) => k !== key) : [...closed, key];
    setClosed(next);
    try {
      localStorage.setItem(CLOSED_KEY, JSON.stringify(next));
    } catch {
      // the choice then lasts until the window closes
    }
  };

  // Close context menu on outside click or Escape
  useEffect(() => {
    if (!menu) return;
    const onDown = (e: MouseEvent) => {
      if (!menuRef.current?.contains(e.target as Node)) setMenu(null);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setMenu(null);
    };
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey, true);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey, true);
    };
  }, [menu]);

  // Ctrl/⌘ N opens a new conversation, as the button's key hint promises.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (
        (e.ctrlKey || e.metaKey) &&
        !e.shiftKey &&
        !e.altKey &&
        e.key.toLowerCase() === "n"
      ) {
        e.preventDefault();
        (view === "bots" ? (onNewBotChat ?? onNew) : onNew)();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [view, onNewBotChat, onNew]);

  const pinnedSet = useMemo(() => new Set(props.pinned ?? []), [props.pinned]);

  const searching = !!props.query.trim();
  const { groups, filed } = useMemo(() => {
    const q = props.query.trim().toLowerCase();
    const midnight = new Date();
    midnight.setHours(0, 0, 0, 0);
    const pinnedGroup = { key: "Fixadas", rows: [] as Row[] };
    const out = GROUPS_PT.map((key) => ({ key: key as string, rows: [] as Row[] }));
    const filed = new Map(folders.map((f) => [f.id, [] as Row[]]));
    const home = new Map(folders.flatMap((f) => f.sessions.map((id) => [id, f.id] as const)));
    for (const s of props.sessions) {
      if (q && !s.title.toLowerCase().includes(q)) continue;
      const ts = s.updated_at < 1e12 ? s.updated_at * 1000 : s.updated_at;
      const g = group(ts, midnight.getTime());
      const row = { s, time: when(ts, g), isPinned: pinnedSet.has(s.id) };
      const folder = home.get(s.id);
      // pinned stays on top, wherever it is kept
      if (row.isPinned) pinnedGroup.rows.push(row);
      else (folder ? filed.get(folder)! : out[g].rows).push(row);
    }
    if (props.pinned?.length) {
      pinnedGroup.rows.sort(
        (a, b) =>
          props.pinned!.indexOf(a.s.id) - props.pinned!.indexOf(b.s.id),
      );
    }
    for (const rows of filed.values()) rows.sort((a, b) => b.s.updated_at - a.s.updated_at);
    return { groups: [pinnedGroup, ...out].filter((g) => g.rows.length > 0), filed };
  }, [props.sessions, props.query, props.pinned, pinnedSet, folders]);
  const shownFolders = searching ? folders.filter((f) => filed.get(f.id)?.length) : folders;

  const commitRename = () => {
    if (!renaming) return;
    const clean = renaming.text.trim();
    if (clean && props.onRename) {
      props.onRename(renaming.id, clean);
    }
    setRenaming(null);
  };

  const renderRow = ({ s, time, isPinned }: Row) =>
      renaming?.id === s.id ? (
        <div
          key={s.id}
          className="list-row side-row on"
          style={{ gap: 4, paddingRight: 6 }}
        >
          <Logo id={s.provider ?? s.model} size={16} />
          <input
            className="input"
            style={{ height: 24, fontSize: 12, padding: "0 6px", flex: 1 }}
            value={renaming.text}
            autoFocus
            onChange={(e) =>
              setRenaming({ id: s.id, text: e.target.value })
            }
            onKeyDown={(e) => {
              if (e.nativeEvent.isComposing || e.keyCode === 229) return;
              if (e.key === "Enter") {
                e.preventDefault();
                commitRename();
              } else if (e.key === "Escape") {
                e.preventDefault();
                setRenaming(null);
              }
            }}
          />
          <button
            type="button"
            className="icon-btn sm"
            onClick={commitRename}
            title={translateText("Salvar", lang)}
          >
            <Check size={13} strokeWidth={2.25} />
          </button>
          <button
            type="button"
            className="icon-btn sm"
            onClick={() => setRenaming(null)}
            title={translateText("Cancelar", lang)}
          >
            <X size={13} strokeWidth={2.25} />
          </button>
        </div>
      ) : (
        <button
          key={s.id}
          className={
            "list-row side-row" +
            (s.id === props.selected ? " on" : "") +
            (drag?.id === s.id ? " dragging" : "")
          }
          aria-current={s.id === props.selected ? "page" : undefined}
          onClick={() => props.onSelect(s.id)}
          onPointerDown={folders.length ? (e) => startDrag(e, s.id, s.title) : undefined}
          onContextMenu={(e) => {
            e.preventDefault();
            setMenu({
              id: s.id,
              title: s.title,
              x: Math.min(e.clientX, window.innerWidth - 190),
              y: Math.min(e.clientY, window.innerHeight - 280),
            });
          }}
          title={
            (s.workspace ? `${s.title}\n${s.workspace}` : s.title) +
            ` (${tr(lang, "Clique direito para opções", "Right-click for options")})`
          }
        >
          <Logo id={s.provider ?? s.model} size={16} />
          <span className="side-row-title">{s.title}</span>
          {isPinned ? (
            <Pin
              size={11}
              strokeWidth={2}
              style={{ opacity: 0.7, flexShrink: 0 }}
            />
          ) : null}
          {(() => {
            const state = props.status?.(s.id);
            if (!state) return null;
            const label =
              state === "waiting"
                ? tr(lang, "Esperando você", "Waiting for you")
                : tr(lang, "Respondendo", "Responding");
            return (
              <span
                className={"side-row-state " + state}
                title={label}
                aria-label={label}
              >
                {state === "waiting" ? (
                  "!"
                ) : (
                  <Loader size={11} strokeWidth={2.5} />
                )}
              </span>
            );
          })()}
          <span className="side-row-time">{time}</span>
        </button>
      );

  const renderGroup = (g: { key: string; rows: Row[] }) => {
    const open = searching || !closed.includes(g.key);
    return (
      <section key={g.key} className="side-group">
        <h2 className="side-group-label">
          <button type="button" aria-expanded={open} onClick={() => toggleGroup(g.key)}>
            {translateText(g.key, lang)}
            {open ? null : <span className="side-count">{g.rows.length}</span>}
            <ChevronRight className="side-chevron" size={12} strokeWidth={2.25} aria-hidden />
          </button>
        </h2>
        {open ? g.rows.map(renderRow) : null}
      </section>
    );
  };

  const renderFolder = (f: Folder) => {
    if (naming?.id === f.id) {
      return (
        <FolderName
          key={f.id}
          value={f.name}
          onSave={(name) => {
            setFolders(renameFolder(folders, f.id, name));
            setNaming(null);
          }}
          onCancel={() => setNaming(null)}
        />
      );
    }
    const rows = filed.get(f.id) ?? [];
    const open = searching || f.open;
    // a closed folder still tells that something inside needs the user
    const states = open ? [] : rows.map((r) => props.status?.(r.s.id));
    const state = states.includes("waiting") ? "waiting" : states.includes("busy") ? "busy" : null;
    const holds = !open && rows.some((r) => r.s.id === props.selected);
    return (
      <section
        key={f.id}
        className={"side-folder" + (drag?.over === f.id ? " over" : "")}
        data-drop={f.id}
      >
        <button
          type="button"
          className={"list-row side-row side-folder-head" + (holds ? " on" : "")}
          aria-expanded={open}
          title={f.name}
          onClick={() => setFolders(toggleFolder(folders, f.id))}
          onContextMenu={(e) => {
            e.preventDefault();
            setMenu({
              kind: "folder",
              id: f.id,
              title: f.name,
              x: Math.min(e.clientX, window.innerWidth - 200),
              y: Math.min(e.clientY, window.innerHeight - 140),
            });
          }}
        >
          {open ? (
            <FolderOpen size={16} strokeWidth={1.75} aria-hidden />
          ) : (
            <FolderIcon size={16} strokeWidth={1.75} aria-hidden />
          )}
          <span className="side-row-title">{f.name}</span>
          {state ? (
            <span
              className={"side-row-state " + state}
              aria-label={
                state === "waiting"
                  ? tr(lang, "Esperando você", "Waiting for you")
                  : tr(lang, "Respondendo", "Responding")
              }
            >
              {state === "waiting" ? "!" : <Loader size={11} strokeWidth={2.5} />}
            </span>
          ) : null}
          <span className="side-count">{rows.length}</span>
          <ChevronRight className="side-chevron" size={12} strokeWidth={2.25} aria-hidden />
        </button>
        {open ? (
          <div className="side-folder-body">
            {rows.length ? (
              rows.map(renderRow)
            ) : (
              <p className="side-folder-empty">
                {tr(lang, "Arraste uma conversa para cá", "Drag a chat here")}
              </p>
            )}
          </div>
        ) : null}
      </section>
    );
  };

  const dropFolder = async (id: string) => {
    const f = folders.find((x) => x.id === id);
    if (!f) return;
    if (
      f.sessions.length &&
      !(await askConfirm({
        title: tr(lang, "Remover pasta", "Remove folder"),
        message: tr(
          lang,
          `Remover a pasta "${f.name}"? As conversas dela não são apagadas: voltam para a lista.`,
          `Remove the folder "${f.name}"? Its chats are not deleted: they go back to the list.`,
        ),
        confirmLabel: tr(lang, "Remover", "Remove"),
      }))
    )
      return;
    setFolders(removeFolder(folders, id));
  };

  return (
    <aside className="sidebar">
      <button
        className="btn side-new"
        onClick={props.view === "bots" ? (props.onNewBotChat ?? props.onNew) : props.onNew}
      >
        <SquarePen size={16} strokeWidth={1.75} />
        <span>
          {props.view === "bots"
            ? tr(lang, "Nova conversa com bot", "New bot chat")
            : tr(lang, "Nova conversa", "New chat")}
        </span>
        <span className="side-keys" aria-hidden>
          <kbd className="kbd">Ctrl</kbd>
          <kbd className="kbd">N</kbd>
        </span>
      </button>

      <nav className="side-nav" aria-label={tr(lang, "Navegação principal", "Primary navigation")}>
        <button
          type="button"
          className={"list-row side-nav-row" + (!props.view || props.view === "chat" ? " on" : "")}
          onClick={() => props.onView?.("chat")}
        >
          <MessageSquare size={15} strokeWidth={1.75} />
          <span className="side-row-title">{tr(lang, "Chat", "Chat")}</span>
        </button>
        <button
          type="button"
          className={"list-row side-nav-row" + (props.view === "bots" ? " on" : "")}
          onClick={() => props.onView?.("bots")}
        >
          <Bot size={15} strokeWidth={1.75} />
          <span className="side-row-title">Bots</span>
        </button>
        <button
          type="button"
          className={"list-row side-nav-row" + (props.view === "workflows" ? " on" : "")}
          onClick={() => (props.onView ? props.onView("workflows") : props.onWorkflows?.())}
        >
          <Workflow size={15} strokeWidth={1.75} />
          <span className="side-row-title">{tr(lang, "Automações", "Workflows")}</span>
          {serverTrouble ? (
            <span className="side-state" data-testid="wf-trouble">
              <span
                className="dot danger"
                title={tr(lang, "Servidor fora do ar ou workflow remoto com falha", "Server down or remote workflow failing")}
              />
            </span>
          ) : null}
        </button>
        <button
          type="button"
          className={"list-row side-nav-row" + (props.view === "inventory" ? " on" : "")}
          onClick={() => (props.onView ? props.onView("inventory") : props.onInventory?.())}
        >
          <Network size={15} strokeWidth={1.75} />
          <span className="side-row-title">{tr(lang, "Inventário", "Inventory")}</span>
        </button>
      </nav>

      <div className="side-find">
      <label className="side-search">
        <Search size={14} strokeWidth={2} aria-hidden />
        <input
          value={props.query}
          placeholder={
            props.view === "bots"
              ? tr(lang, "Buscar bots", "Search bots")
              : tr(lang, "Buscar conversas", "Search chats")
          }
          aria-label={
            props.view === "bots"
              ? tr(lang, "Buscar bots", "Search bots")
              : tr(lang, "Buscar conversas", "Search chats")
          }
          onChange={(e) => props.onQuery(e.target.value)}
        />
      </label>
      {props.view !== "bots" && props.onFolders ? (
        <button
          type="button"
          className="icon-btn"
          onClick={() => setNaming({ id: "" })}
          title={tr(lang, "Nova pasta", "New folder")}
          aria-label={tr(lang, "Nova pasta", "New folder")}
        >
          <FolderPlus size={15} strokeWidth={1.75} />
        </button>
      ) : null}
      </div>

      {props.view === "bots" ? (
        <nav className="side-list" aria-label="Bots">
          <section className="side-group">
            <div className="bot-section-head">
              <h2 className="side-group-label">{tr(lang, "Bots Especialistas", "Specialist Bots")}</h2>
              {props.onCreateBot ? (
                <button
                  type="button"
                  className="bot-add-btn"
                  onClick={props.onCreateBot}
                  title={tr(lang, "Criar novo bot especialista", "Create new specialist bot")}
                >
                  <Plus size={12} strokeWidth={2.4} />
                  <span>{tr(lang, "Novo", "New")}</span>
                </button>
              ) : null}
            </div>
            {(props.agents ?? [])
              .filter((b) => !b.disabled)
              .filter((b) => {
                const q = props.query.trim().toLowerCase();
                return (
                  !q ||
                  b.name.toLowerCase().includes(q) ||
                  b.description.toLowerCase().includes(q)
                );
              })
              .map((bot) => {
                const botSessions = props.sessions.filter((s) =>
                  matchesBotSession(s.title, bot.name),
                );
                const liveStates = botSessions
                  .map((s) => props.status?.(s.id))
                  .filter(Boolean);
                const emblemStatus: "on" | "running" | "error" = liveStates.includes(
                  "waiting",
                )
                  ? "error"
                  : liveStates.includes("busy")
                    ? "running"
                    : "on";
                return (
                  <div
                    key={bot.name}
                    className={
                      "bot-roster-item" + (props.activeBot === bot.name ? " on" : "")
                    }
                  >
                    <button
                      type="button"
                      className={
                        "bot-roster-row" + (props.activeBot === bot.name ? " on" : "")
                      }
                      onClick={() => props.onSelectBot?.(bot)}
                      title={bot.description || bot.name}
                    >
                      <BotEmblem
                        icon={bot.icon || emblemForAgent(bot.name)}
                        size={34}
                        status={emblemStatus}
                      />
                      <div className="bot-roster-info">
                        <span className="bot-roster-name">
                          <span className="bot-roster-label">@{bot.name}</span>
                          {botSessions.length > 0 ? (
                            <span className="bot-roster-count">{botSessions.length}</span>
                          ) : null}
                        </span>
                        <span className="bot-roster-desc">
                          {bot.description || bot.layer}
                        </span>
                      </div>
                    </button>
                    {props.onEditBot ? (
                      <button
                        type="button"
                        className="icon-btn sm bot-roster-edit"
                        onClick={(e) => {
                          e.stopPropagation();
                          props.onEditBot?.(bot);
                        }}
                        title={tr(lang, "Editar bot", "Edit bot")}
                        aria-label={tr(lang, "Editar bot", "Edit bot")}
                      >
                        <Pencil size={12} strokeWidth={2} />
                      </button>
                    ) : null}
                  </div>
                );
              })}
          </section>
          {props.activeBot ? (() => {
            const activeBot = props.activeBot;
            const activeRows = props.sessions.filter((s) =>
              matchesBotSession(s.title, activeBot),
            );
            const midnight = new Date();
            midnight.setHours(0, 0, 0, 0);
            const midnightMs = midnight.getTime();
            return activeRows.length > 0 ? (
              <section className="side-group">
                <h2 className="side-group-label">
                  {tr(lang, `Histórico de @${activeBot}`, `@${activeBot} History`)}
                </h2>
                {activeRows.map((s) => {
                  const ts = s.updated_at < 1e12 ? s.updated_at * 1000 : s.updated_at;
                  const g = group(ts, midnightMs);
                  const cleanTitle =
                    stripBotPrefix(s.title, activeBot) || tr(lang, "Conversa", "Chat");
                  const state = props.status?.(s.id);
                  return (
                    <button
                      key={s.id}
                      type="button"
                      className={"list-row side-row" + (s.id === props.selected ? " on" : "")}
                      onClick={() => props.onSelectBotSession?.(s.id)}
                      title={s.title}
                    >
                      <MessageSquare size={14} strokeWidth={1.75} />
                      <span className="side-row-title">{cleanTitle}</span>
                      {state ? (
                        <span className={"side-row-state " + state}>
                          {state === "waiting" ? "!" : <Loader size={11} strokeWidth={2.5} />}
                        </span>
                      ) : null}
                      <span className="side-row-time">{when(ts, g)}</span>
                    </button>
                  );
                })}
              </section>
            ) : null;
          })() : null}
        </nav>
      ) : (
      <nav className="side-list" aria-label={tr(lang, "Conversas", "Chats")}>
        {naming?.id === "" ? (
          <FolderName
            value=""
            onSave={(name) => {
              setFolders(addFolder(folders, crypto.randomUUID(), name, naming.session));
              setNaming(null);
            }}
            onCancel={() => setNaming(null)}
          />
        ) : null}
        {groups.length === 0 && shownFolders.length === 0 ? (
          <div className="side-empty">
            <MessageSquare size={18} strokeWidth={1.75} aria-hidden />
            <span>
              {searching
                ? tr(lang, "Nada encontrado", "Nothing found")
                : tr(lang, "Nenhuma conversa ainda", "No chats yet")}
            </span>
          </div>
        ) : null}
        {groups.filter((g) => g.key === "Fixadas").map(renderGroup)}
        {shownFolders.map(renderFolder)}
        <div className="side-loose" data-drop={folders.length ? "" : undefined}>
          {groups.filter((g) => g.key !== "Fixadas").map(renderGroup)}
          {drag && folderOf(folders, drag.id) ? (
            <p className={"side-folder-empty" + (drag.over === "" ? " over" : "")}>
              {tr(lang, "Solte aqui para tirar da pasta", "Drop here to take it out of the folder")}
            </p>
          ) : null}
        </div>
      </nav>
      )}

      {menu ? (
        <div
          ref={menuRef}
          className="popover"
          role="menu"
          style={{
            position: "fixed",
            left: menu.x,
            top: menu.y,
            zIndex: 80,
            minWidth: 175,
            maxWidth: 260,
            maxHeight: 260,
            overflowY: "auto",
            padding: 4,
            display: "flex",
            flexDirection: "column",
            gap: 2,
          }}
        >
          {menu.kind === "folder" ? (
            <>
              <button
                type="button"
                className="popup-row"
                onClick={() => {
                  props.onNewInFolder?.(menu.id);
                  setMenu(null);
                }}
              >
                <span className="popup-icon">
                  <SquarePen size={14} strokeWidth={2} />
                </span>
                <span>{tr(lang, "Nova conversa aqui", "New chat here")}</span>
              </button>
              <button
                type="button"
                className="popup-row"
                onClick={() => {
                  setNaming({ id: menu.id });
                  setMenu(null);
                }}
              >
                <span className="popup-icon">
                  <Pencil size={14} strokeWidth={2} />
                </span>
                <span>{translateText("Renomear", lang)}</span>
              </button>
              <button
                type="button"
                className="popup-row"
                onClick={() => {
                  void dropFolder(menu.id);
                  setMenu(null);
                }}
              >
                <span className="popup-icon">
                  <FolderMinus size={14} strokeWidth={2} />
                </span>
                <span>{tr(lang, "Remover pasta", "Remove folder")}</span>
              </button>
            </>
          ) : menu.kind === "move" ? (
            <>
              {folders.map((f) => {
                const here = f.sessions.includes(menu.id);
                return (
                  <button
                    key={f.id}
                    type="button"
                    className={"popup-row" + (here ? " on" : "")}
                    onClick={() => {
                      if (!here) setFolders(moveTo(folders, menu.id, f.id));
                      setMenu(null);
                    }}
                  >
                    <span className="popup-icon">
                      <FolderIcon size={14} strokeWidth={2} />
                    </span>
                    <span className="side-row-title">{f.name}</span>
                    {here ? <Check size={13} strokeWidth={2.25} aria-hidden /> : null}
                  </button>
                );
              })}
              <button
                type="button"
                className="popup-row"
                onClick={() => {
                  setNaming({ id: "", session: menu.id });
                  setMenu(null);
                }}
              >
                <span className="popup-icon">
                  <FolderPlus size={14} strokeWidth={2} />
                </span>
                <span>{tr(lang, "Nova pasta", "New folder")}</span>
              </button>
              {folderOf(folders, menu.id) ? (
              <button
                type="button"
                className="popup-row"
                onClick={() => {
                  setFolders(moveTo(folders, menu.id, null));
                  setMenu(null);
                }}
              >
                <span className="popup-icon">
                  <FolderMinus size={14} strokeWidth={2} />
                </span>
                <span>{tr(lang, "Tirar da pasta", "Take out of the folder")}</span>
              </button>
              ) : null}
            </>
          ) : (
            <>
          <button
            type="button"
            className="popup-row"
            onClick={() => {
              setRenaming({ id: menu.id, text: menu.title });
              setMenu(null);
            }}
          >
            <span className="popup-icon">
              <Pencil size={14} strokeWidth={2} />
            </span>
            <span>{translateText("Renomear", lang)}</span>
          </button>
          {props.onTogglePin ? (
            <button
              type="button"
              className="popup-row"
              onClick={() => {
                props.onTogglePin!(menu.id, !pinnedSet.has(menu.id));
                setMenu(null);
              }}
            >
              <span className="popup-icon">
                {pinnedSet.has(menu.id) ? (
                  <PinOff size={14} strokeWidth={2} />
                ) : (
                  <Pin size={14} strokeWidth={2} />
                )}
              </span>
              <span>
                {pinnedSet.has(menu.id)
                  ? translateText("Desafixar", lang)
                  : translateText("Fixar", lang)}
              </span>
            </button>
          ) : null}
          {props.onFolders ? (
            <button
              type="button"
              className="popup-row"
              onClick={() => setMenu({ ...menu, kind: "move" })}
            >
              <span className="popup-icon">
                <FolderInput size={14} strokeWidth={2} />
              </span>
              <span>{tr(lang, "Mover para pasta", "Move to folder")}</span>
            </button>
          ) : null}
          {props.onArchive ? (
            <button
              type="button"
              className="popup-row"
              onClick={() => {
                props.onArchive!(menu.id);
                setMenu(null);
              }}
            >
              <span className="popup-icon">
                <Archive size={14} strokeWidth={2} />
              </span>
              <span>{translateText("Arquivar", lang)}</span>
            </button>
          ) : null}
          {props.onDelete ? (
            <button
              type="button"
              className="popup-row danger"
              onClick={() => {
                props.onDelete!(menu.id);
                setMenu(null);
              }}
            >
              <span className="popup-icon">
                <Trash2 size={14} strokeWidth={2} />
              </span>
              <span>{translateText("Excluir", lang)}</span>
            </button>
          ) : null}
            </>
          )}
        </div>
      ) : null}

      {drag ? (
        <div className="side-ghost" style={{ left: drag.x + 12, top: drag.y + 8 }} aria-hidden>
          {drag.title}
        </div>
      ) : null}

      <div className="side-foot">
        <button
          className="list-row side-foot-row"
          onClick={props.onToggleMemory}
          title={
            props.memoryPaused
              ? tr(lang, "Retomar memória", "Resume memory")
              : tr(lang, "Pausar memória", "Pause memory")
          }
        >
          <Brain size={15} strokeWidth={1.75} />
          <span className="side-row-title">{tr(lang, "Memória", "Memory")}</span>
          <span className="side-state">
            <span className={"dot" + (props.memoryPaused ? " warn" : " ok")} />
            {props.memoryPaused
              ? tr(lang, "pausada", "paused")
              : tr(lang, "ativa", "active")}
          </span>
        </button>
        <div className="side-foot-bar">
          <button className="list-row side-foot-row" onClick={props.onSettings}>
            <Settings size={15} strokeWidth={1.75} />
            <span className="side-row-title">{tr(lang, "Ajustes", "Settings")}</span>
          </button>
          <button
            type="button"
            className="icon-btn side-foot-icon"
            onClick={props.onQuotas}
            title={tr(lang, "Cotas", "Quotas")}
            aria-label={tr(lang, "Cotas", "Quotas")}
          >
            <Gauge size={15} strokeWidth={1.75} />
          </button>
        </div>
      </div>
    </aside>
  );
});
