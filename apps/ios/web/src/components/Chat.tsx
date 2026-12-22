import { InsightsSheet, contextPercent } from './Insights';
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type FormEvent, type KeyboardEvent } from 'react';
import {
  ArrowDown,
  ArrowLeft,
  ArrowUp,
  Camera,
  Check,
  ChevronLeft,
  ChevronRight,
  Copy,
  FolderClosed,
  Loader2,
  Lock,
  MessageSquare,
  Info,
  MoreHorizontal,
  Pencil,
  Plus,
  RefreshCw,
  RotateCcw,
  Search,
  Sparkles,
  Square,
  Trash2,
  TriangleAlert,
  Volume2,
  WifiOff,
  X,
} from 'lucide-react';
import { useApp, type ChatHandoff } from '../app-context';
import { getPref, getTurnMode, PREF_KEYS, setPref } from '../lib/storage';
import {
  currentLifecycle,
  isNative,
  nativeNotifyLocal,
  nativeVoiceCancelSpeech,
  nativeVoicePlayAudio,
  nativeVoiceSetConfig,
  nativeVoiceSpeak,
  onNativeLifecycle,
} from '../lib/bridge';
import { cleanForSpeech } from '../lib/voiceSentences';
import { startTurnOnce } from '../lib/startTurnOnce';
import { BrandMark, ProviderDot } from './Brand';
import { Markdown } from './Markdown';
import { BottomSheet } from './Sheet';
import {
  ApprovalInline,
  CompactedPart,
  QuestionInline,
  ReasoningBlock,
  SavedPart,
  SkillsPart,
  SteerBubble,
  SubagentCard,
  TasksCard,
  ToolCard,
} from './ChatParts';
import { ApprovalSheet, type DecideResult } from './ApprovalSheet';
import { QuestionSheet, type SubmitResult } from './QuestionSheet';
import { ModelPickerSheet } from './Pickers';
import type { ChatPart } from '../lib/chatModel';
import {
  applyTurnEvent,
  approvalToolLabel,
  buildMetaLine,
  createLiveTurn,
  expireApproval,
  expireQuestion,
  failTransport,
  liveActivityLabel,
  resolveApproval,
  resolveQuestion,
  type LiveTurn,
} from '../lib/chatModel';
import { copyText } from '../lib/clipboard';
import { friendlyError, GatewayError, streamStatusLabel } from '../lib/errors';
import {
  basename,
  deriveTitle,
  formatClock,
  formatElapsed,
  formatNumber,
  modelLabelFor,
  prefersReducedMotion,
  providerLabel,
  shortModelLabel,
  truncate,
} from '../lib/format';
import { cacheBootstrap, readCachedBootstrap } from '../lib/storage';
import type {
  ApprovalDecision,
  Bootstrap,
  MessageView,
  ModelInfo,
  SessionSummary,
  StartTurnInput,
  StartTurnResponse,
  StreamStatus,
  TurnEvent,
  TurnMode,
} from '../lib/types';

interface PendingImage {
  id: string;
  name: string;
  dataUrl: string;
}

interface DisplayMessage {
  id: string | number;
  role: 'user' | 'assistant';
  content: string;
  createdAt: number;
  reasoning?: string | null;
  images?: string[];
  /** Ferramentas que rodaram antes desta resposta. */
  steps?: ToolStep[];
}

type ToolStep = Extract<ChatPart, { kind: 'tool' }>;

