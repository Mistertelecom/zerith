import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Bell,
  Bot,
  Clock,
  Copy,
  Download,
  FileText,
  GitBranch,
  Activity,
  Globe,
  Hourglass,
  LayoutGrid,
  Maximize2,
  PanelRight,
  Play,
  Plus,
  Redo2,
  RefreshCw,
  Repeat,
  Save,
  Send,
  Server,
  Sliders,
  Sparkles,
  Terminal,
  Trash2,
  Undo2,
  Upload,
  Wand2,
  Webhook,
  Workflow as WorkflowIcon,
  X,
  ZoomIn,
  ZoomOut,
  type LucideIcon,
} from "lucide-react";
import {
  api,
  channelsApi,
  onWorkflowDone,
  onWorkflowEvent,
  onWorkflowsChanged,
  onServerEvent,
  onServerStatus,
  serversApi,
  workflowsApi,
  type AgentView,
  type ServerEntry,
  type ServerStatus,
  type ChannelConfig,
  type NodeEvent,
  type NodeKind,
  type Workflow,
  type WorkflowEdge,
  type WorkflowNode,
  type WorkflowRun,
} from "../lib/api";
import { tr, useLang, type Lang } from "../lib/i18n";
import { BOT_EMBLEMS, BotEmblem } from "./BotEmblem";
import { askConfirm } from "./ConfirmDialog";
import { agoText, ServerDot } from "./Servers";
import { AlertSettings, ChannelsModal, NodeInspector } from "./WorkflowInspector";
import "../styles/workflows.css";

const NODE_W = 222;
const NODE_META: Record<
  NodeKind,
  {
    pt: string;
    en: string;
    cat: "trigger" | "collect" | "logic" | "deliver";
    color: string;
    icon: LucideIcon;
    defaultCfg: () => Record<string, unknown>;
  }
> = {
  trigger_cron: {
    pt: "Agenda (Cron)",
    en: "Schedule (Cron)",
    cat: "trigger",
    color: "#fbbf24",
    icon: Clock,
    // No tz_offset_minutes: the scheduler follows the OS local offset (DST-aware) per tick.
    defaultCfg: () => ({ cron: "0 8 * * *" }),
  },
  trigger_manual: {
    pt: "Manual",
    en: "Manual Trigger",
    cat: "trigger",
    color: "#fbbf24",
    icon: Play,
    defaultCfg: () => ({}),
  },
  trigger_webhook: {
    pt: "Webhook HTTP",
    en: "HTTP Webhook",
    cat: "trigger",
    color: "#f59e0b",
    icon: Webhook,
    defaultCfg: () => ({ slug: "", secret: "" }),
  },
  shell: {
    pt: "Shell / Script",
    en: "Shell / Script",
    cat: "collect",
    color: "#34d399",
    icon: Terminal,
    defaultCfg: () => ({ command: "echo ok", timeout_secs: 30 }),
  },
  ssh_command: {
    pt: "SSH / NOC",
    en: "SSH / Network",
    cat: "collect",
    color: "#22d3ee",
    icon: Server,
    defaultCfg: () => ({ host: "", user: "root", port: 22, command: "uptime", timeout_secs: 30 }),
  },
  http_request: {
    pt: "HTTP / API",
    en: "HTTP / API",
    cat: "collect",
    color: "#38bdf8",
    icon: Globe,
    defaultCfg: () => ({
      method: "GET",
      url: "https://",
      headers: {},
      body: "",
      allow_error_status: true,
    }),
  },
  zabbix: {
    pt: "Zabbix",
    en: "Zabbix",
    cat: "collect",
    color: "#d40000",
    icon: Activity,
    defaultCfg: () => ({
      url: "https://",
      token_secret: "",
      auth_mode: "header",
      operation: "hosts_unavailable",
      groups: "",
      timeout_secs: 30,
      insecure_tls: false,
    }),
  },
  transform: {
    pt: "Transformar",
    en: "Transform",
    cat: "logic",
    color: "#a5b4fc",
    icon: Sliders,
    defaultCfg: () => ({ mode: "template", pattern: "", template: "{{prev}}" }),
  },
  condition: {
    pt: "Condição (If)",
    en: "Condition (If)",
    cat: "logic",
    color: "#fdba74",
    icon: GitBranch,
    defaultCfg: () => ({ mode: "not_empty", pattern: "" }),
  },
  ai_agent: {
    pt: "Agente IA",
    en: "AI Agent",
    cat: "logic",
    color: "#c4b5fd",
    icon: Bot,
    defaultCfg: () => ({
      bot_name: "",
      model: "",
      system: "Summarize concisely and highlight actionable issues.",
      prompt: "{{prev}}",
    }),
  },
  delay: {
    pt: "Aguardar (Delay)",
    en: "Delay",
    cat: "logic",
    color: "#94a3b8",
    icon: Hourglass,
    defaultCfg: () => ({ seconds: 5 }),
  },
  loop: {
    pt: "Loop / ForEach",
    en: "Loop / ForEach",
    cat: "logic",
    color: "#60a5fa",
    icon: Repeat,
    defaultCfg: () => ({ mode: "template", items: "", template: "{{item}}", separator: "\n" }),
  },
  notify_channel: {
    pt: "Notificar Canal",
    en: "Notify Channel",
    cat: "deliver",
    color: "#2dd4bf",
    icon: Bell,
    defaultCfg: () => ({ channel_id: "", target: "", message: "{{prev}}" }),
  },
  save_file: {
    pt: "Salvar Arquivo",
    en: "Save File",
    cat: "deliver",
    color: "#cbd5e1",
    icon: FileText,
    defaultCfg: () => ({ path: "reports/report-{{date}}.md", append: false }),
  },
};

const NODE_CATEGORIES: { cat: "trigger" | "collect" | "logic" | "deliver"; pt: string; en: string; kinds: NodeKind[] }[] = [
  { cat: "trigger", pt: "Gatilhos", en: "Triggers", kinds: ["trigger_cron", "trigger_manual", "trigger_webhook"] },
  { cat: "collect", pt: "Coleta & Ação", en: "Collect & Act", kinds: ["shell", "ssh_command", "http_request", "zabbix"] },
  { cat: "logic", pt: "IA & Lógica", en: "AI & Logic", kinds: ["ai_agent", "condition", "transform", "loop", "delay"] },
  { cat: "deliver", pt: "Entrega", en: "Delivery", kinds: ["notify_channel", "save_file"] },
];

const NODE_KINDS: NodeKind[] = [
  "trigger_cron",
  "trigger_manual",
  "trigger_webhook",
  "shell",
  "ssh_command",
  "http_request",
  "zabbix",
  "transform",
  "condition",
  "loop",
  "delay",
  "ai_agent",
  "notify_channel",
  "save_file",
];

function workflowScheduleLabel(wf: Workflow, lang: Lang): string {
  const cronNode = wf.nodes.find((n) => n.kind === "trigger_cron");
  if (!cronNode) return tr(lang, "Manual", "Manual");
  const cron = String(cronNode.config?.cron ?? "").trim();
  if (!cron) return "Cron";
  if (cron.startsWith("*/")) {
    const step = cron.split(/\s+/)[0]?.slice(2);
    return step ? `${step}m` : cron;
  }
  const mDaily = /^(\d{1,2})\s+(\d{1,2})\s+\*\s+\*\s+\*$/.exec(cron);
  if (mDaily) {
    return `${mDaily[2].padStart(2, "0")}:${mDaily[1].padStart(2, "0")}`;
  }
  return cron;
}

function nodeSubPreview(n: WorkflowNode, channels: ChannelConfig[]): string {
  const c = n.config ?? {};
  switch (n.kind) {
    case "trigger_cron":
      return String(c.cron ?? "0 8 * * *");
    case "trigger_manual":
      return "on-demand";
    case "trigger_webhook":
      return `/webhook/${String(c.slug || n.id)}`;
    case "delay":
      return `${Number(c.seconds ?? 5)}s`;
    case "loop":
      return `${String(c.mode ?? "template")} · foreach`;
    case "shell":
      return String(c.command ?? "");
    case "ssh_command":
      return `${String(c.user ?? "root")}@${String(c.host ?? "host")}: ${String(c.command ?? "")}`;
    case "http_request":
      return `${String(c.method ?? "GET")} ${String(c.url ?? "")}`;
    case "zabbix":
      return `${String(c.operation ?? "problems")} · ${String(c.url ?? "")}`;
    case "transform":
      return `${String(c.mode ?? "template")} ${String(c.pattern ?? "")}`.trim();
    case "condition":
      return `${String(c.mode ?? "not_empty")} ${String(c.pattern ?? "")}`.trim();
    case "ai_agent": {
      const base = c.bot_name ? `@${String(c.bot_name)}` : String(c.model || "default model");
      return c.use_tools ? `${base} · ⚡ loop` : base;
    }
    case "notify_channel": {
      const ch = channels.find((x) => x.id === c.channel_id);
      return ch ? `${ch.name}${c.target ? " → " + String(c.target) : ""}` : "select channel";
    }
    case "save_file":
      return String(c.path ?? "report.md");
  }
}

function cubicPath(x1: number, y1: number, x2: number, y2: number): string {
  const dx = Math.max(58, Math.abs(x2 - x1) * 0.45);
  return `M ${x1} ${y1} C ${x1 + dx} ${y1}, ${x2 - dx} ${y2}, ${x2} ${y2}`;
}

function autoArrange(wf: Workflow): Workflow {
  const indeg = new Map<string, number>();
  const adj = new Map<string, string[]>();
  for (const n of wf.nodes) indeg.set(n.id, 0);
  for (const e of wf.edges) {
    if (indeg.has(e.from) && indeg.has(e.to)) {
      adj.set(e.from, [...(adj.get(e.from) ?? []), e.to]);
      indeg.set(e.to, (indeg.get(e.to) ?? 0) + 1);
    }
  }
  const depth = new Map<string, number>();
  const q: string[] = [];
  for (const [id, d] of indeg.entries()) {
    if (d === 0) {
      q.push(id);
      depth.set(id, 0);
    }
  }
  while (q.length > 0) {
    const u = q.shift()!;
    const d = depth.get(u) ?? 0;
    for (const v of adj.get(u) ?? []) {
      if ((depth.get(v) ?? 0) < d + 1) depth.set(v, d + 1);
      const next = (indeg.get(v) ?? 1) - 1;
      indeg.set(v, next);
      if (next === 0) q.push(v);
    }
  }
  const colCounts = new Map<number, number>();
  const nodes = wf.nodes.map((n) => {
    const col = depth.get(n.id) ?? 0;
    const row = colCounts.get(col) ?? 0;
    colCounts.set(col, row + 1);
    return { ...n, x: 40 + col * 280, y: 120 + row * 150 };
  });
  return { ...wf, nodes };
}