async function compressImageFile(file: File): Promise<PendingImage> {
  const maxEdge = 1280;
  const dataUrl = await new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result || ''));
    reader.onerror = () => reject(new Error('Falha ao ler imagem.'));
    reader.readAsDataURL(file);
  });
  const img = await new Promise<HTMLImageElement>((resolve, reject) => {
    const el = new Image();
    el.onload = () => resolve(el);
    el.onerror = () => reject(new Error('Imagem inválida.'));
    el.src = dataUrl;
  });
  const w = img.naturalWidth || img.width;
  const h = img.naturalHeight || img.height;
  const scale = Math.min(1, maxEdge / Math.max(w, h, 1));
  const outW = Math.max(1, Math.round(w * scale));
  const outH = Math.max(1, Math.round(h * scale));
  const canvas = document.createElement('canvas');
  canvas.width = outW;
  canvas.height = outH;
  const ctx = canvas.getContext('2d');
  if (!ctx) return { id: `${Date.now()}-${Math.random()}`, name: file.name || 'foto.jpg', dataUrl };
  ctx.drawImage(img, 0, 0, outW, outH);
  const compressed = canvas.toDataURL('image/jpeg', 0.78);
  return {
    id: `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
    name: (file.name || 'foto.jpg').replace(/\.[^.]+$/, '') + '.jpg',
    dataUrl: compressed,
  };
}

interface ChatProps {
  sessionId: string;
  handoff?: ChatHandoff | null;
}

type SheetKind = 'menu' | 'rename' | 'model' | 'delete' | null | 'insights';

const TERMINAL = new Set(['done', 'failed', 'cancelled']);
const NEAR_BOTTOM_PX = 96;

function mapHistory(list: MessageView[]): DisplayMessage[] {
  const out: DisplayMessage[] = [];
  // Chamadas e raciocínio dos passos sem texto esperam a próxima resposta.
  let steps: ToolStep[] = [];
  let thoughts: string[] = [];
  const flush = (key: string | number, content: string, createdAt: number) => {
    out.push({ id: key, role: 'assistant', content, createdAt, reasoning: thoughts.join('\n\n') || null, steps: steps.length ? steps : undefined });
    steps = [];
    thoughts = [];
  };
  for (const m of list) {
    const content = typeof m.content === 'string' ? m.content : '';
    const reasoning = typeof m.reasoning === 'string' && m.reasoning.trim() ? m.reasoning : null;
    const createdAt = m.createdAt || Date.now();
    if (m.role === 'tool') {
      const callId = String((m.toolCalls as { tool_call_id?: string } | null)?.tool_call_id ?? `h-${m.id}`);
      let step = steps.find((s) => s.callId === callId);
      if (!step) {
        step = { kind: 'tool', id: `h-${m.id}`, callId, name: m.toolName || 'tool', args: '', status: 'ok' };
        steps.push(step);
      }
      step.preview = content.slice(0, 4000);
      if (/^\s*(error|erro)\b/i.test(content)) step.status = 'error';
      continue;
    }
    if (m.role === 'user') {
      if (steps.length || thoughts.length) flush(`steps-${m.id}`, '', createdAt);
      if (content.trim()) out.push({ id: m.id, role: 'user', content, createdAt });
      continue;
    }
    if (m.role !== 'assistant') continue;
    const calls = Array.isArray(m.toolCalls) ? (m.toolCalls as Array<{ id?: string; name?: string; arguments?: unknown }>) : [];
    if (reasoning) thoughts.push(reasoning);
    if (content.trim()) flush(m.id, content, createdAt);
    for (const c of calls) {
      const args = typeof c.arguments === 'string' ? c.arguments : JSON.stringify(c.arguments ?? {});
      steps.push({ kind: 'tool', id: `h-${m.id}-${c.id}`, callId: String(c.id), name: String(c.name || 'tool'), args, status: 'ok' });
    }
  }
  if (steps.length || thoughts.length) {
    const last = list[list.length - 1];
    flush(`steps-${last.id}`, '', last.createdAt || Date.now());
  }
  return out;
}

/** O que foi feito antes da resposta, recolhido para não poluir a conversa. */
function StepsGroup({ steps }: { steps: ToolStep[] }) {
  const [open, setOpen] = useState(false);
  const failed = steps.filter((s) => s.status === 'error').length;
  return (
    <div className="steps">
      <button type="button" className="steps-head" aria-expanded={open} onClick={() => setOpen((v) => !v)}>
        <ChevronRight size={14} aria-hidden="true" />
        <span>{steps.length === 1 ? '1 ação' : `${steps.length} ações`}</span>
        {failed ? <span className="steps-failed">{failed === 1 ? '1 falhou' : `${failed} falharam`}</span> : null}
      </button>
      {open ? steps.map((s) => <ToolCard key={s.id} part={s} />) : null}
    </div>
  );
}

function sameSessionSummary(a: SessionSummary | null, b: SessionSummary): boolean {
  if (!a) return false;
  return (
    a.id === b.id &&
    a.title === b.title &&
    a.updatedAt === b.updatedAt &&
    a.archived === b.archived &&
    a.model === b.model &&
    a.provider === b.provider &&
    a.workspace === b.workspace &&
    a.preview === b.preview &&
    a.messageCount === b.messageCount &&
    a.running === b.running
  );
}

function stepsKey(m: DisplayMessage): string {
  return (m.steps || []).map((s) => `${s.callId}${s.status}${s.preview?.length || 0}`).join();
}

function sameDisplayMessages(a: DisplayMessage[], b: DisplayMessage[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const x = a[i];
    const y = b[i];
    if (
      x.id !== y.id ||
      x.role !== y.role ||
      x.content !== y.content ||
      (x.reasoning || '') !== (y.reasoning || '') ||
      stepsKey(x) !== stepsKey(y) ||
      (x.createdAt || 0) !== (y.createdAt || 0) ||
      (x.images?.length || 0) !== (y.images?.length || 0)
    ) {
      return false;
    }
  }
  return true;
}

function liveToMessage(live: LiveTurn): DisplayMessage | null {
  const content = live.parts
    .filter((p): p is Extract<typeof p, { kind: 'text' }> => p.kind === 'text')
    .map((p) => p.text)
    .join('\n\n')
    .trim();
  const reasoning = live.parts
    .filter((p): p is Extract<typeof p, { kind: 'reasoning' }> => p.kind === 'reasoning')
    .map((p) => p.text)
    .join('\n\n')
    .trim();
  const steps = live.parts.filter((p): p is ToolStep => p.kind === 'tool');
  if (!content && !reasoning && !steps.length) return null;
  return {
    steps: steps.length ? steps : undefined,
    id: `archived-${live.turnId}`,
    role: 'assistant',
    content,
    createdAt: live.endedAt || Date.now(),
    reasoning: reasoning || null,
  };
}

export function Chat({ sessionId, handoff }: ChatProps) {
  const app = useApp();
  const client = app.client;
  const handoffRef = useRef<ChatHandoff | null>(handoff && handoff.sessionId === sessionId ? handoff : null);
  const initialHandoff = handoffRef.current;

  const [session, setSession] = useState<SessionSummary | null>(() => {
    const h = initialHandoff;
    if (!h) return null;
    const base = h.session;
    const isDefault = !base.title || /^(nova conversa|untitled)$/i.test(base.title.trim());
    return {
      ...base,
      title: isDefault ? deriveTitle(h.text, 60) : base.title,
      running: true,
    };
  });
  const [messages, setMessages] = useState<DisplayMessage[]>(() =>
    initialHandoff ? [{ id: `local-${initialHandoff.turnId}`, role: 'user', content: initialHandoff.text, createdAt: Date.now() }] : [],
  );
  const [loading, setLoading] = useState(!initialHandoff);
  const [loadError, setLoadError] = useState<unknown>(null);
  const [live, setLive] = useState<LiveTurn | null>(null);
  const liveRef = useRef<LiveTurn | null>(null);
  const [streamStatus, setStreamStatus] = useState<StreamStatus | null>(null);
  const [transportAuthError, setTransportAuthError] = useState(false);
  const [models, setModels] = useState<ModelInfo[]>([]);
  const [draft, setDraft] = useState('');
  const [sending, setSending] = useState(false);
  const sendingRef = useRef(false);
  const [steering, setSteering] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [composerError, setComposerError] = useState<string | null>(null);
  const [turnMode, setTurnMode] = useState<TurnMode>(() => getTurnMode());
  const [pendingImages, setPendingImages] = useState<PendingImage[]>([]);
  const [searchOpen, setSearchOpen] = useState(false);
  const [searchQuery, setSearchQuery] = useState('');
  const [speakingMsgId, setSpeakingMsgId] = useState<string | number | null>(null);
  const speakEpochRef = useRef(0);
  const [sheet, setSheet] = useState<SheetKind>(null);
  const [renameValue, setRenameValue] = useState('');
  const [renameBusy, setRenameBusy] = useState(false);
  const [renameError, setRenameError] = useState<string | null>(null);
  const [deleteBusy, setDeleteBusy] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const [nowTick, setNowTick] = useState(() => Date.now());
  const [showJump, setShowJump] = useState(false);
  const [newBelow, setNewBelow] = useState(false);

  const aliveRef = useRef(true);
  const subRef = useRef<(() => void) | null>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const searchInputRef = useRef<HTMLInputElement>(null);
  const stickRef = useRef(true);
  const handledRef = useRef<Set<string>>(new Set());
  const prevPendingRef = useRef<string | null>(null);
  const lastApprovalIdRef = useRef<number | null>(null);
  const lastQuestionIdRef = useRef<number | null>(null);
  // Decisões já aceitas pelo gateway, por id: se o turno terminar antes do
  // feedback visual do sheet (ex.: "Negar" conclui o roteiro na hora), o card
  // inline precisa continuar mostrando "Negada"/"Permitida" e não "expirada".
  const approvalDecisionsRef = useRef<Map<number, ApprovalDecision>>(new Map());
  const questionAnswersRef = useRef<Map<number, string[]>>(new Map());
  const lastSentRef = useRef<string>(initialHandoff?.text || '');
  const composerErrorRef = useRef<string | null>(null);
  composerErrorRef.current = composerError;

  const applyLive = useCallback((fn: (prev: LiveTurn | null) => LiveTurn | null) => {
    setLive((prev) => {
      const next = fn(prev);
      liveRef.current = next;
      return next;
    });
  }, []);

  const clearLive = useCallback(() => {
    subRef.current?.();
    subRef.current = null;
    liveRef.current = null;
    setLive(null);
    setStreamStatus(null);
    setTransportAuthError(false);
  }, []);

  /** Reaplica decisões já aceitas que o evento terminal marcou como expiradas
   *  (corrida entre o feedback do sheet e o fim do turno). */
  const reconcileDecisions = useCallback((turn: LiveTurn): LiveTurn => {
    let next = turn;
    for (const p of turn.parts) {
      if (p.kind === 'approval' && p.state === 'expired' && approvalDecisionsRef.current.has(p.approvalId)) {
        next = resolveApproval(next, p.approvalId, approvalDecisionsRef.current.get(p.approvalId)!);
      } else if (p.kind === 'question' && p.state === 'expired' && questionAnswersRef.current.has(p.questionId)) {
        next = resolveQuestion(next, p.questionId, questionAnswersRef.current.get(p.questionId)!);
      }
    }
    return next;
  }, []);

  const settledRevRef = useRef<{ turnId: string; rev: string } | null>(null);

  const loadSession = useCallback(async () => {
    setLoading(true);
    setLoadError(null);
    try {
      const res = await client.getSession(sessionId);
      if (!aliveRef.current) return;
      setSession(res.session);
      setMessages(mapHistory(res.messages || []));
    } catch (err) {
      if (!aliveRef.current) return;
      setLoadError(err);
    } finally {
      if (aliveRef.current) setLoading(false);
    }
  }, [client, sessionId]);

  const loadBootstrap = useCallback(async () => {
    try {
      const b = await client.bootstrap();
      if (!aliveRef.current) return;
      setModels(b.models || []);
      if (client.mode === 'live') cacheBootstrap(client.baseUrl, b);
    } catch {
      if (client.mode === 'live') {
        const cached = readCachedBootstrap<Bootstrap>(client.baseUrl);
        if (cached?.models) setModels(cached.models);
      }
    }
  }, [client]);

  const attachLive = useCallback(
    (turnId: string, opts: { startedAt?: number; reset?: boolean } = {}) => {
      subRef.current?.();
      subRef.current = null;
      const base = createLiveTurn(turnId, sessionId, opts.startedAt ?? Date.now());
      liveRef.current = base;
      setLive(base);
      setTransportAuthError(false);
      setStreamStatus('connecting');
      stickRef.current = true;
      setShowJump(false);
      setNewBelow(false);
      const unsub = client.subscribeTurn(turnId, {
        onEvent: (ev: TurnEvent) => {
          if (!aliveRef.current) return;
          applyLive((prev) => {
            if (!prev || prev.turnId !== turnId) return prev;
            let next = applyTurnEvent(prev, ev);
            if (TERMINAL.has(ev.type)) next = reconcileDecisions(next);
            return next;
          });
          if (TERMINAL.has(ev.type)) {
            setStreamStatus(null);
            if (ev.type === 'done' && currentLifecycle() !== 'active') {
              const txt = typeof ev.data?.text === 'string' ? ev.data.text.trim() : '';
              nativeNotifyLocal('Zerith concluiu', txt ? txt.slice(0, 140) : 'Resposta pronta no chat.');
            }
          } else if (ev.type === 'approval' && currentLifecycle() !== 'active') {
            const tool = String(ev.data?.tool || 'ação');
            const summary = String(ev.data?.summary || 'Confirme no Zerith.');
            nativeNotifyLocal(`Aprovar ${tool}? · Zerith`, summary);
          }
        },
        onStatus: (status: StreamStatus) => {
          if (!aliveRef.current || liveRef.current?.turnId !== turnId) return;
          if (status === 'closed' || status === 'error') setStreamStatus(null);
          else setStreamStatus(status);
        },
        onError: (err: GatewayError) => {
          if (!aliveRef.current || liveRef.current?.turnId !== turnId) return;
          setStreamStatus(null);
          setTransportAuthError(err.code === 'unauthorized');
          applyLive((prev) => (prev && prev.turnId === turnId ? failTransport(prev, friendlyError(err, 'chat')) : prev));
        },
      });
      subRef.current = unsub;
    },
    [applyLive, client, reconcileDecisions, sessionId],
  );

  // Montagem: handoff (nova conversa) ou carregamento do histórico.
  useEffect(() => {
    aliveRef.current = true;
    const h = handoffRef.current;
    if (h) {
      app.consumeHandoff();
      attachLive(h.turnId, { startedAt: Date.now() });
    } else {
      void loadSession();
    }
    void loadBootstrap();
    return () => {
      aliveRef.current = false;
      subRef.current?.();
      subRef.current = null;
      speakEpochRef.current += 1;
      nativeVoiceCancelSpeech();
      if (typeof window !== 'undefined' && 'speechSynthesis' in window) {
        try {
          window.speechSynthesis.cancel();
        } catch {
          /* noop */
        }
      }
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Sincronização contínua com o histórico do PC (SQLite compartilhado): mesmo
  // sem turno local rodando, a conversa aberta atualiza quando o Desktop
  // responde, quando um turno iniciado no PC aparece como `running`, etc.
  useEffect(() => {
    const settled = live?.status === 'done' || live?.status === 'cancelled';
    if ((live && !settled) || loading || loadError || sending) return;
    let cancelled = false;
    // A primeira consulta traz tudo; as seguintes só dizem se algo mudou.
    let rev: string | undefined;
    const tick = async () => {
      if (document.visibilityState === 'hidden') return;
      const card = liveRef.current;
      // O cartão concluído fica até a conversa mudar no PC.
      if (sendingRef.current || (card && (!settledRevRef.current || card.turnId !== settledRevRef.current.turnId))) return;
      try {
        const known = card ? settledRevRef.current?.rev : rev;
        const res = await client.getSession(sessionId, 200, known);
        if (cancelled || !aliveRef.current || sendingRef.current || liveRef.current !== card) return;
        rev = res.rev;
        if (res.unchanged) return;
        if (card) clearLive();
        setSession((prev) => (sameSessionSummary(prev, res.session) ? prev : res.session));
        const mapped = mapHistory(res.messages || []);
        setMessages((prev) => (sameDisplayMessages(prev, mapped) ? prev : mapped));
      } catch {
        /* tenta de novo no próximo tick */
      }
    };
    const iv = window.setInterval(() => void tick(), client.mode === 'demo' ? 1300 : 2500);
    const onVisible = () => {
      if (document.visibilityState === 'visible') void tick();
    };
    const onFocus = () => void tick();
    document.addEventListener('visibilitychange', onVisible);
    window.addEventListener('focus', onFocus);
    const offLifecycle = onNativeLifecycle((state) => {
      if (state === 'active') void tick();
    });
    return () => {
      cancelled = true;
      window.clearInterval(iv);
      document.removeEventListener('visibilitychange', onVisible);
      window.removeEventListener('focus', onFocus);
      offLifecycle();
    };
  }, [live, loading, loadError, sending, sessionId, client, clearLive]);

  // Depois do terminal (done/cancelled), guarda a versão do histórico que já
  // inclui a resposta. O cartão continua na tela, com ferramentas, aprovações e
  // tokens, até a conversa mudar. Em `failed` mantemos o card com "Tentar novamente".
  useEffect(() => {
    if (!live || (live.status !== 'done' && live.status !== 'cancelled')) return;
    const turnId = live.turnId;
    if (settledRevRef.current?.turnId === turnId) return;
    const t = window.setTimeout(async () => {
      try {
        const res = await client.getSession(sessionId);
        if (!aliveRef.current || liveRef.current?.turnId !== turnId) return;
        setSession((prev) => (sameSessionSummary(prev, res.session) ? prev : res.session));
        // Um conector antigo não manda `rev`: a próxima consulta troca o cartão.
        settledRevRef.current = { turnId, rev: res.rev ?? 'old' };
      } catch {
        /* mantém o card atual; o próximo envio ou sync recarrega */
      }
    }, 450);
    return () => window.clearTimeout(t);
  }, [live, client, sessionId]);

  // Contexto em uso no cabeçalho: só quando a conversa cresce e está parada.
  const [ctxPct, setCtxPct] = useState<number | null>(null);
  const messageCount = messages.length;
  useEffect(() => {
    if (live?.status === 'streaming') return;
    let cancelled = false;
    client
      .getInsights(sessionId)
      .then((d) => !cancelled && setCtxPct(contextPercent(d.context.used, d.context.window)))
      // Um conector antigo não tem a rota: o cabeçalho só fica sem o número.
      .catch(() => !cancelled && setCtxPct(null));
    return () => {
      cancelled = true;
    };
  }, [client, sessionId, messageCount, live?.status]);

  // Toast quando uma aprovação/pergunta some porque o turno terminou.
  useEffect(() => {
    const key = live?.pendingApproval
      ? `a:${live.pendingApproval.id}`
      : live?.pendingQuestion
        ? `q:${live.pendingQuestion.id}`
        : null;
    const prev = prevPendingRef.current;
    prevPendingRef.current = key;
    if (prev && !key && !handledRef.current.has(prev) && live && live.status !== 'streaming') {
      app.toast('O turno terminou antes da sua resposta. Nada foi executado sem a sua decisão.', 'warning');
      app.haptic('warning');
    }
  }, [live, app]);

  // Relógio do indicador ao vivo.
  const remoteRunning = !live && Boolean(session?.running) && !loading && !loadError;
  const streaming = live?.status === 'streaming';
  useEffect(() => {
    if (!streaming && !remoteRunning) return;
    const iv = window.setInterval(() => setNowTick(Date.now()), 500);
    return () => window.clearInterval(iv);
  }, [streaming, remoteRunning]);

  // Auto-scroll inteligente: só acompanha se o usuário está perto do fim.
  const scrollToBottom = useCallback((smooth = false) => {
    const el = scrollRef.current;
    if (!el) return;
    stickRef.current = true;
    setShowJump(false);
    setNewBelow(false);
    const reduced = prefersReducedMotion();
    if (smooth && !reduced) {
      try {
        el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' });
      } catch {
        el.scrollTop = el.scrollHeight;
      }
    } else {
      el.scrollTop = el.scrollHeight;
    }
  }, []);

  useLayoutEffect(() => {
    if (stickRef.current) {
      const el = scrollRef.current;
      if (el) el.scrollTop = el.scrollHeight;
    } else if (liveRef.current?.status === 'streaming') {
      setNewBelow(true);
      setShowJump(true);
    }
  }, [live, messages, loading]);

  const onScroll = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    const dist = el.scrollHeight - el.scrollTop - el.clientHeight;
    const near = dist <= NEAR_BOTTOM_PX;
    stickRef.current = near;
    if (near) {
      setShowJump(false);
      setNewBelow(false);
    } else {
      const isStreaming = liveRef.current?.status === 'streaming';
      if (isStreaming) setNewBelow(true);
      setShowJump(isStreaming || dist > 260);
    }
  }, []);

  // Textarea auto-cresce / volta ao normal quando o rascunho é limpo.
  useLayoutEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = 'auto';
    const next = Math.min(Math.max(el.scrollHeight, 24), 132);
    el.style.height = `${next}px`;
  }, [draft]);

  // ── Envio / orientação / interrupção ─────────────────────────────────────
  const archiveCurrentLive = useCallback(
    (liveNow: LiveTurn | null): boolean => {
      if (!liveNow || liveNow.status === 'streaming' || liveNow.status === 'failed') return false;
      const msg = liveToMessage(liveNow);
      if (!msg) return false;
      setMessages((prev) => [...prev, msg]);
      return true;
    },
    [],
  );

  const handleSteer = useCallback(
    async (raw: string): Promise<boolean> => {
      const liveNow = liveRef.current;
      const text = raw.trim();
      if (!liveNow || liveNow.status !== 'streaming' || !text || steering) return false;
      setSteering(true);
      setComposerError(null);
      try {
        const res = await client.steer(liveNow.turnId, text);
        if (res.ok) {
          setDraft('');
          app.haptic('light');
          return true;
        }
        setComposerError('O turno já foi concluído — não foi possível enviar a orientação. Envie como uma nova mensagem.');
        return false;
      } catch (err) {
        setComposerError(friendlyError(err, 'send'));
        app.haptic('error');
        return false;
      } finally {
        if (aliveRef.current) setSteering(false);
      }
    },
    [app, client, steering],
  );

  const toggleSpeakMessage = useCallback(
    async (id: string | number, rawContent: string) => {
      if (speakingMsgId === id) {
        speakEpochRef.current += 1;
        setSpeakingMsgId(null);
        nativeVoiceCancelSpeech();
        if (typeof window !== 'undefined' && 'speechSynthesis' in window) {
          try {
            window.speechSynthesis.cancel();
          } catch {
            /* noop */
          }
        }
        return;
      }
      const clean = cleanForSpeech(rawContent).slice(0, 1400);
      if (!clean) return;
      const epoch = ++speakEpochRef.current;
      setSpeakingMsgId(id);
      app.haptic('light');
      if (isNative()) {
        try {
          const ttsModel = getPref(PREF_KEYS.voiceTtsModel) || undefined;
          const res = await client.voiceTts({ text: clean, model: ttsModel });
          if (speakEpochRef.current !== epoch || !aliveRef.current) return;
          if (res.audioBase64) {
            nativeVoicePlayAudio(res.audioBase64);
          } else {
            nativeVoiceSpeak(clean);
          }
        } catch {
          if (speakEpochRef.current !== epoch || !aliveRef.current) return;
          nativeVoiceSpeak(clean);
        }
        window.setTimeout(() => {
          if (speakEpochRef.current === epoch && aliveRef.current) {
            setSpeakingMsgId(null);
          }
        }, Math.min(25_000, Math.max(4_000, clean.length * 65)));
      } else if (typeof window !== 'undefined' && 'speechSynthesis' in window) {
        try {
          window.speechSynthesis.cancel();
          const u = new SpeechSynthesisUtterance(clean);
          u.lang = 'pt-BR';
          u.onend = () => {
            if (speakEpochRef.current === epoch && aliveRef.current) setSpeakingMsgId(null);
          };
          u.onerror = () => {
            if (speakEpochRef.current === epoch && aliveRef.current) setSpeakingMsgId(null);
          };
          window.speechSynthesis.speak(u);
        } catch {
          if (speakEpochRef.current === epoch && aliveRef.current) setSpeakingMsgId(null);
        }
      } else {
        setSpeakingMsgId(null);
      }
    },
    [app, client, speakingMsgId],
  );

  const handlePickImages = useCallback(
    async (files: FileList | null) => {
      if (!files || files.length === 0) return;
      const room = Math.max(0, 4 - pendingImages.length);
      if (room === 0) {
        app.toast('Máximo de 4 fotos por mensagem.', 'warning');
        return;
      }
      const picked = Array.from(files).slice(0, room);
      const next: PendingImage[] = [];
      for (const f of picked) {
        try {
          next.push(await compressImageFile(f));
        } catch {
          app.toast(`Não foi possível preparar ${f.name || 'a imagem'}.`, 'warning');
        }
      }
      if (next.length > 0) {
        setPendingImages((prev) => [...prev, ...next].slice(0, 4));
        app.haptic('light');
      }
    },
    [app, pendingImages.length],
  );

  const handleSend = useCallback(
    async (raw: string) => {
      const text = raw.trim();
      const imagesToSend = pendingImages;
      if ((!text && imagesToSend.length === 0) || sending) return;
      const liveNow = liveRef.current;
      if (liveNow && liveNow.status === 'streaming') return;
      // Um turno anterior concluído/arquivado vira mensagem do histórico antes
      // de abrir espaço para o próximo turno ao vivo.
      archiveCurrentLive(liveNow);
      if (liveNow) clearLive();
      setComposerError(null);
      sendingRef.current = true;
      setSending(true);
      setDraft('');
      setPendingImages([]);
      const displayText = text || 'Analise esta imagem.';
      lastSentRef.current = displayText;
      const localId = `local-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`;
      setMessages((prev) => [
        ...prev,
        {
          id: localId,
          role: 'user',
          content: displayText,
          createdAt: Date.now(),
          images: imagesToSend.map((im) => im.dataUrl),
        },
      ]);
      stickRef.current = true;
      setShowJump(false);
      setNewBelow(false);
      app.haptic('light');
      try {
        let turn: StartTurnResponse;
        try {
          const payload: StartTurnInput = {
            text: displayText,
            mode: getTurnMode(),
            attachments: imagesToSend.length
              ? imagesToSend.map((im) => ({ name: im.name, data: im.dataUrl }))
              : undefined,
          };
          const model = session?.model;
          if (model) payload.model = model;
          turn = await startTurnOnce((id, body) => client.startTurn(id, body), sessionId, payload);
        } catch (err) {
          if (err instanceof GatewayError && err.code === 'turn_in_progress' && err.activeTurnId) {
            setMessages((prev) => prev.filter((m) => m.id !== localId));
            setDraft(text);
            setPendingImages(imagesToSend);
            app.toast('O Zerith já está respondendo nesta conversa. Acompanhando o turno em andamento — reenvie sua mensagem quando terminar.', 'info');
            attachLive(err.activeTurnId, { startedAt: Date.now() });
            return;
          }
          throw err;
        }
        if (!aliveRef.current) return;
        attachLive(turn.turnId, { startedAt: Date.now() });
      } catch (err) {
        if (!aliveRef.current) return;
        setMessages((prev) => prev.filter((m) => m.id !== localId));
        setDraft(text);
        setPendingImages(imagesToSend);
        setComposerError(friendlyError(err, 'send'));
        app.haptic('error');
      } finally {
        sendingRef.current = false;
        if (aliveRef.current) setSending(false);
      }
    },
    [app, archiveCurrentLive, attachLive, clearLive, client, pendingImages, sending, session?.model, sessionId],
  );

  const handleStop = useCallback(async () => {
    const liveNow = liveRef.current;
    if (!liveNow || liveNow.status !== 'streaming' || cancelling) return;
    setCancelling(true);
    setComposerError(null);
    app.haptic('medium');
    try {
      await client.cancelTurn(liveNow.turnId);
    } catch (err) {
      if (aliveRef.current) {
        setComposerError(friendlyError(err, 'send'));
        app.haptic('error');
      }
    } finally {
      window.setTimeout(() => {
        if (aliveRef.current) setCancelling(false);
      }, 380);
    }
  }, [app, cancelling, client]);

  const retryTransport = useCallback(() => {
    const liveNow = liveRef.current;
    if (!liveNow || liveNow.status === 'streaming') return;
    app.haptic('light');
    attachLive(liveNow.turnId, { startedAt: liveNow.startedAt, reset: true });
  }, [app, attachLive]);

  const retryRuntime = useCallback(async () => {
    const text = lastSentRef.current;
    if (!text || sending || liveRef.current?.status === 'streaming') return;
    setComposerError(null);
    sendingRef.current = true;
    setSending(true);
    app.haptic('light');
    clearLive();
    try {
      let turn: StartTurnResponse;
      try {
        const payload: StartTurnInput = { text, mode: getTurnMode() };
        if (session?.model) payload.model = session.model;
        turn = await startTurnOnce((id, body) => client.startTurn(id, body), sessionId, payload);
      } catch (err) {
        if (err instanceof GatewayError && err.code === 'turn_in_progress' && err.activeTurnId) {
          attachLive(err.activeTurnId, { startedAt: Date.now() });
          return;
        }
        throw err;
      }
      if (!aliveRef.current) return;
      attachLive(turn.turnId, { startedAt: Date.now() });
    } catch (err) {
      if (!aliveRef.current) return;
      setComposerError(friendlyError(err, 'send'));
      app.haptic('error');
    } finally {
      sendingRef.current = false;
      if (aliveRef.current) setSending(false);
    }
  }, [app, attachLive, clearLive, client, sending, session?.model, sessionId]);

  const submitComposer = useCallback(() => {
    const text = draft.trim();
    if ((!text && pendingImages.length === 0) || sending) return;
    if (liveRef.current?.status === 'streaming') {
      if (text) void handleSteer(text);
    } else {
      void handleSend(text);
    }
  }, [draft, handleSend, handleSteer, pendingImages.length, sending]);

  const onComposerSubmit = (event: FormEvent) => {
    event.preventDefault();
    submitComposer();
  };

  const onComposerKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing) {
      event.preventDefault();
      submitComposer();
    }
  };

  // ── Aprovação / pergunta ──────────────────────────────────────────────────
  const decideApproval = useCallback(
    async (decision: ApprovalDecision): Promise<DecideResult> => {
      const liveNow = liveRef.current;
      const pending = liveNow?.pendingApproval;
      if (!liveNow || !pending) return 'error';
      // v1.2: com o bloqueio do app ligado no nativo, permitir uma ação exige
      // autenticação local (Face ID / Touch ID / senha); negar segue sem prompt.
      if (decision !== 'deny' && app.appLockEnabled && app.native) {
        const auth = await app.authenticate('Aprovar ação do Zerith');
        if (!auth.ok) {
          if (auth.cancelled) {
            return 'cancelled';
          }
          app.toast('Autenticação necessária para aprovar esta ação.', 'warning');
          return 'error';
        }
      }
      lastApprovalIdRef.current = pending.id;
      try {
        const res = await client.answerApproval(liveNow.turnId, pending.id, decision);
        handledRef.current.add(`a:${pending.id}`);
        if (res.ok) approvalDecisionsRef.current.set(pending.id, decision);
        return res.ok ? 'ok' : 'expired';
      } catch {
        return 'error';
      }
    },
    [app, client],
  );

  const finishApproval = useCallback(
    (result: 'ok' | 'expired', decision: ApprovalDecision) => {
      const id = lastApprovalIdRef.current;
      if (id === null) return;
      applyLive((prev) => {
        if (!prev) return prev;
        return result === 'ok' ? resolveApproval(prev, id, decision) : expireApproval(prev, id);
      });
    },
    [applyLive],
  );

  const submitQuestion = useCallback(
    async (answers: string[]): Promise<SubmitResult> => {
      const liveNow = liveRef.current;
      const pending = liveNow?.pendingQuestion;
      if (!liveNow || !pending) return 'error';
      lastQuestionIdRef.current = pending.id;
      try {
        const res = await client.answerQuestion(liveNow.turnId, pending.id, answers);
        handledRef.current.add(`q:${pending.id}`);
        if (res.ok) questionAnswersRef.current.set(pending.id, answers);
        return res.ok ? 'ok' : 'expired';
      } catch {
        return 'error';
      }
    },
    [client],
  );

  const finishQuestion = useCallback(
    (result: 'ok' | 'expired', answers: string[]) => {
      const id = lastQuestionIdRef.current;
      if (id === null) return;
      applyLive((prev) => {
        if (!prev) return prev;
        return result === 'ok' ? resolveQuestion(prev, id, answers) : expireQuestion(prev, id);
      });
    },
    [applyLive],
  );

  const cancelTurnForSheet = useCallback(async (): Promise<boolean> => {
    const liveNow = liveRef.current;
    if (!liveNow || liveNow.status !== 'streaming') return false;
    const pa = liveNow.pendingApproval;
    const pq = liveNow.pendingQuestion;
    if (pa) handledRef.current.add(`a:${pa.id}`);
    if (pq) handledRef.current.add(`q:${pq.id}`);
    try {
      const res = await client.cancelTurn(liveNow.turnId);
      if (res && res.ok !== false) {
        if (pa) lastApprovalIdRef.current = pa.id;
        if (pq) lastQuestionIdRef.current = pq.id;
        applyLive((prev) => {
          if (!prev) return prev;
          if (pa) return expireApproval(prev, pa.id);
          if (pq) return expireQuestion(prev, pq.id);
          return prev;
        });
        app.toast('Turno interrompido. Nada foi executado.', 'info');
        app.haptic('medium');
        return true;
      }
      return false;
    } catch {
      return false;
    }
  }, [app, applyLive, client]);

  // ── Ações da conversa ─────────────────────────────────────────────────────
  const goHome = useCallback(() => {
    app.haptic('light');
    app.navigate('/home');
  }, [app]);

  const openRename = useCallback(() => {
    if (!session) return;
    app.haptic('light');
    setRenameValue(session.title || '');
    setRenameError(null);
    setSheet('rename');
  }, [app, session]);

  const submitRename = async (event?: FormEvent) => {
    if (event) event.preventDefault();
    if (renameBusy || !session) return;
    const title = renameValue.trim();
    if (!title) {
      setRenameError('O título não pode ficar vazio.');
      return;
    }
    if (title.length > 120) {
      setRenameError('Use no máximo 120 caracteres.');
      return;
    }
    if (title === session.title) {
      setSheet(null);
      return;
    }
    setRenameBusy(true);
    setRenameError(null);
    try {
      const res = await client.updateSession(sessionId, { title });
      if (!aliveRef.current) return;
      setSession((prev) => ({ ...(prev || res.session), ...res.session, running: prev?.running ?? res.session.running }));
      setSheet(null);
      app.toast('Título atualizado', 'success');
      app.haptic('success');
    } catch (err) {
      if (aliveRef.current) setRenameError(friendlyError(err, 'chat'));
      app.haptic('error');
    } finally {
      if (aliveRef.current) setRenameBusy(false);
    }
  };

  const changeModel = async (modelId: string) => {
    if (!session || !modelId || modelId === session.model) return;
    const label = modelLabelFor(modelId, models);
    try {
      const res = await client.updateSession(sessionId, { model: modelId });
      if (!aliveRef.current) return;
      setSession((prev) => ({ ...(prev || res.session), ...res.session, running: prev?.running ?? res.session.running }));
      app.toast(`Modelo alterado para ${label}`, 'success');
      app.haptic('success');
    } catch (err) {
      app.toast(friendlyError(err, 'chat'), 'error');
      app.haptic('error');
    }
  };

  const confirmDelete = async () => {
    if (deleteBusy || !session) return;
    if (liveRef.current?.status === 'streaming' || (!liveRef.current && session.running)) {
      setDeleteError('O Zerith ainda está respondendo. Interrompa o turno antes de excluir a conversa.');
      return;
    }
    setDeleteBusy(true);
    setDeleteError(null);
    try {
      await client.deleteSession(sessionId);
      if (!aliveRef.current) return;
      app.haptic('success');
      app.toast('Conversa excluída.', 'success');
      app.navigate('/home');
    } catch (err) {
      if (aliveRef.current) setDeleteError(friendlyError(err, 'chat'));
      app.haptic('error');
    } finally {
      if (aliveRef.current) setDeleteBusy(false);
    }
  };

  const openModelSheet = () => {
    app.haptic('light');
    if (models.length === 0) void loadBootstrap();
    setSheet('model');
  };

  // ── Dados derivados ───────────────────────────────────────────────────────
  const wsName = basename(session?.workspace) || 'workspace';
  const modelId = live?.modelUsed || live?.route?.model || session?.model || null;
  const modelLabel = modelId ? modelLabelFor(modelId, models) : 'Modelo padrão';
  const provider = live?.route?.provider || session?.provider || null;
  const providerTxt = providerLabel(provider, modelId);
  const title = session?.title || (loading ? 'Carregando…' : 'Conversa');
  const busyTurn = live?.status === 'streaming' || remoteRunning || sending;
  const pendingApproval = live?.status === 'streaming' ? live.pendingApproval ?? null : null;
  const pendingQuestion = live?.status === 'streaming' ? live.pendingQuestion ?? null : null;
  const elapsedMs = streaming && live ? Math.max(0, nowTick - live.startedAt) : remoteRunning ? Math.max(0, nowTick - (session?.updatedAt || nowTick)) : 0;
  const activityLabel = live
    ? streamStatus === 'reconnecting'
      ? 'Reconectando ao turno…'
      : streamStatus === 'fallback'
        ? 'Recuperando o andamento do turno…'
        : streamStatus === 'connecting'
          ? 'Conectando ao turno…'
          : liveActivityLabel(live)
    : remoteRunning
      ? 'O Zerith está respondendo…'
      : '';
  const streamNote = streaming && streamStatus ? streamStatusLabel(streamStatus) : null;

  const liveText = useMemo(() => {
    if (!live) return '';
    return live.parts
      .filter((p): p is Extract<typeof p, { kind: 'text' }> => p.kind === 'text')
      .map((p) => p.text)
      .join('\n\n');
  }, [live]);

  const liveMetaBits = useMemo(() => {
    if (!live || live.status !== 'done') return [];
    const bits = buildMetaLine({ modelLabel, usage: live.usage, durationMs: live.durationMs, route: live.route });
    if (live.route?.attempts && live.route.attempts > 1) bits.push(`${live.route.attempts} tentativas`);
    return bits;
  }, [live, modelLabel]);

  const historyMetaBits = useMemo(() => {
    const bits: string[] = [];
    if (modelLabel) bits.push(modelLabel);
    return bits;
  }, [modelLabel]);

  const errorCode = loadError instanceof GatewayError ? loadError.code : loadError ? 'network_error' : null;

  const copyAnswer = useCallback(
    async (text: string) => {
      if (!text.trim()) return;
      const ok = await copyText(text);
      app.toast(ok ? 'Resposta copiada' : 'Não foi possível copiar a resposta', ok ? 'success' : 'warning');
      if (ok) app.haptic('light');
    },
    [app],
  );

  // ── Render ────────────────────────────────────────────────────────────────
  const renderPart = (part: LiveTurn['parts'][number], isLast: boolean) => {
    switch (part.kind) {
      case 'text':
        return (
          <div key={part.id} className="part part--text">
            <Markdown
              text={part.text}
              onNotice={(message, tone) => app.toast(message, tone || 'success')}
              onOpenLink={(url) => void app.openLink(url)}
            />
            {isLast && live?.status === 'streaming' ? <span className="stream-caret stream-caret--inline" aria-hidden="true" /> : null}
          </div>
        );
      case 'reasoning':
        return <ReasoningBlock key={part.id} part={part} />;
      case 'tool':
        return <ToolCard key={part.id} part={part} />;
      case 'tasks':
        return <TasksCard key={part.id} part={part} />;
      case 'subagent':
        return <SubagentCard key={part.id} part={part} />;
      case 'approval':
        return <ApprovalInline key={part.id} part={part} />;
      case 'question':
        return <QuestionInline key={part.id} part={part} />;
      case 'notice':
        return (
          <div key={part.id} className="notice-part" role="note">
            <Sparkles size={14} aria-hidden="true" />
            <span>{part.text}</span>
          </div>
        );
      case 'compacted':
        return <CompactedPart key={part.id} part={part} />;
      case 'saved':
        return <SavedPart key={part.id} part={part} />;
      case 'skills':
        return <SkillsPart key={part.id} part={part} />;
      case 'steer':
        return <SteerBubble key={part.id} part={part} />;
      default:
        return null;
    }
  };

  return (
    <div className="screen chat-screen">
      <header className="chat-header">
        <div className="chat-header-row">
          <button type="button" className="icon-btn icon-btn--glass chat-back" onClick={goHome} aria-label="Voltar para conversas">
            <ChevronLeft size={23} />
          </button>
          <div className="chat-title-wrap">
            <button
              type="button"
              className="chat-title-btn"
              onClick={openRename}
              disabled={!session}
              aria-label={`Renomear conversa: ${title}`}
              title="Toque para renomear"
            >
              <span className="chat-title">{title}</span>
              <Pencil size={12} className="chat-title-pencil" aria-hidden="true" />
            </button>
            <div className="chat-subtitle">
              {session ? (
                <>
                  <FolderClosed size={11} aria-hidden="true" />
                  <span className="chat-sub-ws">{wsName}</span>
                  <span className="dot" aria-hidden="true">·</span>
                  <ProviderDot provider={provider} modelId={modelId} size={6} />
                  <span className="chat-sub-model">{shortModelLabel(modelLabel)}</span>
                  {ctxPct === null ? null : (
                    <button type="button" className="chat-ctx" onClick={() => setSheet('insights')} aria-label={`Contexto em uso: ${ctxPct}%. Ver informações da conversa`}>
                      {ctxPct}%
                    </button>
                  )}
                </>
              ) : (
                <span className="skeleton skeleton--line" style={{ width: 120, height: 10 }} />
              )}
            </div>
          </div>
          <button
            type="button"
            className="icon-btn icon-btn--glass"
            onClick={() => {
              app.haptic('light');
              setSheet('menu');
            }}
            aria-label="Mais opções da conversa"
            disabled={!session && loading}
          >
            <MoreHorizontal size={21} />
          </button>
        </div>

        {streaming || remoteRunning ? (
          <div className={`live-strip ${pendingApproval || pendingQuestion ? 'live-strip--waiting' : ''}`} role="status" aria-live="polite">
            <span
              className={`live-dot ${pendingApproval || pendingQuestion ? 'live-dot--amber' : 'live-dot--green'}`}
              aria-hidden="true"
            />
            <span className="live-strip-label">{activityLabel}</span>
            {streamNote && activityLabel !== streamNote && (streamStatus === 'reconnecting' || streamStatus === 'fallback') ? (
              <span className="live-strip-note">{streamNote}</span>
            ) : null}
            {live?.step && !pendingApproval && !pendingQuestion ? <span className="live-strip-step">passo {live.step}</span> : null}
            <span className="live-strip-time" aria-label={`Decorridos ${formatElapsed(elapsedMs)}`}>
              {formatElapsed(elapsedMs)}
            </span>
          </div>
        ) : null}

        {searchOpen ? (
          <div
            style={{
              display: 'flex',
              alignItems: 'center',
              gap: 8,
              padding: '6px 14px 8px',
              borderTop: '1px solid var(--line)',
            }}
          >
            <Search size={14} style={{ color: 'var(--label-tertiary)', flexShrink: 0 }} aria-hidden="true" />
            <input
              ref={searchInputRef}
              type="search"
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              placeholder="Buscar serial, IP, MAC, comando…"
              aria-label="Buscar mensagens nesta conversa"
              style={{
                flex: 1,
                minWidth: 0,
                background: 'transparent',
                border: 'none',
                outline: 'none',
                color: 'var(--label-primary)',
                fontSize: 13.5,
              }}
            />
            {searchQuery.trim() ? (
              <span style={{ fontSize: 11.5, color: 'var(--label-tertiary)', flexShrink: 0 }}>
                {
                  messages.filter((m) =>
                    `${m.content}\n${m.reasoning || ''}`.toLowerCase().includes(searchQuery.trim().toLowerCase()),
                  ).length
                }{' '}
                res.
              </span>
            ) : null}
            <button
              type="button"
              onClick={() => {
                setSearchQuery('');
                setSearchOpen(false);
              }}
              aria-label="Fechar busca"
              style={{
                display: 'inline-flex',
                alignItems: 'center',
                justifyContent: 'center',
                width: 24,
                height: 24,
                borderRadius: 999,
                background: 'var(--layer-2)',
                color: 'var(--label-secondary)',
              }}
            >
              <X size={13} />
            </button>
          </div>
        ) : null}
      </header>

      <div className="chat-body">
        <div className="chat-scroll scroll" ref={scrollRef} onScroll={onScroll} id="chat-scroll">
          {loading ? (
            <div className="transcript transcript--loading" aria-busy="true" aria-label="Carregando conversa">
              <div className="skeleton-msg skeleton-msg--user" aria-hidden="true">
                <div className="skeleton skeleton--line" style={{ width: '86%', height: 13 }} />
                <div className="skeleton skeleton--line" style={{ width: '52%', height: 13, marginTop: 8 }} />
              </div>
              <div className="skeleton-msg" aria-hidden="true">
                <div className="skeleton skeleton--circle" style={{ width: 26, height: 26 }} />
                <div className="skeleton-msg-lines">
                  <div className="skeleton skeleton--line" style={{ width: '42%', height: 11 }} />
                  <div className="skeleton skeleton--line" style={{ width: '96%', height: 13, marginTop: 14 }} />
                  <div className="skeleton skeleton--line" style={{ width: '88%', height: 13, marginTop: 9 }} />
                  <div className="skeleton skeleton--line" style={{ width: '64%', height: 13, marginTop: 9 }} />
                </div>
              </div>
              <div className="skeleton-block" aria-hidden="true">
                <div className="skeleton skeleton--line" style={{ width: '36%', height: 11 }} />
                <div className="skeleton" style={{ width: '100%', height: 118, borderRadius: 14, marginTop: 12 }} />
              </div>
            </div>
          ) : loadError ? (
            <div className="chat-state" role="alert">
              <div className={`state-card glass`}>
                <div
                  className={`state-icon ${
                    errorCode === 'not_found' ? 'state-icon--sapphire' : errorCode === 'agent_offline' ? 'state-icon--amber' : 'state-icon--red'
                  }`}
                  aria-hidden="true"
                >
                  {errorCode === 'not_found' ? <MessageSquare size={28} /> : errorCode === 'agent_offline' ? <WifiOff size={28} /> : <TriangleAlert size={28} />}
                </div>
                <h3 className="state-title">
                  {errorCode === 'not_found'
                    ? 'Conversa não encontrada'
                    : errorCode === 'agent_offline'
                      ? 'Seu PC está offline'
                      : errorCode === 'unauthorized'
                        ? 'Sua sessão expirou'
                        : 'Não foi possível abrir a conversa'}
                </h3>
                <p className="state-desc">
                  {errorCode === 'not_found'
                    ? 'Ela pode ter sido excluída no PC ou o link não existe mais. Volte para a lista de conversas.'
                    : friendlyError(loadError, 'chat')}
                </p>
                <div className="state-actions">
                  {errorCode !== 'not_found' ? (
                    <button type="button" className="btn btn--primary" onClick={() => void loadSession()}>
                      <RefreshCw size={16} aria-hidden="true" /> Tentar novamente
                    </button>
                  ) : null}
                  <button type="button" className={`btn ${errorCode === 'not_found' ? 'btn--primary' : 'btn--ghost'}`} onClick={goHome}>
                    <ArrowLeft size={16} aria-hidden="true" /> Voltar ao início
                  </button>
                </div>
              </div>
            </div>
          ) : (
            <div className="transcript" aria-label="Histórico da conversa">
              {messages.length === 0 && !live && !remoteRunning ? (
                <div className="chat-empty">
                  <BrandMark size={40} />
                  <h2>Comece a conversa</h2>
                  <p>Peça um diagnóstico, uma revisão de código ou uma automação. O Zerith usa as ferramentas do seu PC e pede sua aprovação antes de agir.</p>
                  <div className="chat-empty-chips">
                    {['Investigar um incidente de rede', 'Revisar um pull request', 'Automatizar um runbook'].map((s) => (
                      <button
                        key={s}
                        type="button"
                        className="suggestion-chip"
                        onClick={() => {
                          setDraft(s);
                          textareaRef.current?.focus();
                        }}
                      >
                        <Plus size={13} aria-hidden="true" /> {s}
                      </button>
                    ))}
                  </div>
                </div>
              ) : null}

              {(searchOpen && searchQuery.trim()
                ? messages.filter((m) =>
                    `${m.content}\n${m.reasoning || ''}`.toLowerCase().includes(searchQuery.trim().toLowerCase()),
                  )
                : messages
              ).map((m) =>
                m.role === 'user' ? (
                  <div key={m.id} className="msg-row msg-row--user">
                    <div className="msg-user-bubble">
                      {m.images && m.images.length > 0 ? (
                        <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap', marginBottom: 6 }}>
                          {m.images.map((src, i) => (
                            <img
                              key={i}
                              src={src}
                              alt="Foto enviada"
                              style={{
                                width: 88,
                                height: 88,
                                objectFit: 'cover',
                                borderRadius: 10,
                                border: '1px solid rgba(255,255,255,0.16)',
                              }}
                            />
                          ))}
                        </div>
                      ) : null}
                      <p className="msg-user-text">{m.content}</p>
                    </div>
                    <span className="msg-user-time" aria-hidden="true">
                      {formatClock(m.createdAt)}
                    </span>
                  </div>
                ) : (
                  <article key={m.id} className="assistant-msg" aria-label="Resposta do Zerith">
                    <header className="assistant-head">
                      <BrandMark size={23} />
                      <span className="assistant-name">Zerith</span>
                      <span className="assistant-time">{formatClock(m.createdAt)}</span>
                    </header>
                    <div className="assistant-body">
                      {m.reasoning ? (
                        <ReasoningBlock part={{ kind: 'reasoning', id: `hist-reason-${m.id}`, text: m.reasoning, state: 'done' }} />
                      ) : null}
                      {m.steps ? <StepsGroup steps={m.steps} /> : null}
                      {m.content ? (
                        <div className="part part--text">
                          <Markdown
                            text={m.content}
                            onNotice={(message, tone) => app.toast(message, tone || 'success')}
                            onOpenLink={(url) => void app.openLink(url)}
                          />
                        </div>
                      ) : null}
                    </div>
                    <footer className="assistant-foot">
                      <span className="assistant-meta">
                        <span>{historyMetaBits.join(' · ')}</span>
                      </span>
                      {m.content.trim() ? (
                        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                          <button
                            type="button"
                            className="copy-answer-btn"
                            onClick={() => void toggleSpeakMessage(m.id, m.content)}
                            aria-label={speakingMsgId === m.id ? 'Parar leitura' : 'Ouvir resposta'}
                          >
                            {speakingMsgId === m.id ? (
                              <Square size={11} fill="currentColor" aria-hidden="true" />
                            ) : (
                              <Volume2 size={13} aria-hidden="true" />
                            )}
                            {speakingMsgId === m.id ? 'Parar' : 'Ouvir'}
                          </button>
                          <button
                            type="button"
                            className="copy-answer-btn"
                            onClick={() => void copyAnswer(m.content)}
                            aria-label="Copiar resposta"
                          >
                            <Copy size={13} aria-hidden="true" /> Copiar
                          </button>
                        </span>
                      ) : null}
                    </footer>
                  </article>
                ),
              )}

              {live ? (
                <article className={`assistant-msg assistant-msg--live ${live.status === 'streaming' ? 'is-streaming' : ''}`} aria-label="Resposta do Zerith">
                  <header className="assistant-head">
                    <BrandMark size={23} />
                    <span className="assistant-name">Zerith</span>
                    {live.status === 'streaming' ? (
                      <span className="assistant-live">
                        <span className="live-dot live-dot--sapphire" aria-hidden="true" />
                        ao vivo
                      </span>
                    ) : live.endedAt ? (
                      <span className="assistant-time">{formatClock(live.endedAt)}</span>
                    ) : null}
                  </header>

                  <div className="assistant-body">
                    {live.parts.length === 0 && live.status === 'streaming' ? (
                      <div className="thinking-row" aria-label="O Zerith está começando a responder">
                        <span className="thinking-dots" aria-hidden="true">
                          <i />
                          <i />
                          <i />
                        </span>
                        <span>{streamStatus === 'reconnecting' ? 'Reconectando…' : 'Preparando o raciocínio…'}</span>
                      </div>
                    ) : null}
                    {live.parts.map((part, index) => renderPart(part, index === live.parts.length - 1))}
                  </div>

                  {live.status === 'done' ? (
                    <footer className="assistant-foot">
                      <span className="assistant-meta">
                        <span>{liveMetaBits.join(' · ')}</span>
                      </span>
                      {liveText.trim() ? (
                        <button type="button" className="copy-answer-btn" onClick={() => void copyAnswer(liveText)} aria-label="Copiar resposta">
                          <Copy size={13} aria-hidden="true" /> Copiar
                        </button>
                      ) : null}
                    </footer>
                  ) : null}

                  {live.status === 'failed' ? (
                    <div className="turn-error" role="alert">
                      <span className="turn-error-icon" aria-hidden="true">
                        {live.errorKind === 'transport' ? <WifiOff size={18} /> : <TriangleAlert size={18} />}
                      </span>
                      <div className="turn-error-text">
                        <strong>{live.errorKind === 'transport' ? 'Não foi possível acompanhar o turno' : 'O turno não foi concluído'}</strong>
                        <p>{live.error || 'Algo deu errado ao falar com o seu PC.'}</p>
                      </div>
                      <div className="turn-error-actions">
                        {live.errorKind === 'transport' ? (
                          transportAuthError ? (
                            <button
                              type="button"
                              className="btn btn--ghost btn--sm"
                              onClick={() => void app.logout({ notice: 'Sua sessão expirou. Pareie o iPhone novamente para continuar.' })}
                            >
                              <Lock size={14} aria-hidden="true" /> Parear novamente
                            </button>
                          ) : (
                            <button type="button" className="btn btn--ghost btn--sm" onClick={retryTransport}>
                              <RefreshCw size={14} aria-hidden="true" /> Reconectar
                            </button>
                          )
                        ) : (
                          <button type="button" className="btn btn--ghost btn--sm" onClick={() => void retryRuntime()} disabled={sending}>
                            {sending ? <Loader2 size={14} className="spin" aria-hidden="true" /> : <RotateCcw size={14} aria-hidden="true" />} Tentar novamente
                          </button>
                        )}
                      </div>
                    </div>
                  ) : null}

                  {live.status === 'cancelled' ? (
                    <div className="turn-cancelled" role="status">
                      <span className="turn-cancelled-icon" aria-hidden="true">
                        <Square size={10} fill="currentColor" />
                      </span>
                      <span className="turn-cancelled-text">Resposta interrompida por você.</span>
                      <button type="button" className="link-btn" onClick={() => void retryRuntime()} disabled={sending}>
                        {sending ? <Loader2 size={13} className="spin" aria-hidden="true" /> : <RotateCcw size={13} aria-hidden="true" />}
                        Tentar novamente
                      </button>
                    </div>
                  ) : null}
                </article>
              ) : null}

              {remoteRunning ? (
                <div className="remote-typing" role="status" aria-live="polite">
                  <div className="remote-typing-bubble">
                    <span className="stream-bars" aria-hidden="true">
                      <i />
                      <i />
                      <i />
                      <i />
                    </span>
                    <span>O Zerith está trabalhando nesta conversa…</span>
                  </div>
                  <span className="remote-typing-note">A resposta aparece aqui assim que o turno terminar.</span>
                </div>
              ) : null}

              <div className="transcript-end" aria-hidden="true" />
            </div>
          )}
        </div>

        {showJump && !loading && !loadError ? (
          <button
            type="button"
            className={`jump-btn ${newBelow ? 'jump-btn--new' : ''}`}
            onClick={() => {
              app.haptic('light');
              scrollToBottom(!streaming);
            }}
            aria-label="Ir para o fim da conversa"
          >
            <ArrowDown size={15} aria-hidden="true" />
            <span>Ir para o fim</span>
            {newBelow ? <span className="jump-dot" aria-hidden="true" /> : null}
          </button>
        ) : null}
      </div>

      {!loading && !loadError ? (
        <div className="composer-wrap">
          {composerError ? (
            <div className="composer-error" role="alert">
              <TriangleAlert size={14} aria-hidden="true" />
              <span>{composerError}</span>
              <button type="button" className="composer-error-close" onClick={() => setComposerError(null)} aria-label="Dispensar aviso">
                <X size={13} />
              </button>
            </div>
          ) : null}
          <div style={{ display: 'flex', justifyContent: 'flex-start', padding: '0 2px 6px' }}>
            <button
              type="button"
              onClick={() => {
                const order: TurnMode[] = ['autoSafe', 'default', 'plan'];
                const idx = order.indexOf(turnMode);
                const next = order[(idx + 1) % order.length];
                setTurnMode(next);
                setPref(PREF_KEYS.turnMode, next);
                nativeVoiceSetConfig({ turnMode: next });
                app.haptic('selection');
                const label =
                  next === 'autoSafe'
                    ? 'Autônomo (com travas)'
                    : next === 'plan'
                      ? 'Plano (somente leitura)'
                      : 'Padrão (pede confirmação)';
                app.toast(`Modo: ${label}`, 'info');
              }}
              style={{
                display: 'inline-flex',
                alignItems: 'center',
                gap: 6,
                height: 24,
                padding: '0 10px',
                borderRadius: 999,
                fontSize: 11,
                fontWeight: 600,
                background: turnMode === 'autoSafe' ? 'var(--ok-soft)' : 'var(--layer-2)',
                color: turnMode === 'autoSafe' ? 'var(--ok-text)' : 'var(--label-secondary)',
                border: '1px solid var(--line)',
              }}
              aria-label="Trocar modo de permissão"
            >
              <span
                style={{
                  width: 6,
                  height: 6,
                  borderRadius: 999,
                  background: turnMode === 'autoSafe' ? 'var(--ok-text)' : turnMode === 'plan' ? 'var(--warn-text)' : 'var(--label-tertiary)',
                }}
              />
              {turnMode === 'autoSafe' ? 'Autônomo' : turnMode === 'plan' ? 'Plano' : 'Padrão'}
            </button>
          </div>
          {pendingImages.length > 0 ? (
            <div style={{ display: 'flex', gap: 8, padding: '0 2px 8px', flexWrap: 'wrap' }}>
              {pendingImages.map((img) => (
                <div key={img.id} style={{ position: 'relative', width: 58, height: 58 }}>
                  <img
                    src={img.dataUrl}
                    alt={img.name}
                    style={{
                      width: 58,
                      height: 58,
                      objectFit: 'cover',
                      borderRadius: 10,
                      border: '1px solid var(--line)',
                      display: 'block',
                    }}
                  />
                  <button
                    type="button"
                    onClick={() => setPendingImages((prev) => prev.filter((p) => p.id !== img.id))}
                    aria-label="Remover foto"
                    style={{
                      position: 'absolute',
                      top: -5,
                      right: -5,
                      width: 20,
                      height: 20,
                      borderRadius: 999,
                      background: 'rgba(15,17,22,0.92)',
                      color: '#fff',
                      border: '1px solid rgba(255,255,255,0.2)',
                      display: 'inline-flex',
                      alignItems: 'center',
                      justifyContent: 'center',
                    }}
                  >
                    <X size={11} />
                  </button>
                </div>
              ))}
            </div>
          ) : null}
          <form className={`composer ${streaming ? 'composer--streaming' : ''}`} onSubmit={onComposerSubmit}>
            <input
              ref={fileInputRef}
              type="file"
              accept="image/*"
              multiple
              style={{ display: 'none' }}
              onChange={(e) => {
                void handlePickImages(e.target.files);
                e.currentTarget.value = '';
              }}
            />
            {!streaming ? (
              <button
                type="button"
                onClick={() => fileInputRef.current?.click()}
                aria-label="Anexar foto"
                title="Enviar foto (etiqueta ONT, erro OLT)"
                style={{
                  display: 'inline-flex',
                  alignItems: 'center',
                  justifyContent: 'center',
                  width: 34,
                  height: 34,
                  borderRadius: 999,
                  flexShrink: 0,
                  color: 'var(--label-secondary)',
                  background: 'transparent',
                  alignSelf: 'flex-end',
                  marginBottom: 2,
                }}
              >
                <Camera size={19} strokeWidth={1.8} aria-hidden="true" />
              </button>
            ) : null}
            <textarea
              ref={textareaRef}
              className="composer-input"
              rows={1}
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={onComposerKeyDown}
              placeholder={streaming ? 'Escreva para orientar o Zerith…' : 'Pergunte ou peça uma alteração…'}
              aria-label={streaming ? 'Orientar o Zerith durante a resposta' : 'Mensagem para o Zerith'}
              enterKeyHint="send"
              autoCapitalize="sentences"
              autoCorrect="on"
              spellCheck
              maxLength={100000}
            />
            <div className="composer-actions">
              {streaming ? (
                <button
                  type="button"
                  className={`composer-stop ${cancelling ? 'is-busy' : ''}`}
                  onClick={() => void handleStop()}
                  disabled={cancelling}
                  aria-label={cancelling ? 'Interrompendo resposta…' : 'Interromper resposta'}
                  title="Interromper resposta"
                >
                  {cancelling ? <Loader2 size={17} className="spin" aria-hidden="true" /> : <Square size={12} fill="currentColor" aria-hidden="true" />}
                </button>
              ) : null}
              {!streaming || draft.trim() ? (
                <button
                  type="submit"
                  className={`composer-send ${streaming ? 'composer-send--steer' : ''}`}
                  disabled={(!draft.trim() && pendingImages.length === 0) || sending || steering}
                  aria-label={streaming ? 'Enviar orientação' : 'Enviar mensagem'}
                  title={streaming ? 'Enviar orientação' : 'Enviar mensagem'}
                >
                  {sending || steering ? (
                    <Loader2 size={18} className="spin" aria-hidden="true" />
                  ) : streaming ? (
                    <ArrowUp size={18} strokeWidth={2.4} aria-hidden="true" />
                  ) : (
                    <ArrowUp size={19} strokeWidth={2.5} aria-hidden="true" />
                  )}
                </button>
              ) : null}
            </div>
          </form>
          <p className="composer-foot">
            {streaming ? (
              <>
                <span className="composer-foot-dot" aria-hidden="true" />
                O Zerith está trabalhando. Toque no quadrado para interromper ou escreva para orientar.
              </>
            ) : (
              <>
                <Lock size={10} aria-hidden="true" />
                O Zerith pede aprovação antes de ações de risco.
              </>
            )}
          </p>
        </div>
      ) : null}

      {/* ── Bottom sheets ─────────────────────────────────────────────────── */}
      {pendingApproval ? (
        <ApprovalSheet
          key={`approval-${pendingApproval.id}`}
          pending={pendingApproval}
          onDecide={decideApproval}
          onDone={finishApproval}
          onCancelTurn={cancelTurnForSheet}
        />
      ) : null}

      {pendingQuestion && !pendingApproval ? (
        <QuestionSheet
          key={`question-${pendingQuestion.id}`}
          pending={pendingQuestion}
          onSubmit={submitQuestion}
          onDone={finishQuestion}
          onCancelTurn={cancelTurnForSheet}
        />
      ) : null}

      {sheet === 'insights' ? <InsightsSheet sessionId={sessionId} onClose={() => setSheet(null)} /> : null}

      {sheet === 'menu' && session ? (
        <BottomSheet dismissible onDismiss={() => setSheet(null)} ariaLabel="Opções da conversa" initialFocus=".menu-item" className="sheet--menu" layerClassName="sheet-layer--menu">
          <div className="menu-head">
            <span className="menu-head-icon" aria-hidden="true">
              <BrandMark size={26} />
            </span>
            <div className="menu-head-text">
              <strong>{session.title}</strong>
              <small>
                {wsName} · {modelLabel}
              </small>
            </div>
          </div>
          <div className="menu-list" role="menu" aria-label="Ações da conversa">
            <button type="button" className="menu-item" role="menuitem" onClick={() => setSheet('insights')}>
              <span className="menu-item-icon" aria-hidden="true">
                <Info size={17} />
              </span>
              <span className="menu-item-text">
                <strong>Informações da conversa</strong>
                <small>Contexto, tokens, custo e modelo.</small>
              </span>
            </button>
            <button
              type="button"
              className="menu-item"
              role="menuitem"
              onClick={() => {
                setSheet(null);
                setSearchOpen(true);
                window.setTimeout(() => searchInputRef.current?.focus(), 60);
              }}
            >
              <span className="menu-item-icon" aria-hidden="true">
                <Search size={17} />
              </span>
              <span className="menu-item-text">
                <strong>Buscar na conversa</strong>
                <small>Encontre serial, IP, MAC ou comando no histórico.</small>
              </span>
            </button>
            <button type="button" className="menu-item" role="menuitem" onClick={openRename}>
              <span className="menu-item-icon" aria-hidden="true">
                <Pencil size={17} />
              </span>
              <span className="menu-item-text">
                <strong>Renomear conversa</strong>
                <small>Dê um nome fácil de encontrar depois.</small>
              </span>
            </button>
            <button
              type="button"
              className="menu-item"
              role="menuitem"
              onClick={() => {
                setSheet(null);
                openModelSheet();
              }}
            >
              <span className="menu-item-icon menu-item-icon--violet" aria-hidden="true">
                <Sparkles size={17} />
              </span>
              <span className="menu-item-text">
                <strong>Alterar modelo</strong>
                <small>Agora: {modelLabel}.</small>
              </span>
            </button>
            <button
              type="button"
              className="menu-item menu-item--danger"
              role="menuitem"
              onClick={() => {
                app.haptic('warning');
                setDeleteError(null);
                setSheet('delete');
              }}
              disabled={Boolean(streaming || remoteRunning)}
              aria-describedby={streaming || remoteRunning ? 'menu-delete-hint' : undefined}
            >
              <span className="menu-item-icon menu-item-icon--danger" aria-hidden="true">
                <Trash2 size={17} />
              </span>
              <span className="menu-item-text">
                <strong>Excluir conversa</strong>
                <small id="menu-delete-hint">
                  {streaming || remoteRunning ? 'Interrompa o turno em andamento para excluir.' : 'Remove a conversa e as mensagens do PC.'}
                </small>
              </span>
            </button>
          </div>
          <button type="button" className="btn btn--ghost menu-close" onClick={() => setSheet(null)}>
            Fechar
          </button>
          <div className="sheet-safe-space" />
        </BottomSheet>
      ) : null}

      {sheet === 'rename' && session ? (
        <BottomSheet
          dismissible={!renameBusy}
          onDismiss={() => {
            if (!renameBusy) setSheet(null);
          }}
          ariaLabel="Renomear conversa"
          initialFocus=".rename-input"
          className="sheet--form"
          layerClassName="sheet-layer--form"
        >
          <form onSubmit={(e) => void submitRename(e)} noValidate>
            <div className="form-sheet-head">
              <span className="eyebrow">Título da conversa</span>
              <h2 className="sheet-title">Renomear conversa</h2>
              <p className="sheet-desc">Um bom título resume o assunto e ajuda a encontrar a conversa depois.</p>
            </div>
            <label className="field-label" htmlFor="rename-input">
              Novo título
            </label>
            <div className={`field-control field-control--plain ${renameError ? 'has-error' : ''}`}>
              <input
                id="rename-input"
                className="field-input rename-input"
                type="text"
                value={renameValue}
                onChange={(e) => {
                  setRenameValue(e.target.value);
                  if (renameError) setRenameError(null);
                }}
                placeholder="Ex.: Diagnóstico do enlace SP–RJ"
                maxLength={120}
                autoComplete="off"
                autoCapitalize="sentences"
                enterKeyHint="done"
                disabled={renameBusy}
                aria-invalid={renameError ? true : undefined}
                aria-describedby={renameError ? 'rename-error' : 'rename-count'}
              />
            </div>
            <div className="field-foot">
              {renameError ? (
                <p className="field-error" id="rename-error" role="alert">
                  <TriangleAlert size={13} aria-hidden="true" /> {renameError}
                </p>
              ) : (
                <span />
              )}
              <span className="field-count" id="rename-count">
                {renameValue.trim().length}/120
              </span>
            </div>
            <div className="form-sheet-actions">
              <button type="button" className="btn btn--ghost" onClick={() => setSheet(null)} disabled={renameBusy}>
                Cancelar
              </button>
              <button type="submit" className="btn btn--primary" disabled={renameBusy || !renameValue.trim()}>
                {renameBusy ? <Loader2 size={16} className="spin" aria-hidden="true" /> : <Check size={16} aria-hidden="true" />}
                {renameBusy ? 'Salvando…' : 'Salvar título'}
              </button>
            </div>
          </form>
          <div className="sheet-safe-space" />
        </BottomSheet>
      ) : null}

      {sheet === 'model' && session ? (
        <ModelPickerSheet
          models={models}
          selected={session.model}
          onSelect={(id) => void changeModel(id)}
          onClose={() => setSheet(null)}
          title="Alterar modelo"
          eyebrow="Inteligência"
          description="O próximo turno desta conversa usará o modelo escolhido. O histórico é mantido."
        />
      ) : null}

      {sheet === 'delete' && session ? (
        <BottomSheet
          dismissible={!deleteBusy}
          onDismiss={() => {
            if (!deleteBusy) setSheet(null);
          }}
          role="alertdialog"
          ariaLabel="Excluir conversa"
          labelledBy="delete-title"
          describedBy="delete-desc"
          initialFocus=".delete-cancel"
          className="sheet--confirm"
          layerClassName="sheet-layer--confirm"
        >
          <div className="confirm-head">
            <span className="confirm-icon" aria-hidden="true">
              <Trash2 size={22} />
            </span>
            <div>
              <span className="eyebrow confirm-eyebrow">Ação permanente</span>
              <h2 id="delete-title" className="sheet-title">
                Excluir esta conversa?
              </h2>
            </div>
          </div>
          <p className="confirm-desc" id="delete-desc">
            <strong>“{truncate(session.title, 70)}”</strong> e todas as mensagens serão removidas do seu PC. Não é possível desfazer.
          </p>
          {streaming || remoteRunning ? (
            <div className="sheet-inline-error" role="status">
              <TriangleAlert size={15} aria-hidden="true" />
              <span>O Zerith ainda está respondendo. Interrompa o turno antes de excluir.</span>
            </div>
          ) : null}
          {deleteError ? (
            <div className="sheet-inline-error" role="alert">
              <TriangleAlert size={15} aria-hidden="true" />
              <span>{deleteError}</span>
            </div>
          ) : null}
          <div className="form-sheet-actions">
            <button type="button" className="btn btn--ghost delete-cancel" onClick={() => setSheet(null)} disabled={deleteBusy}>
              Cancelar
            </button>
            <button
              type="button"
              className="btn btn--danger"
              onClick={() => void confirmDelete()}
              disabled={deleteBusy || Boolean(streaming || remoteRunning)}
            >
              {deleteBusy ? <Loader2 size={16} className="spin" aria-hidden="true" /> : <Trash2 size={15} aria-hidden="true" />}
              {deleteBusy ? 'Excluindo…' : 'Excluir conversa'}
            </button>
          </div>
          <div className="sheet-safe-space" />
        </BottomSheet>
      ) : null}

      {pendingApproval ? (
        <span className="sr-only" role="status">
          Aprovação necessária: {approvalToolLabel(pendingApproval.tool)}. {pendingApproval.summary}
        </span>
      ) : null}
      {!pendingApproval && pendingQuestion ? (
        <span className="sr-only" role="status">
          O Zerith tem uma pergunta: {pendingQuestion.questions[0]?.question}
        </span>
      ) : null}
      {session && !live && !loading && !loadError ? (
        <span className="sr-only" aria-live="polite">
          {remoteRunning ? 'O Zerith está respondendo.' : 'Conversa carregada.'}
        </span>
      ) : null}
      {live?.status === 'done' ? (
        <span className="sr-only" role="status" aria-live="polite">
          Resposta concluída.
        </span>
      ) : null}
      {live?.status === 'cancelled' ? (
        <span className="sr-only" role="status" aria-live="polite">
          Resposta interrompida.
        </span>
      ) : null}
      <span className="sr-only">{providerTxt}</span>
    </div>
  );
}