export function WorkflowsStudio(props: {
  models: { value: string; label: string }[];
  onClose: () => void;
  inline?: boolean;
  onDirtyChange?: (dirty: boolean) => void;
}) {
  const lang = useLang();
  const [workflows, setWorkflows] = useState<Workflow[]>([]);
  const [channels, setChannels] = useState<ChannelConfig[]>([]);
  const [agents, setAgents] = useState<AgentView[]>([]);
  const [webhookBase, setWebhookBase] = useState("http://127.0.0.1:47891/webhook/");
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [draft, setDraft] = useState<Workflow | null>(null);
  const [dirty, setDirty] = useState(false);
  const onDirtyChangeRef = useRef(props.onDirtyChange);
  onDirtyChangeRef.current = props.onDirtyChange;
  useEffect(() => {
    onDirtyChangeRef.current?.(dirty);
  }, [dirty]);
  useEffect(() => () => onDirtyChangeRef.current?.(false), []);
  const lastTextPatchRef = useRef<{ key: string; at: number } | null>(null);
  const pastRef = useRef<Workflow[]>([]);
  const futureRef = useRef<Workflow[]>([]);
  const [histLen, setHistLen] = useState({ undo: 0, redo: 0 });
  const importRef = useRef<HTMLInputElement>(null);
  const [selectedNodeId, setSelectedNodeId] = useState<string | null>(null);
  const [inspOpen, setInspOpen] = useState(true);
  const [inspTab, setInspTab] = useState<"insp" | "runs">("insp");
  const [runs, setRuns] = useState<WorkflowRun[]>([]);
  const [liveNodes, setLiveNodes] = useState<Record<string, NodeEvent>>({});
  const [connectingFrom, setConnectingFrom] = useState<{
    id: string;
    branch?: string;
    x: number;
    y: number;
  } | null>(null);
  const [mouseWorld, setMouseWorld] = useState<{ x: number; y: number } | null>(null);
  const [quickMenuNode, setQuickMenuNode] = useState<{ id: string; branch?: string } | null>(null);
  const [addMenuOpen, setAddMenuOpen] = useState(false);
  const [emblemMenuOpen, setEmblemMenuOpen] = useState(false);

  const [zoom, setZoom] = useState(0.95);
  const [pan, setPan] = useState<{ x: number; y: number }>({ x: 24, y: 24 });
  const [isPanning, setIsPanning] = useState(false);
  const viewportRef = useRef<HTMLDivElement>(null);

  const [aiPrompt, setAiPrompt] = useState("");
  const [aiBusy, setAiBusy] = useState(false);
  const [runningId, setRunningId] = useState<string | null>(null);
  const [banner, setBanner] = useState<{ text: string; tone: "ok" | "err" | "" } | null>(null);
  const [channelsOpen, setChannelsOpen] = useState(false);
  const [templatesOpen, setTemplatesOpen] = useState(false);
  const [templates, setTemplates] = useState<Workflow[]>([]);
  const [templateErr, setTemplateErr] = useState<string | null>(null);
  const [nodeTestInput, setNodeTestInput] = useState("");
  const [nodeTestOutput, setNodeTestOutput] = useState<string | null>(null);
  const [nodeTestBusy, setNodeTestBusy] = useState(false);
  const [servers, setServers] = useState<ServerEntry[]>([]);
  // 409 do servidor: a versão dele, para recarregar ou sobrescrever.
  const [conflict, setConflict] = useState<Workflow | null>(null);
  // Trocou "Executar em": servidor de onde remover depois de salvar, ou
  // manter uma cópia local ao mandar para um servidor.
  const moveRef = useRef<{ removeFrom?: string; keepLocal?: boolean }>({});

  const loadedIdRef = useRef<string | null>(null);
  const selectedIdRef = useRef(selectedId);
  selectedIdRef.current = selectedId;
  const selectedNodeIdRef = useRef(selectedNodeId);
  selectedNodeIdRef.current = selectedNodeId;
  const langRef = useRef(lang);
  langRef.current = lang;
  const zoomRef = useRef(zoom);
  zoomRef.current = zoom;
  const panRef = useRef(pan);
  panRef.current = pan;
  const dragUndoPushedRef = useRef(false);
  const beforeDragDraftRef = useRef<Workflow | null>(null);

  const dragNodeRef = useRef<{
    id: string;
    startX: number;
    startY: number;
    origX: number;
    origY: number;
  } | null>(null);

  const dragPanRef = useRef<{
    startX: number;
    startY: number;
    origPanX: number;
    origPanY: number;
  } | null>(null);

  const resetPointerDrag = useCallback(() => {
    dragNodeRef.current = null;
    dragPanRef.current = null;
    dragUndoPushedRef.current = false;
    beforeDragDraftRef.current = null;
    setIsPanning(false);
  }, []);

  const fitToView = useCallback((wf: Workflow | null) => {
    const vp = viewportRef.current;
    if (!wf || !wf.nodes.length || !vp) {
      setZoom(0.95);
      setPan({ x: 24, y: 24 });
      return;
    }
    const rect = vp.getBoundingClientRect();
    if (!rect.width || !rect.height) return;
    let minX = Infinity;
    let minY = Infinity;
    let maxX = -Infinity;
    let maxY = -Infinity;
    for (const n of wf.nodes) {
      minX = Math.min(minX, n.x);
      minY = Math.min(minY, n.y);
      maxX = Math.max(maxX, n.x + NODE_W);
      maxY = Math.max(maxY, n.y + 100);
    }
    const contentW = Math.max(300, maxX - minX);
    const contentH = Math.max(200, maxY - minY);
    const pad = 64;
    const z = Math.max(
      0.45,
      Math.min(1.05, Math.min((rect.width - pad * 2) / contentW, (rect.height - pad * 2) / contentH)),
    );
    const cx = (rect.width - contentW * z) / 2 - minX * z;
    const cy = (rect.height - contentH * z) / 2 - minY * z;
    setZoom(Number(z.toFixed(2)));
    setPan({ x: Math.round(cx), y: Math.round(cy) });
  }, []);

  const loadAll = useCallback(async (keepSelection = true) => {
    try {
      const [wfs, chs, ags, srvs] = await Promise.all([
        workflowsApi.list(),
        channelsApi.list(),
        api.agentsList().catch(() => [] as AgentView[]),
        serversApi.list().catch(() => [] as ServerEntry[]),
      ]);
      setWorkflows(wfs);
      setServers(srvs);
      setChannels(chs);
      setAgents(ags.filter((a) => !a.disabled));
      setSelectedId((prev) => {
        if (keepSelection && prev && wfs.some((w) => w.id === prev)) return prev;
        return wfs[0]?.id ?? null;
      });
    } catch (e) {
      setBanner({ text: String(e), tone: "err" });
    }
  }, []);

  useEffect(() => {
    void loadAll(false);
    void workflowsApi.webhookBaseUrl().then(setWebhookBase).catch(() => undefined);
  }, [loadAll]);

  useEffect(() => {
    if (!selectedId) {
      loadedIdRef.current = null;
      setDraft(null);
      setRuns([]);
      return;
    }
    const found = workflows.find((w) => w.id === selectedId);
    if (found && loadedIdRef.current !== selectedId) {
      loadedIdRef.current = selectedId;
      const cloned = structuredClone(found);
      setDraft(cloned);
      pastRef.current = [];
      futureRef.current = [];
      setHistLen({ undo: 0, redo: 0 });
      setSelectedNodeId((prev) =>
        prev && found.nodes.some((n) => n.id === prev) ? prev : found.nodes[0]?.id ?? null,
      );
      requestAnimationFrame(() => fitToView(cloned));
    }
  }, [selectedId, workflows, fitToView]);

  // Servidores: status (bolinha, falhas seguidas, próxima execução) e a lista
  // de lá (última execução, ativo) dos que têm workflows remotos.
  const [srvStatus, setSrvStatus] = useState<Record<string, ServerStatus>>({});
  const [remoteWfs, setRemoteWfs] = useState<Record<string, Workflow>>({});
  const workflowsRef = useRef(workflows);
  workflowsRef.current = workflows;
  const remoteIds = useMemo(
    () => [...new Set(workflows.map((w) => w.run_on).filter((s): s is string => Boolean(s)))].join(","),
    [workflows],
  );
  const refreshRemote = useCallback(async () => {
    const ids = remoteIds ? remoteIds.split(",") : [];
    await Promise.all(
      ids.map(async (sid) => {
        await serversApi
          .health(sid)
          .then((st) => setSrvStatus((m) => ({ ...m, [sid]: st })))
          .catch(() => undefined);
        await serversApi
          .workflows(sid)
          .then((list) =>
            setRemoteWfs((m) => {
              const next = { ...m };
              list.forEach((w) => (next[`${sid}/${w.id}`] = w));
              return next;
            }),
          )
          .catch(() => undefined);
      }),
    );
  }, [remoteIds]);
  useEffect(() => {
    void serversApi
      .status()
      .then((l) => setSrvStatus(Object.fromEntries(l.map((s) => [s.id, s]))))
      .catch(() => undefined);
    void refreshRemote();
  }, [refreshRemote]);

  const fetchRuns = useCallback((id: string) => {
    const sid = workflowsRef.current.find((w) => w.id === id)?.run_on;
    return sid ? serversApi.runs(sid, id, 25) : workflowsApi.runs(id, 25);
  }, []);

  useEffect(() => {
    if (!selectedId) return;
    let live = true;
    void fetchRuns(selectedId)
      .then((r) => {
        if (live) setRuns(r);
      })
      .catch((e) => {
        if (live) {
          setRuns([]);
          setBanner({ text: String(e), tone: "err" });
        }
      });
    return () => {
      live = false;
    };
  }, [selectedId, fetchRuns]);

  // SSE dos servidores (reemitido pelo backend): nós ao vivo e fim de execução.
  useEffect(() => {
    let cancelled = false;
    let offEv = () => {};
    let offSt = () => {};
    void onServerEvent((ev) => {
      if (cancelled) return;
      const wfId = String(ev.data.workflow_id ?? "");
      if (ev.event === "node" && wfId === selectedIdRef.current) {
        const ne = ev.data as unknown as NodeEvent;
        setLiveNodes((prev) => ({ ...prev, [ne.node_id]: ne }));
      }
      if (ev.event === "run_finished") {
        setRunningId((cur) => (cur === wfId ? null : cur));
        void refreshRemote();
        if (wfId === selectedIdRef.current) {
          void fetchRuns(wfId)
            .then((r) => {
              if (!cancelled && wfId === selectedIdRef.current) setRuns(r);
            })
            .catch(() => undefined);
          const ok = ev.data.status === "ok";
          setBanner({
            text: ok
              ? tr(langRef.current, "Execução no servidor concluída", "Server run completed")
              : String(ev.data.summary ?? "erro"),
            tone: ok ? "ok" : "err",
          });
        }
      }
    }).then((fn) => {
      if (cancelled) fn();
      else offEv = fn;
    });
    void onServerStatus((st) => {
      if (!cancelled) setSrvStatus((m) => ({ ...m, [st.id]: st }));
    }).then((fn) => {
      if (cancelled) fn();
      else offSt = fn;
    });
    return () => {
      cancelled = true;
      offEv();
      offSt();
    };
  }, [refreshRemote, fetchRuns]);

  useEffect(() => {
    setNodeTestOutput(null);
  }, [selectedId, selectedNodeId]);

  useEffect(() => {
    let cancelled = false;
    let offEv = () => {};
    let offDone = () => {};
    let offChanged = () => {};
    void onWorkflowEvent((ev) => {
      if (cancelled) return;
      if (ev.workflow_id !== selectedIdRef.current) return;
      setLiveNodes((prev) => ({ ...prev, [ev.node_id]: ev }));
    }).then((fn) => {
      if (cancelled) fn();
      else offEv = fn;
    });
    void onWorkflowDone((run) => {
      if (cancelled) return;
      setRunningId((cur) => (cur === run.workflow_id ? null : cur));
      void loadAll(true);
      if (run.workflow_id === selectedIdRef.current) {
        void fetchRuns(run.workflow_id)
          .then((r) => {
            if (!cancelled && run.workflow_id === selectedIdRef.current) setRuns(r);
          })
          .catch(() => undefined);
      }
      setBanner({
        text: run.status === "ok" ? tr(langRef.current, "Execução concluída", "Run completed") : run.summary,
        tone: run.status === "ok" ? "ok" : "err",
      });
    }).then((fn) => {
      if (cancelled) fn();
      else offDone = fn;
    });
    void onWorkflowsChanged(() => {
      if (cancelled) return;
      void loadAll(true);
    }).then((fn) => {
      if (cancelled) fn();
      else offChanged = fn;
    });
    return () => {
      cancelled = true;
      offEv();
      offDone();
      offChanged();
    };
  }, [loadAll, fetchRuns]);

  const handleUndo = useCallback(() => {
    const prev = pastRef.current.pop();
    if (!prev || !draft) return;
    futureRef.current.push(structuredClone(draft));
    setDraft(prev);
    setDirty(true);
    setHistLen({ undo: pastRef.current.length, redo: futureRef.current.length });
  }, [draft]);

  const handleRedo = useCallback(() => {
    const next = futureRef.current.pop();
    if (!next || !draft) return;
    pastRef.current.push(structuredClone(draft));
    setDraft(next);
    setDirty(true);
    setHistLen({ undo: pastRef.current.length, redo: futureRef.current.length });
  }, [draft]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const tag = (e.target as HTMLElement | null)?.tagName;
      const inInput = tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT";
      if (!inInput && (e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "z") {
        e.preventDefault();
        if (e.shiftKey) handleRedo();
        else handleUndo();
        return;
      }
      if (!inInput && (e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "y") {
        e.preventDefault();
        handleRedo();
        return;
      }
      if (e.key === "Escape") {
        if (connectingFrom) setConnectingFrom(null);
        else if (addMenuOpen) setAddMenuOpen(false);
        else if (emblemMenuOpen) setEmblemMenuOpen(false);
        else if (!props.inline && !channelsOpen && !templatesOpen) props.onClose();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [
    props,
    channelsOpen,
    templatesOpen,
    connectingFrom,
    addMenuOpen,
    emblemMenuOpen,
    handleUndo,
    handleRedo,
  ]);

  const selectedNode = useMemo(
    () => draft?.nodes.find((n) => n.id === selectedNodeId) ?? null,
    [draft, selectedNodeId],
  );

  // recordHistory as string = coalesce key: consecutive text edits to the same
  // field within 800ms share one undo step.
  const patchDraft = (fn: (w: Workflow) => Workflow, recordHistory: boolean | string = true) => {
    let snapshot = recordHistory !== false;
    if (typeof recordHistory === "string") {
      const now = Date.now();
      const last = lastTextPatchRef.current;
      if (last && last.key === recordHistory && now - last.at < 800) snapshot = false;
      lastTextPatchRef.current = { key: recordHistory, at: now };
    } else {
      lastTextPatchRef.current = null;
    }
    setDraft((prev) => {
      if (!prev) return prev;
      if (snapshot) {
        pastRef.current = [...pastRef.current.slice(-39), structuredClone(prev)];
        futureRef.current = [];
        setHistLen({ undo: pastRef.current.length, redo: 0 });
      }
      return fn(prev);
    });
    setDirty(true);
  };

  const handleExportJson = () => {
    if (!draft) return;
    const blob = new Blob([JSON.stringify(draft, null, 2)], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `${draft.name.toLowerCase().replace(/[^a-z0-9_-]+/g, "-") || draft.id}.workflow.json`;
    a.click();
    URL.revokeObjectURL(url);
  };

  const handleImportJson = async (file: File) => {
    try {
      const text = await file.text();
      const parsed = JSON.parse(text) as Partial<Workflow>;
      if (!parsed || typeof parsed !== "object" || !Array.isArray(parsed.nodes)) {
        setBanner({ text: tr(lang, "JSON inválido de workflow.", "Invalid workflow JSON."), tone: "err" });
        return;
      }
      const validNodes = parsed.nodes.every(
        (n): n is WorkflowNode =>
          Boolean(n) &&
          typeof n === "object" &&
          typeof n.id === "string" &&
          n.id.length > 0 &&
          typeof n.kind === "string" &&
          Object.prototype.hasOwnProperty.call(NODE_META, n.kind) &&
          typeof n.x === "number" &&
          Number.isFinite(n.x) &&
          typeof n.y === "number" &&
          Number.isFinite(n.y),
      );
      if (!validNodes) {
        setBanner({
          text: tr(
            lang,
            "JSON inválido: todos os blocos precisam ter id, tipo válido e posições numéricas.",
            "Invalid workflow JSON: every node must have a string id, valid kind, and finite numeric x/y.",
          ),
          tone: "err",
        });
        return;
      }
      const normalizedNodes: WorkflowNode[] = parsed.nodes.map((n) => ({
        id: n.id,
        kind: n.kind,
        label:
          typeof n.label === "string" && n.label
            ? n.label
            : lang === "pt-BR"
              ? NODE_META[n.kind].pt
              : NODE_META[n.kind].en,
        x: n.x,
        y: n.y,
        config: n.config && typeof n.config === "object" ? n.config : NODE_META[n.kind].defaultCfg(),
      }));
      const validEdges = Array.isArray(parsed.edges)
        ? parsed.edges.filter(
            (e): e is WorkflowEdge =>
              Boolean(e) &&
              typeof e === "object" &&
              typeof e.id === "string" &&
              typeof e.from === "string" &&
              typeof e.to === "string",
          )
        : [];
      const now = Date.now();
      const fresh: Workflow = {
        id: `wf-${now}`,
        name: String(parsed.name || file.name.replace(/\.json$/i, "")),
        description: String(parsed.description || ""),
        icon: String(parsed.icon || "workflow"),
        enabled: false,
        bot_name: parsed.bot_name ?? null,
        nodes: normalizedNodes,
        edges: validEdges,
        created_at_ms: now,
        updated_at_ms: now,
        last_run_at_ms: null,
        last_status: null,
      };
      const saved = await workflowsApi.save(fresh);
      setDirty(false);
      await loadAll(false);
      setSelectedId(saved.id);
      setBanner({ text: tr(lang, "Workflow importado!", "Workflow imported!"), tone: "ok" });
    } catch (err) {
      setBanner({ text: String(err), tone: "err" });
    }
  };

  const serverName = (id?: string | null) =>
    servers.find((s) => s.id === id)?.name ?? id ?? tr(lang, "este PC", "this PC");

  /** Depois de gravar: tira do servidor antigo e/ou deixa a cópia local. */
  const finishMove = async (saved: Workflow) => {
    const move = moveRef.current;
    moveRef.current = {};
    if (move.removeFrom) {
      await serversApi.deleteWorkflow(move.removeFrom, saved.id).catch((e) =>
        setBanner({
          text: `${tr(lang, "Não removi do servidor", "Not removed from server")}: ${String(e)}`,
          tone: "err",
        }),
      );
    }
    if (move.keepLocal) {
      const now = Date.now();
      await workflowsApi.save({
        ...structuredClone(saved),
        id: `wf-${now}`,
        name: `${saved.name} (${tr(lang, "este PC", "this PC")})`,
        run_on: null,
        created_at_ms: now,
        updated_at_ms: now,
      });
    }
  };

  const afterSave = async (saved: Workflow) => {
    await finishMove(saved);
    setDirty(false);
    setConflict(null);
    setDraft(structuredClone(saved));
    await loadAll(true);
    setBanner({
      text: saved.run_on
        ? tr(lang, `Salvo e enviado para ${serverName(saved.run_on)}`, `Saved and sent to ${serverName(saved.run_on)}`)
        : tr(lang, "Workflow salvo", "Workflow saved"),
      tone: "ok",
    });
    return saved;
  };

  /** `base`: sobrescrever a versão do servidor depois de um 409. */
  const handleSave = async (base?: number): Promise<Workflow | null> => {
    if (!draft) return null;
    try {
      if (!draft.run_on) return await afterSave(await workflowsApi.save(draft));
      const r = await serversApi.pushWorkflow(draft, base);
      if (r.kind === "conflict") {
        setConflict(r.workflow);
        return null;
      }
      return await afterSave(r.workflow);
    } catch (e) {
      setBanner({ text: String(e), tone: "err" });
      return null;
    }
  };

  const reloadFromServer = async () => {
    if (!draft?.run_on) return;
    try {
      const wf = await serversApi.pullWorkflow(draft.run_on, draft.id);
      setConflict(null);
      setDirty(false);
      setDraft(structuredClone(wf));
      await loadAll(true);
      setBanner({ text: tr(lang, "Recarregado do servidor", "Reloaded from server"), tone: "ok" });
    } catch (e) {
      setBanner({ text: String(e), tone: "err" });
    }
  };

  const changeRunOn = async (next: string | null) => {
    if (!draft || (draft.run_on ?? null) === next) return;
    const from = draft.run_on ?? null;
    // Só pergunta quando a origem já tem o workflow salvo.
    const savedHere = workflows.find((w) => w.id === draft.id);
    moveRef.current = {};
    if (savedHere && (savedHere.run_on ?? null) === from) {
      if (from) {
        const ok = await askConfirm({
          title: tr(lang, "Mover workflow", "Move workflow"),
          message: tr(
            lang,
            `Remover de ${serverName(from)} ao salvar? (Cancelar = deixa a cópia lá)`,
            `Remove from ${serverName(from)} on save? (Cancel = leave it there)`,
          ),
          confirmLabel: tr(lang, "Remover ao salvar", "Remove on save"),
          danger: true,
        });
        if (ok) moveRef.current.removeFrom = from;
      } else {
        const ok = await askConfirm({
          title: tr(lang, "Mover para servidor", "Move to server"),
          message: tr(
            lang,
            "Parar de rodar neste PC ao salvar? (Cancelar = mantém uma cópia rodando aqui também)",
            "Stop running it on this PC on save? (Cancel = keep a local copy too)",
          ),
          confirmLabel: tr(lang, "Parar neste PC", "Stop on this PC"),
        });
        if (!ok) moveRef.current.keepLocal = true;
      }
    }
    patchDraft((w) => ({ ...w, run_on: next }));
  };

  const handleRunNow = async () => {
    if (!draft) return;
    const saved = dirty ? await handleSave() : draft;
    if (!saved) return;
    setLiveNodes({});
    setRunningId(saved.id);
    setBanner({ text: tr(lang, "Executando fluxo...", "Running workflow..."), tone: "" });
    try {
      // No servidor: o fim chega por `server:event` (run_finished).
      if (saved.run_on) await serversApi.run(saved.run_on, saved.id);
      else await workflowsApi.runNow(saved.id);
    } catch (e) {
      setRunningId(null);
      setBanner({ text: String(e), tone: "err" });
    }
  };

  const handleCreateNew = async () => {
    const now = Date.now();
    const fresh: Workflow = {
      id: `wf-${now}`,
      name: tr(lang, "Nova Automação", "New Automation"),
      description: "",
      icon: "rocket",
      enabled: false,
      nodes: [
        {
          id: "n1",
          kind: "trigger_cron",
          label: tr(lang, "Todo dia 08:00", "Daily at 08:00"),
          x: 60,
          y: 140,
          config: NODE_META.trigger_cron.defaultCfg(),
        },
        {
          id: "n2",
          kind: "shell",
          label: tr(lang, "Coletar dados", "Collect data"),
          x: 350,
          y: 140,
          config: NODE_META.shell.defaultCfg(),
        },
      ],
      edges: [{ id: "e1", from: "n1", to: "n2", branch: null }],
      created_at_ms: now,
      updated_at_ms: now,
    };
    try {
      const saved = await workflowsApi.save(fresh);
      setDirty(false);
      await loadAll(false);
      setSelectedId(saved.id);
    } catch (e) {
      setBanner({ text: String(e), tone: "err" });
    }
  };

  const handleGenerateAi = async () => {
    const q = aiPrompt.trim();
    if (!q || aiBusy) return;
    setAiBusy(true);
    setBanner({
      text: tr(lang, "IA construindo seu workflow...", "AI is designing your workflow..."),
      tone: "",
    });
    try {
      const wf = await workflowsApi.generateFromPrompt(q);
      setAiPrompt("");
      setDirty(false);
      await loadAll(false);
      setSelectedId(wf.id);
      setBanner({
        text: tr(
          lang,
          "Workflow criado pela IA! Revise os blocos e ative.",
          "Workflow created by AI! Review blocks and activate.",
        ),
        tone: "ok",
      });
    } catch (e) {
      setBanner({ text: String(e), tone: "err" });
    } finally {
      setAiBusy(false);
    }
  };

  const addStandaloneNode = (kind: NodeKind) => {
    if (!draft) return;
    const id = `n${Date.now().toString(36).slice(-4)}`;
    const tail = draft.nodes[draft.nodes.length - 1];
    const x = tail ? tail.x + 280 : 80;
    const y = tail ? tail.y : 140;
    const meta = NODE_META[kind];
    const node: WorkflowNode = {
      id,
      kind,
      label: lang === "pt-BR" ? meta.pt : meta.en,
      x,
      y,
      config: meta.defaultCfg(),
    };
    patchDraft((w) => ({ ...w, nodes: [...w.nodes, node] }));
    setSelectedNodeId(id);
    setInspOpen(true);
    setAddMenuOpen(false);
  };

  const duplicateNode = (src: WorkflowNode) => {
    const id = `n${Date.now().toString(36).slice(-4)}`;
    const clone: WorkflowNode = {
      ...structuredClone(src),
      id,
      label: `${src.label} (cópia)`,
      x: src.x + 40,
      y: src.y + 125,
    };
    patchDraft((w) => ({ ...w, nodes: [...w.nodes, clone] }));
    setSelectedNodeId(id);
  };

  const quickAddChild = (parentId: string, kind: NodeKind, branch?: string) => {
    if (!draft) return;
    const parent = draft.nodes.find((n) => n.id === parentId);
    if (!parent) return;
    const id = `n${Date.now().toString(36).slice(-4)}`;
    const siblings = draft.edges.filter((e) => e.from === parentId).length;
    const meta = NODE_META[kind];
    const node: WorkflowNode = {
      id,
      kind,
      label: lang === "pt-BR" ? meta.pt : meta.en,
      x: parent.x + 280,
      y: parent.y + (branch === "false" ? 135 : siblings * 115),
      config: meta.defaultCfg(),
    };
    const edge: WorkflowEdge = {
      id: `e${Date.now().toString(36).slice(-4)}`,
      from: parentId,
      to: id,
      branch: branch ?? null,
    };
    patchDraft((w) => ({
      ...w,
      nodes: [...w.nodes, node],
      edges: [...w.edges, edge],
    }));
    setSelectedNodeId(id);
    setInspOpen(true);
    setQuickMenuNode(null);
  };

  const deleteNode = (nodeId: string) => {
    patchDraft((w) => ({
      ...w,
      nodes: w.nodes.filter((n) => n.id !== nodeId),
      edges: w.edges.filter((e) => e.from !== nodeId && e.to !== nodeId),
    }));
    if (selectedNodeId === nodeId) setSelectedNodeId(null);
  };

  const connectEdge = (toId: string) => {
    if (!connectingFrom || connectingFrom.id === toId) {
      setConnectingFrom(null);
      return;
    }
    const exists = draft?.edges.some(
      (e) =>
        e.from === connectingFrom.id &&
        e.to === toId &&
        (e.branch ?? null) === (connectingFrom.branch ?? null),
    );
    if (!exists) {
      const edge: WorkflowEdge = {
        id: `e${Date.now().toString(36).slice(-5)}`,
        from: connectingFrom.id,
        to: toId,
        branch: connectingFrom.branch ?? null,
      };
      patchDraft((w) => ({ ...w, edges: [...w.edges, edge] }));
    }
    setConnectingFrom(null);
  };

  const openTemplates = async () => {
    setTemplateErr(null);
    try {
      const t = await workflowsApi.templates();
      setTemplates(t);
      setTemplatesOpen(true);
    } catch (e) {
      setBanner({ text: String(e), tone: "err" });
    }
  };

  const instantiateTemplate = async (tpl: Workflow) => {
    setTemplateErr(null);
    const now = Date.now();
    const copy: Workflow = {
      ...structuredClone(tpl),
      id: `wf-${now}`,
      created_at_ms: now,
      updated_at_ms: now,
      enabled: false,
      last_run_at_ms: null,
      last_status: null,
    };
    try {
      const saved = await workflowsApi.save(copy);
      setTemplatesOpen(false);
      setDirty(false);
      await loadAll(false);
      setSelectedId(saved.id);
    } catch (e) {
      const msg = String(e);
      setTemplateErr(msg);
      setBanner({ text: msg, tone: "err" });
    }
  };

  const runSingleNodeTest = async (targetNode?: WorkflowNode) => {
    const nodeToTest = targetNode ?? selectedNode;
    if (!nodeToTest || nodeTestBusy) return;
    const wfId = selectedId;
    selectedNodeIdRef.current = nodeToTest.id;
    setSelectedNodeId(nodeToTest.id);
    setInspOpen(true);
    setInspTab("insp");
    setNodeTestBusy(true);
    setNodeTestOutput(null);
    try {
      const out = await workflowsApi.testNode(nodeToTest, nodeTestInput);
      if (selectedIdRef.current === wfId && selectedNodeIdRef.current === nodeToTest.id) {
        setNodeTestOutput(out || "(sem saída)");
      }
    } catch (e) {
      if (selectedIdRef.current === wfId && selectedNodeIdRef.current === nodeToTest.id) {
        setNodeTestOutput(`Erro: ${String(e)}`);
      }
    } finally {
      setNodeTestBusy(false);
    }
  };

  useEffect(() => {
    const vp = viewportRef.current;
    if (!vp) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const rect = vp.getBoundingClientRect();
      const mx = e.clientX - rect.left;
      const my = e.clientY - rect.top;
      const curZoom = zoomRef.current;
      const curPan = panRef.current;
      const factor = e.deltaY < 0 ? 1.1 : 0.9;
      const nextZoom = Math.max(0.35, Math.min(1.8, +(curZoom * factor).toFixed(3)));
      const scaleRatio = nextZoom / curZoom;
      const nextPan = {
        x: mx - (mx - curPan.x) * scaleRatio,
        y: my - (my - curPan.y) * scaleRatio,
      };
      zoomRef.current = nextZoom;
      panRef.current = nextPan;
      setPan(nextPan);
      setZoom(nextZoom);
    };
    vp.addEventListener("wheel", onWheel, { passive: false });
    return () => vp.removeEventListener("wheel", onWheel);
  }, []);

  const zoomAtCenter = (nextZ: number) => {
    const vp = viewportRef.current;
    const clamped = Math.max(0.35, Math.min(1.8, +nextZ.toFixed(2)));
    if (!vp) {
      setZoom(clamped);
      return;
    }
    const rect = vp.getBoundingClientRect();
    const cx = rect.width / 2;
    const cy = rect.height / 2;
    const ratio = clamped / zoom;
    setPan({
      x: cx - (cx - pan.x) * ratio,
      y: cy - (cy - pan.y) * ratio,
    });
    setZoom(clamped);
  };

  // Minimap bounds computation
  const minimapData = useMemo(() => {
    if (!draft?.nodes.length) return null;
    let minX = Infinity;
    let minY = Infinity;
    let maxX = -Infinity;
    let maxY = -Infinity;
    for (const n of draft.nodes) {
      minX = Math.min(minX, n.x);
      minY = Math.min(minY, n.y);
      maxX = Math.max(maxX, n.x + NODE_W);
      maxY = Math.max(maxY, n.y + 100);
    }
    minX -= 80;
    minY -= 80;
    maxX += 80;
    maxY += 80;
    const w = Math.max(400, maxX - minX);
    const h = Math.max(250, maxY - minY);
    const scale = Math.min(156 / w, 94 / h);
    return { minX, minY, scale };
  }, [draft]);

  const studio = (
    <div
      className={
        "wf-studio" +
        (props.inline ? " inline" : "") +
        (!inspOpen ? " no-insp" : "")
      }
      role="dialog"
      aria-label={tr(lang, "Estúdio de Workflows", "Workflows Studio")}
      onMouseDown={(e) => e.stopPropagation()}
    >
      {/* Left Roster Rail (OpenMausBot style) */}
      <aside className="wf-rail">
        <div className="wf-rail-head">
          <div className="wf-rail-title">
            <WorkflowIcon size={16} strokeWidth={2} />
            <span>{tr(lang, "Automações", "Workflows")}</span>
          </div>
          <button
            type="button"
            className="btn btn-sm"
            onClick={() => void handleCreateNew()}
            title={tr(lang, "Criar novo fluxo", "Create new workflow")}
          >
            <Plus size={14} strokeWidth={2} />
          </button>
        </div>

        <div className="wf-rail-list">
          {workflows.map((local) => {
            // Remoto: status e ativo vêm do servidor (a cópia local é a de edição).
            const sid = local.run_on;
            const remote = sid ? remoteWfs[`${sid}/${local.id}`] : undefined;
            const w = remote ? { ...local, enabled: remote.enabled, last_status: remote.last_status, last_run_at_ms: remote.last_run_at_ms } : local;
            const st = sid ? srvStatus[sid] : undefined;
            const fails = st?.daemon?.consecutive_failures?.[w.id] ?? 0;
            const next = st?.daemon?.next_run?.workflow_id === w.id ? st.daemon.next_run.at_ms : null;
            const isRunning = runningId === w.id || w.last_status === "running";
            const status = isRunning
              ? "running"
              : w.last_status === "error" || fails > 0
                ? "error"
                : w.enabled
                  ? "on"
                  : "idle";
            const select = () => {
              const commitSelect = () => {
                setDirty(false);
                setLiveNodes({});
                setSelectedId(w.id);
              };
              if (!dirty) {
                commitSelect();
                return;
              }
              void askConfirm({
                title: tr(lang, "Alterações não salvas", "Unsaved changes"),
                message: tr(lang, "Descartar alterações não salvas?", "Discard unsaved changes?"),
                confirmLabel: tr(lang, "Descartar", "Discard"),
                danger: true,
              }).then((ok) => {
                if (ok) commitSelect();
              });
            };
            return (
              <div
                key={w.id}
                className={"wf-roster-card" + (selectedId === w.id ? " on" : "")}
                role="button"
                tabIndex={0}
                aria-pressed={selectedId === w.id}
                onClick={select}
                onKeyDown={(e) => {
                  if (e.target !== e.currentTarget) return;
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    select();
                  }
                }}
              >
                <BotEmblem icon={w.icon} size={34} status={status} />
                <div className="wf-roster-meta">
                  <span className="wf-roster-name">{w.name}</span>
                  <span className="wf-roster-sub">
                    <span>{workflowScheduleLabel(w, lang)}</span>
                    <span>· {w.nodes.length} {tr(lang, "nós", "nodes")}</span>
                  </span>
                  {sid ? (
                    <span className="wf-roster-sub wf-remote" data-remote={sid}>
                      <ServerDot status={st} />
                      <span>{serverName(sid)}</span>
                      {w.last_run_at_ms ? (
                        <span title={tr(lang, "Última execução", "Last run")}>
                          · {w.last_status ?? "?"} {agoText(w.last_run_at_ms)}
                        </span>
                      ) : null}
                      {fails > 0 ? (
                        <span className="wf-remote-bad">
                          · {fails} {tr(lang, fails === 1 ? "falha" : "falhas seguidas", fails === 1 ? "failure" : "failures in a row")}
                        </span>
                      ) : null}
                      {next ? (
                        <span title={tr(lang, "Próxima execução", "Next run")}>
                          · {tr(lang, "próx.", "next")} {new Date(next).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}
                        </span>
                      ) : null}
                    </span>
                  ) : null}
                </div>
                <input
                  type="checkbox"
                  className="wf-switch"
                  checked={w.enabled}
                  aria-label={
                    sid
                      ? tr(lang, "Pausar/ativar no servidor", "Pause/enable on server")
                      : tr(lang, "Ativar workflow", "Enable workflow")
                  }
                  onClick={(e) => e.stopPropagation()}
                  onChange={(e) => {
                    const next = e.target.checked;
                    const call = sid
                      ? serversApi.setEnabled(sid, w.id, next).then(() => refreshRemote())
                      : workflowsApi.toggle(w.id, next);
                    void call
                      .then(() => {
                        setDraft((prev) =>
                          prev && prev.id === w.id ? { ...prev, enabled: next } : prev,
                        );
                        return loadAll(true);
                      })
                      .catch((err) => setBanner({ text: String(err), tone: "err" }));
                  }}
                />
              </div>
            );
          })}
        </div>

        <div className="wf-rail-foot">
          <button type="button" className="btn btn-sm" onClick={() => void openTemplates()}>
            <LayoutGrid size={14} strokeWidth={2} />
            <span>{tr(lang, "Galeria de Templates", "Template Gallery")}</span>
          </button>
          <button type="button" className="btn btn-sm" onClick={() => setChannelsOpen(true)}>
            <Send size={14} strokeWidth={2} />
            <span>
              {tr(lang, "Canais", "Channels")} ({channels.length})
            </span>
          </button>
          <button
            type="button"
            className="btn btn-sm"
            onClick={() => importRef.current?.click()}
            title={tr(lang, "Importar workflow JSON", "Import workflow JSON")}
          >
            <Upload size={14} strokeWidth={2} />
            <span>{tr(lang, "Importar JSON", "Import JSON")}</span>
          </button>
          <input
            ref={importRef}
            type="file"
            accept=".json,application/json"
            style={{ display: "none" }}
            onChange={(e) => {
              const f = e.target.files?.[0];
              e.target.value = "";
              if (f) void handleImportJson(f);
            }}
          />
        </div>
      </aside>

      {/* Center Visual Studio */}
      <section className="wf-main">
        <div className="wf-topbar">
          {draft ? (
            <>
              <div style={{ position: "relative" }}>
                <button
                  type="button"
                  className="wf-emblem-btn"
                  title={tr(lang, "Trocar símbolo do workflow", "Change workflow emblem")}
                  onClick={() => setEmblemMenuOpen((v) => !v)}
                >
                  <BotEmblem
                    icon={draft.icon}
                    size={30}
                    status={runningId === draft.id ? "running" : draft.enabled ? "on" : "idle"}
                  />
                </button>
                {emblemMenuOpen ? (
                  <div className="wf-emblem-pop">
                    {BOT_EMBLEMS.map((em) => (
                      <button
                        key={em.id}
                        type="button"
                        className={"wf-emblem-choice" + (draft.icon === em.id ? " on" : "")}
                        title={em.label}
                        onClick={() => {
                          patchDraft((w) => ({ ...w, icon: em.id }));
                          setEmblemMenuOpen(false);
                        }}
                      >
                        <BotEmblem icon={em.id} size={34} />
                      </button>
                    ))}
                  </div>
                ) : null}
              </div>
              <input
                className="wf-name-input"
                value={draft.name}
                onChange={(e) => patchDraft((w) => ({ ...w, name: e.target.value }), "name")}
                aria-label={tr(lang, "Nome do workflow", "Workflow name")}
              />
              <select
                className="wf-bot-select"
                value={draft.bot_name ?? ""}
                onChange={(e) =>
                  patchDraft((w) => ({
                    ...w,
                    bot_name: e.target.value ? e.target.value : null,
                  }))
                }
                title={tr(
                  lang,
                  "Bot responsável: recebe resumos automáticos no chat e aparece na página do bot",
                  "Owning bot: receives automatic run reports in chat and links on the bot screen",
                )}
              >
                <option value="">{tr(lang, "Sem bot vinculado", "No linked bot")}</option>
                {agents.map((a) => (
                  <option key={a.name} value={a.name}>
                    @{a.name}
                  </option>
                ))}
              </select>
              <select
                className="wf-bot-select wf-run-on"
                value={draft.run_on ?? ""}
                onChange={(e) => changeRunOn(e.target.value || null)}
                aria-label={tr(lang, "Executar em", "Run on")}
                title={tr(
                  lang,
                  "Onde o workflow roda. Servidores: Ajustes > Servidores.",
                  "Where the workflow runs. Servers: Settings > Servers.",
                )}
              >
                <option value="">{tr(lang, "Executar em: Este PC", "Run on: This PC")}</option>
                {servers.map((s) => (
                  <option key={s.id} value={s.id}>
                    {tr(lang, "Executar em", "Run on")}: {s.name}
                  </option>
                ))}
                {draft.run_on && !servers.some((s) => s.id === draft.run_on) ? (
                  <option value={draft.run_on}>
                    {tr(lang, "Servidor removido", "Removed server")} ({draft.run_on})
                  </option>
                ) : null}
              </select>
              <div className="wf-add-pop-wrap">
                <button
                  type="button"
                  className="btn btn-sm"
                  onClick={() => setAddMenuOpen((v) => !v)}
                >
                  <Plus size={14} strokeWidth={2} />
                  <span>{tr(lang, "Bloco", "Add Block")}</span>
                </button>
                {addMenuOpen ? (
                  <div className="wf-add-pop">
                    {NODE_CATEGORIES.map((grp) => (
                      <div key={grp.cat}>
                        <div className="wf-add-cat">{lang === "pt-BR" ? grp.pt : grp.en}</div>
                        {grp.kinds.map((k) => {
                          const m = NODE_META[k];
                          const KIcon = m.icon;
                          return (
                            <button
                              key={k}
                              type="button"
                              className="wf-quick-item"
                              style={{ width: "100%" }}
                              onClick={() => addStandaloneNode(k)}
                            >
                              <KIcon size={14} className={`wf-kind-ico kind-${k}`} />
                              <span>{lang === "pt-BR" ? m.pt : m.en}</span>
                            </button>
                          );
                        })}
                      </div>
                    ))}
                  </div>
                ) : null}
              </div>
              <button
                type="button"
                className="btn btn-sm"
                onClick={() => void handleRunNow()}
                disabled={Boolean(runningId)}
              >
                <Play size={14} strokeWidth={2} />
                <span>{tr(lang, "Executar", "Run Now")}</span>
              </button>
              <button
                type="button"
                className={"btn btn-sm" + (dirty ? " btn-primary" : "")}
                onClick={() => void handleSave()}
              >
                <Save size={14} strokeWidth={2} />
                <span>{tr(lang, "Salvar", "Save")}</span>
              </button>
              <button
                type="button"
                className="icon-btn sm"
                title={tr(lang, "Exportar JSON", "Export JSON")}
                onClick={handleExportJson}
              >
                <Download size={14} strokeWidth={2} />
              </button>
              <button
                type="button"
                className="icon-btn sm"
                title={tr(lang, "Excluir workflow", "Delete workflow")}
                onClick={async () => {
                  if (
                    !(await askConfirm({
                      title: tr(lang, "Excluir workflow", "Delete workflow"),
                      message: tr(lang, `Excluir "${draft.name}"?`, `Delete "${draft.name}"?`),
                      confirmLabel: tr(lang, "Excluir", "Delete"),
                      danger: true,
                    }))
                  ) {
                    return;
                  }
                  try {
                    if (
                      draft.run_on &&
                      (await askConfirm({
                        title: tr(lang, "Excluir no servidor", "Delete on server"),
                        message: tr(
                          lang,
                          `Excluir também em ${serverName(draft.run_on)}?`,
                          `Also delete on ${serverName(draft.run_on)}?`,
                        ),
                        confirmLabel: tr(lang, "Excluir também", "Also delete"),
                        danger: true,
                      }))
                    ) {
                      await serversApi.deleteWorkflow(draft.run_on, draft.id);
                    }
                    await workflowsApi.delete(draft.id);
                    setDirty(false);
                    await loadAll(false);
                    setBanner({ text: tr(lang, "Workflow excluído", "Workflow deleted"), tone: "ok" });
                  } catch (e) {
                    setBanner({ text: String(e), tone: "err" });
                  }
                }}
              >
                <Trash2 size={14} strokeWidth={2} />
              </button>
            </>
          ) : (
            <span className="wf-name-input">
              {tr(lang, "Selecione ou crie um workflow", "Select or create a workflow")}
            </span>
          )}
          {!props.inline ? (
            <button
              type="button"
              className="icon-btn sm"
              onClick={props.onClose}
              aria-label={tr(lang, "Fechar", "Close")}
            >
              <X size={16} strokeWidth={2} />
            </button>
          ) : null}
        </div>

        <div className="wf-ai-bar">
          <Sparkles size={15} strokeWidth={2} className="wf-ai-spark" />
          <input
            className="wf-ai-input"
            value={aiPrompt}
            onChange={(e) => setAiPrompt(e.target.value)}
            onKeyDown={(e) => e.key === "Enter" && void handleGenerateAi()}
            placeholder={tr(
              lang,
              "Descreva sua automação: ex. 'Me mande relatório de equipamentos offline no WhatsApp todo dia às 08h'",
              "Describe your automation: e.g. 'Check offline devices daily at 08:00 and send a report to WhatsApp'",
            )}
          />
          <button
            type="button"
            className="btn btn-sm"
            onClick={() => void handleGenerateAi()}
            disabled={aiBusy || !aiPrompt.trim()}
          >
            <Sparkles size={13} strokeWidth={2} />
            <span>
              {aiBusy ? tr(lang, "Criando...", "Building...") : tr(lang, "Criar com IA", "Build with AI")}
            </span>
          </button>
        </div>

        {/* Interactive Infinite Canvas */}
        <div
          ref={viewportRef}
          className={"wf-canvas-viewport" + (isPanning ? " panning" : "")}
          style={{
            backgroundPosition: `${pan.x}px ${pan.y}px`,
            backgroundSize: `${22 * zoom}px ${22 * zoom}px`,
          }}
          onClick={() => {
            setConnectingFrom(null);
            setQuickMenuNode(null);
            setAddMenuOpen(false);
            setEmblemMenuOpen(false);
          }}
          onPointerDown={(e) => {
            if ((e.target as HTMLElement).closest(".wf-node, .wf-float-controls, .wf-minimap")) {
              return;
            }
            e.currentTarget.setPointerCapture(e.pointerId);
            setIsPanning(true);
            dragPanRef.current = {
              startX: e.clientX,
              startY: e.clientY,
              origPanX: pan.x,
              origPanY: pan.y,
            };
          }}
          onPointerMove={(e) => {
            if (connectingFrom && viewportRef.current) {
              const r = viewportRef.current.getBoundingClientRect();
              setMouseWorld({
                x: (e.clientX - r.left - pan.x) / zoom,
                y: (e.clientY - r.top - pan.y) / zoom,
              });
            }
            if (dragPanRef.current) {
              const dp = dragPanRef.current;
              setPan({
                x: Math.round(dp.origPanX + (e.clientX - dp.startX)),
                y: Math.round(dp.origPanY + (e.clientY - dp.startY)),
              });
              return;
            }
            const dn = dragNodeRef.current;
            if (!dn) return;
            const dx = e.clientX - dn.startX;
            const dy = e.clientY - dn.startY;
            if (!dragUndoPushedRef.current) {
              if (Math.hypot(dx, dy) <= 2) return;
              dragUndoPushedRef.current = true;
              if (beforeDragDraftRef.current) {
                pastRef.current = [...pastRef.current.slice(-39), beforeDragDraftRef.current];
                futureRef.current = [];
                setHistLen({ undo: pastRef.current.length, redo: 0 });
              }
              beforeDragDraftRef.current = null;
            }
            const nx = Math.round(dn.origX + dx / zoom);
            const ny = Math.round(dn.origY + dy / zoom);
            patchDraft(
              (w) => ({
                ...w,
                nodes: w.nodes.map((n) => (n.id === dn.id ? { ...n, x: nx, y: ny } : n)),
              }),
              false,
            );
          }}
          onPointerUp={resetPointerDrag}
          onPointerCancel={resetPointerDrag}
        >
          {draft ? (
            <div
              className="wf-canvas-world"
              style={{ transform: `translate(${pan.x}px, ${pan.y}px) scale(${zoom})` }}
            >
              <svg className="wf-svg-layer" aria-hidden>
                {draft.edges.map((e) => {
                  const from = draft.nodes.find((n) => n.id === e.from);
                  const to = draft.nodes.find((n) => n.id === e.to);
                  if (!from || !to) return null;
                  const yOffset =
                    from.kind === "condition"
                      ? e.branch === "false"
                        ? 62
                        : 36
                      : e.branch === "error"
                        ? 75
                        : 49;
                  const x1 = from.x + NODE_W;
                  const y1 = from.y + yOffset;
                  const x2 = to.x;
                  const y2 = to.y + 49;
                  const d = cubicPath(x1, y1, x2, y2);
                  const isActiveRun =
                    liveNodes[from.id]?.status === "running" ||
                    liveNodes[to.id]?.status === "running";
                  const cls =
                    "wf-edge-line" +
                    (e.branch === "true"
                      ? " branch-true"
                      : e.branch === "false"
                        ? " branch-false"
                        : e.branch === "error"
                          ? " branch-error"
                          : "") +
                    (isActiveRun ? " running" : "");
                  const mx = (x1 + x2) / 2;
                  const my = (y1 + y2) / 2;
                  const isErrBranch = e.branch === "error";
                  const badgeW = isErrBranch ? 42 : 36;
                  return (
                    <g
                      key={e.id}
                      className="wf-edge-group"
                      onClick={(ev) => {
                        ev.stopPropagation();
                        patchDraft((w) => ({
                          ...w,
                          edges: w.edges.filter((x) => x.id !== e.id),
                        }));
                      }}
                    >
                      <path className="wf-edge-hit" d={d}>
                        <title>{tr(lang, "Clique para desconectar", "Click to disconnect")}</title>
                      </path>
                      <path className={cls} d={d} />
                      {e.branch ? (
                        <g transform={`translate(${mx - badgeW / 2}, ${my - 10})`}>
                          <rect
                            className={"wf-edge-badge-bg" + (isErrBranch ? " branch-error" : "")}
                            width={badgeW}
                            height={18}
                            rx={9}
                          />
                          <text
                            className={"wf-edge-badge-txt" + (isErrBranch ? " branch-error" : "")}
                            x={badgeW / 2}
                            y={12}
                            textAnchor="middle"
                          >
                            {isErrBranch
                              ? tr(lang, "Erro", "Error")
                              : e.branch === "true"
                                ? tr(lang, "Sim", "True")
                                : tr(lang, "Não", "False")}
                          </text>
                        </g>
                      ) : null}
                    </g>
                  );
                })}
                {connectingFrom && mouseWorld ? (
                  <path
                    className="wf-edge-draft"
                    d={cubicPath(connectingFrom.x, connectingFrom.y, mouseWorld.x, mouseWorld.y)}
                  />
                ) : null}
              </svg>

              {draft.nodes.map((n) => {
                const meta = NODE_META[n.kind];
                const Icon = meta.icon;
                const ev = liveNodes[n.id];
                const stateCls = ev ? ` state-${ev.status}` : "";
                const latestLog = runs[0]?.node_logs.find((l) => l.node_id === n.id);
                const quickOpen = quickMenuNode?.id === n.id;
                const isSel = selectedNodeId === n.id;

                return (
                  <div
                    key={n.id}
                    className={"wf-node" + (isSel ? " selected" : "") + stateCls}
                    style={{ left: n.x, top: n.y }}
                    onClick={(e) => {
                      e.stopPropagation();
                      setSelectedNodeId(n.id);
                      setInspOpen(true);
                    }}
                    onPointerDown={(e) => {
                      if (
                        (e.target as HTMLElement).closest(
                          ".wf-port, .wf-quick-add, .wf-quick-menu, .wf-node-actions",
                        )
                      ) {
                        return;
                      }
                      e.currentTarget.setPointerCapture(e.pointerId);
                      dragUndoPushedRef.current = false;
                      beforeDragDraftRef.current = draft ? structuredClone(draft) : null;
                      dragNodeRef.current = {
                        id: n.id,
                        startX: e.clientX,
                        startY: e.clientY,
                        origX: n.x,
                        origY: n.y,
                      };
                    }}
                    onPointerCancel={resetPointerDrag}
                  >
                    {isSel ? (
                      <div className="wf-node-actions" onClick={(e) => e.stopPropagation()}>
                        <button
                          type="button"
                          className="wf-node-act-btn"
                          title={tr(lang, "Testar este bloco", "Test this block")}
                          onClick={() => void runSingleNodeTest(n)}
                        >
                          <Play size={11} />
                        </button>
                        <button
                          type="button"
                          className="wf-node-act-btn"
                          title={tr(lang, "Duplicar bloco", "Duplicate block")}
                          onClick={() => duplicateNode(n)}
                        >
                          <Copy size={11} />
                        </button>
                        <button
                          type="button"
                          className="wf-node-act-btn"
                          title={tr(lang, "Remover bloco", "Delete block")}
                          onClick={() => deleteNode(n.id)}
                        >
                          <Trash2 size={11} />
                        </button>
                      </div>
                    ) : null}

                    {!n.kind.startsWith("trigger_") ? (
                      <button
                        type="button"
                        className={"wf-port in" + (connectingFrom ? " connecting" : "")}
                        title={tr(lang, "Conectar entrada aqui", "Connect input here")}
                        onClick={(e) => {
                          e.stopPropagation();
                          connectEdge(n.id);
                        }}
                      />
                    ) : null}

                    <div className={`wf-node-head kind-${n.kind}`}>
                      <Icon size={13} strokeWidth={2.2} />
                      <span>{lang === "pt-BR" ? meta.pt : meta.en}</span>
                      {n.config?.pin_enabled ? (
                        <span className="wf-mock-badge">MOCK</span>
                      ) : null}
                      {latestLog ? (
                        <span className="wf-node-dur">{latestLog.duration_ms}ms</span>
                      ) : null}
                    </div>

                    <div className="wf-node-body">
                      <div className="wf-node-label">{n.label}</div>
                      <div className="wf-node-sub">{nodeSubPreview(n, channels)}</div>
                    </div>

                    {n.kind === "condition" ? (
                      <>
                        <button
                          type="button"
                          className={
                            "wf-port out-true" +
                            (connectingFrom?.id === n.id && connectingFrom.branch === "true"
                              ? " connecting"
                              : "")
                          }
                          title={tr(lang, "Saída Verdadeira (Sim)", "True branch")}
                          onClick={(e) => {
                            e.stopPropagation();
                            setConnectingFrom({
                              id: n.id,
                              branch: "true",
                              x: n.x + NODE_W,
                              y: n.y + 36,
                            });
                          }}
                        />
                        <button
                          type="button"
                          className={
                            "wf-port out-false" +
                            (connectingFrom?.id === n.id && connectingFrom.branch === "false"
                              ? " connecting"
                              : "")
                          }
                          title={tr(lang, "Saída Falsa (Não)", "False branch")}
                          onClick={(e) => {
                            e.stopPropagation();
                            setConnectingFrom({
                              id: n.id,
                              branch: "false",
                              x: n.x + NODE_W,
                              y: n.y + 62,
                            });
                          }}
                        />
                      </>
                    ) : (
                      <>
                        <button
                          type="button"
                          className={
                            "wf-port out" +
                            (connectingFrom?.id === n.id && !connectingFrom.branch
                              ? " connecting"
                              : "")
                          }
                          title={tr(
                            lang,
                            "Clique para puxar fio até outro bloco",
                            "Click to wire to target block",
                          )}
                          onClick={(e) => {
                            e.stopPropagation();
                            setConnectingFrom({
                              id: n.id,
                              x: n.x + NODE_W,
                              y: n.y + 49,
                            });
                          }}
                        />
                        {!n.kind.startsWith("trigger_") ? (
                          <button
                            type="button"
                            className={
                              "wf-port out-error" +
                              (connectingFrom?.id === n.id && connectingFrom.branch === "error"
                                ? " connecting"
                                : "")
                            }
                            title={tr(
                              lang,
                              "Saída de erro (dispara se este bloco falhar)",
                              "Error branch (runs if this block fails)",
                            )}
                            onClick={(e) => {
                              e.stopPropagation();
                              setConnectingFrom({
                                id: n.id,
                                branch: "error",
                                x: n.x + NODE_W,
                                y: n.y + 75,
                              });
                            }}
                          />
                        ) : null}
                      </>
                    )}

                    <button
                      type="button"
                      className={"wf-quick-add" + (quickOpen ? " open" : "")}
                      title={tr(lang, "Encadear próximo bloco", "Append next block")}
                      onClick={(e) => {
                        e.stopPropagation();
                        setQuickMenuNode(
                          quickOpen
                            ? null
                            : {
                                id: n.id,
                                branch: n.kind === "condition" ? "true" : undefined,
                              },
                        );
                      }}
                    >
                      <Plus size={12} strokeWidth={2.5} />
                    </button>

                    {quickOpen ? (
                      <div className="wf-quick-menu" onClick={(e) => e.stopPropagation()}>
                        {NODE_KINDS.filter((k) => !k.startsWith("trigger_")).map((k) => {
                          const m = NODE_META[k];
                          const KIcon = m.icon;
                          return (
                            <button
                              key={k}
                              type="button"
                              className="wf-quick-item"
                              onClick={() => quickAddChild(n.id, k, quickMenuNode?.branch)}
                            >
                              <KIcon size={13} className={`wf-kind-ico kind-${k}`} />
                              <span>{lang === "pt-BR" ? m.pt : m.en}</span>
                            </button>
                          );
                        })}
                      </div>
                    ) : null}
                  </div>
                );
              })}
            </div>
          ) : null}

          {/* Floating Glass HUD */}
          {draft ? (
            <div className="wf-float-controls" onClick={(e) => e.stopPropagation()}>
              <button
                type="button"
                className="wf-hud-btn"
                onClick={() => zoomAtCenter(zoom - 0.15)}
                aria-label="Zoom out"
              >
                <ZoomOut size={13} />
              </button>
              <span className="mono" style={{ minWidth: 40, textAlign: "center" }}>
                {Math.round(zoom * 100)}%
              </span>
              <button
                type="button"
                className="wf-hud-btn"
                onClick={() => zoomAtCenter(zoom + 0.15)}
                aria-label="Zoom in"
              >
                <ZoomIn size={13} />
              </button>
              <span className="wf-hud-sep" />
              <button
                type="button"
                className="wf-hud-btn"
                disabled={histLen.undo === 0}
                onClick={handleUndo}
                title={tr(lang, "Desfazer (Ctrl+Z)", "Undo (Ctrl+Z)")}
              >
                <Undo2 size={12} />
              </button>
              <button
                type="button"
                className="wf-hud-btn"
                disabled={histLen.redo === 0}
                onClick={handleRedo}
                title={tr(lang, "Refazer (Ctrl+Y)", "Redo (Ctrl+Y)")}
              >
                <Redo2 size={12} />
              </button>
              <span className="wf-hud-sep" />
              <button
                type="button"
                className="wf-hud-btn"
                onClick={() => fitToView(draft)}
                title={tr(lang, "Ajustar todos os blocos na tela", "Fit to view")}
              >
                <Maximize2 size={12} />
                <span>{tr(lang, "Ajustar", "Fit")}</span>
              </button>
              <button
                type="button"
                className="wf-hud-btn"
                onClick={() => {
                  const arranged = autoArrange(draft);
                  patchDraft(() => arranged);
                  requestAnimationFrame(() => fitToView(arranged));
                }}
                title={tr(lang, "Auto-organizar blocos", "Auto-arrange blocks")}
              >
                <Wand2 size={12} />
                <span>{tr(lang, "Auto-Organizar", "Auto-Arrange")}</span>
              </button>
              <span className="wf-hud-sep" />
              <button
                type="button"
                className="wf-hud-btn"
                onClick={() => setInspOpen((v) => !v)}
                title={tr(lang, "Mostrar / ocultar inspetor", "Toggle inspector")}
              >
                <PanelRight size={13} />
              </button>
            </div>
          ) : null}

          {/* Pure-SVG Minimap */}
          {draft && minimapData ? (
            <svg className="wf-minimap" viewBox="0 0 168 106" aria-hidden>
              {draft.edges.map((e) => {
                const from = draft.nodes.find((n) => n.id === e.from);
                const to = draft.nodes.find((n) => n.id === e.to);
                if (!from || !to) return null;
                return (
                  <line
                    key={e.id}
                    x1={6 + (from.x + NODE_W / 2 - minimapData.minX) * minimapData.scale}
                    y1={6 + (from.y + 45 - minimapData.minY) * minimapData.scale}
                    x2={6 + (to.x + NODE_W / 2 - minimapData.minX) * minimapData.scale}
                    y2={6 + (to.y + 45 - minimapData.minY) * minimapData.scale}
                    className="wf-minimap-edge"
                  />
                );
              })}
              {draft.nodes.map((n) => (
                <rect
                  key={n.id}
                  x={6 + (n.x - minimapData.minX) * minimapData.scale}
                  y={6 + (n.y - minimapData.minY) * minimapData.scale}
                  width={Math.max(8, NODE_W * minimapData.scale)}
                  height={Math.max(5, 86 * minimapData.scale)}
                  rx={2}
                  className={`wf-minimap-node kind-${n.kind}`}
                  opacity={n.id === selectedNodeId ? 1 : 0.65}
                />
              ))}
            </svg>
          ) : null}
        </div>

        {banner ? <div className={"wf-banner-msg " + banner.tone}>{banner.text}</div> : null}
      </section>

      {/* Right Collapsible Inspector & Run History */}
      {inspOpen ? (
        <aside className="wf-inspector">
          <div className="wf-insp-tabs">
            <button
              type="button"
              className={"wf-insp-tab" + (inspTab === "insp" ? " on" : "")}
              onClick={() => setInspTab("insp")}
            >
              {tr(lang, "Inspetor do Bloco", "Block Inspector")}
            </button>
            <button
              type="button"
              className={"wf-insp-tab" + (inspTab === "runs" ? " on" : "")}
              onClick={() => setInspTab("runs")}
            >
              {tr(lang, "Execuções", "Runs")} ({runs.length})
            </button>
          </div>

          {inspTab === "insp" ? (
            <div className="wf-insp-body">
              {selectedNode && draft ? (
                <NodeInspector
                  node={selectedNode}
                  runOn={draft.run_on}
                  workflowId={draft.id}
                  webhookBase={webhookBase}
                  allNodes={draft.nodes}
                  channels={channels}
                  agents={agents}
                  models={props.models}
                  lang={lang}
                  onOpenChannels={() => setChannelsOpen(true)}
                  onChange={(next) =>
                    patchDraft(
                      (w) => ({
                        ...w,
                        nodes: w.nodes.map((x) => (x.id === next.id ? next : x)),
                      }),
                      `node:${next.id}`,
                    )
                  }
                  onDelete={() => deleteNode(selectedNode.id)}
                  testInput={nodeTestInput}
                  onTestInput={setNodeTestInput}
                  testOutput={nodeTestOutput}
                  testBusy={nodeTestBusy}
                  onTest={() => void runSingleNodeTest()}
                />
              ) : (
                <>
                  <p className="pn-hint">
                    {tr(
                      lang,
                      "Clique em qualquer bloco no canvas para configurá-lo.",
                      "Click any block on the canvas to edit its settings.",
                    )}
                  </p>
                  {draft ? (
                    <AlertSettings
                      workflow={draft}
                      channels={channels}
                      lang={lang}
                      onChange={(patch) => patchDraft((w) => ({ ...w, ...patch }), "alert")}
                    />
                  ) : null}
                </>
              )}
            </div>
          ) : (
            <div className="wf-insp-body">
              <button
                type="button"
                className="btn btn-sm"
                onClick={async () => {
                  if (!selectedId) return;
                  try {
                    const r = await fetchRuns(selectedId);
                    setRuns(r);
                  } catch (e) {
                    setBanner({ text: String(e), tone: "err" });
                  }
                }}
              >
                <RefreshCw size={13} />
                <span>{tr(lang, "Atualizar histórico", "Refresh history")}</span>
              </button>
              {runs.map((r) => (
                <div key={r.id} className="wf-run-card">
                  <div className="pn-inline">
                    <span
                      className={
                        "badge " + (r.status === "ok" ? "ok" : r.status === "error" ? "danger" : "")
                      }
                    >
                      {r.status}
                    </span>
                    <span className="badge">{r.trigger_source}</span>
                    <span className="pn-spacer" />
                    <span className="pn-hint">{new Date(r.started_at_ms).toLocaleTimeString()}</span>
                  </div>
                  {r.node_logs.map((log) => (
                    <div key={log.node_id} className="wf-run-log">
                      {`[${log.status}] ${log.label} (${log.duration_ms}ms)\n${log.output}`}
                    </div>
                  ))}
                </div>
              ))}
            </div>
          )}
        </aside>
      ) : null}
    </div>
  );

  return (
    <>
      {props.inline ? (
        studio
      ) : (
        <div className="wf-backdrop" onMouseDown={props.onClose}>
          {studio}
        </div>
      )}

      {conflict && draft ? (
        <div className="wf-modal-backdrop" onMouseDown={() => setConflict(null)}>
          <div className="wf-conflict" role="alertdialog" onMouseDown={(e) => e.stopPropagation()}>
            <strong>{tr(lang, "O servidor tem uma versão mais nova", "The server has a newer version")}</strong>
            <p className="pn-hint">
              {tr(
                lang,
                `Outro dispositivo salvou "${conflict.name}" em ${serverName(draft.run_on)} (${new Date(conflict.updated_at_ms).toLocaleString()}).`,
                `Another device saved "${conflict.name}" on ${serverName(draft.run_on)} (${new Date(conflict.updated_at_ms).toLocaleString()}).`,
              )}
            </p>
            <div className="pn-inline pn-end">
              <button type="button" className="btn btn-sm btn-ghost" onClick={() => setConflict(null)}>
                {tr(lang, "Cancelar", "Cancel")}
              </button>
              <button type="button" className="btn btn-sm" onClick={() => void reloadFromServer()}>
                <RefreshCw size={13} /> {tr(lang, "Recarregar do servidor", "Reload from server")}
              </button>
              <button
                type="button"
                className="btn btn-sm btn-primary"
                onClick={() => void handleSave(conflict.updated_at_ms)}
              >
                <Upload size={13} /> {tr(lang, "Sobrescrever", "Overwrite")}
              </button>
            </div>
          </div>
        </div>
      ) : null}

      {channelsOpen ? (
        <ChannelsModal
          channels={channels}
          lang={lang}
          onClose={() => setChannelsOpen(false)}
          onUpdated={() => void loadAll(true)}
        />
      ) : null}

      {templatesOpen ? (
        <div className="wf-modal-backdrop" onMouseDown={() => setTemplatesOpen(false)}>
          <div
            className="wf-modal"
            style={{ gridTemplateColumns: "1fr" }}
            onMouseDown={(e) => e.stopPropagation()}
          >
            <div style={{ display: "flex", flexDirection: "column", minHeight: 0 }}>
              <div className="wf-topbar">
                <strong style={{ flex: 1 }}>
                  {tr(lang, "Templates Prontos de Automação", "Ready-to-Use Automation Templates")}
                </strong>
                <button
                  type="button"
                  className="icon-btn sm"
                  onClick={() => setTemplatesOpen(false)}
                >
                  <X size={16} />
                </button>
              </div>
              <div className="wf-tpl-grid">
                {templates.map((t) => (
                  <div key={t.id} className="wf-tpl-card">
                    <div className="pn-inline">
                      <BotEmblem icon={t.icon} size={30} />
                      <strong>{t.name}</strong>
                    </div>
                    <p className="pn-hint">{t.description}</p>
                    <button
                      type="button"
                      className="btn btn-sm btn-primary"
                      onClick={() => void instantiateTemplate(t)}
                    >
                      <Plus size={13} />
                      <span>{tr(lang, "Usar template", "Use template")}</span>
                    </button>
                  </div>
                ))}
              </div>
              {templateErr ? <div className="wf-banner-msg err">{templateErr}</div> : null}
            </div>
          </div>
        </div>
      ) : null}
    </>
  );
}
