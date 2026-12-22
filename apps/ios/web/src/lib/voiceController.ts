import {
  currentLifecycle,
  nativeNotifyLocal,
  nativeVoiceCancelSpeech,
  nativeVoiceLiveCue,
  nativeVoiceLiveToolResult,
  nativeVoiceLiveUnavailable,
  nativeVoicePlayAudio,
  nativeVoiceSetApproval,
  nativeVoiceSetConfig,
  nativeVoiceSetState,
  nativeVoiceSetToolActivity,
  nativeVoiceSpeak,
  nativeVoiceStart,
  nativeVoiceStartLive,
  nativeVoiceStopLive,
  onNativeLifecycle,
  onVoiceEvent,
  type NativeVoiceToolActivity,
} from './bridge';
import { friendlyError } from './errors';
import { followTurn } from './followTurn';
import { getPref, getVoiceTurnMode, PREF_KEYS, setPref } from './storage';
import { readQuestions, spokenIntent, type SpokenQuestions } from './voiceDialog';
import { cleanForSpeech, SentenceSplitter } from './voiceSentences';
import {
  VoiceNarrator,
  approvalSpeech,
  describeToolCall,
  formatFixedStatusCue,
  normalizeSpeech,
  sanitizeSpeechText,
  type ApprovalByVoice,
  type VoiceMilestone,
  type VoiceNarrationMode,
} from './voiceNarration';
import { bumpVoiceDiagnostic, recordVoiceDiagnostic } from './voiceDiagnostics';
import type { ApprovalEventData, StartTurnInput, TurnEvent, ZerithClient } from './types';
import { mayHaveStarted, startTurnOnce } from './startTurnOnce';

// What to say when a task did not start, or may have.
function startFailure(err: unknown): string {
  const msg = friendlyError(err);
  if (mayHaveStarted(err)) return `${msg} A tarefa pode ter começado: confira a conversa antes de pedir de novo.`;
  if ((err as { code?: unknown } | null)?.code === 'turn_in_progress') return `${msg} Este pedido não foi iniciado.`;
  return msg;
}

export interface VoiceControllerDeps {
  client: ZerithClient;
  openChat: (sessionId: string) => void;
  pushToast: (msg: string, tone?: 'default' | 'info' | 'success' | 'warning' | 'error') => void;
}

const LOST = 'Perdi a conexão com o PC. A tarefa continua lá e eu aviso quando voltar.';
const GAVE_UP = 'Não consegui retomar a conexão com o PC. Confira o resultado na conversa de voz.';

/** A task started by voice, through Gemini Live or the plain microphone. */
interface VoiceTask {
  turnId: string;
  live: boolean;
  unsubscribe: () => void;
  release: () => void;
  startedAt: number;
  narration: VoiceNarrator;
  firstProgressRecorded: boolean;
  pendingQuestion: SpokenQuestions | null;
}

const DESTRUCTIVE_RE = /\b(reboot|reload|reset|factory|erase|wipe|format|shutdown|poweroff|delete|remove|rm\s+-rf|drop\s+table|truncate|uninstall)\b/i;
const RATE_LIMIT_RE = /\b429\b|rate[\s_-]?limit|too many requests|limite de requisi|quota/i;

function approvalByVoice(tool: string, summary: string): ApprovalByVoice {
  if (getPref(PREF_KEYS.voiceApproval) === '0') return 'touch';
  return DESTRUCTIVE_RE.test(`${tool} ${summary}`) ? 'critical' : 'simple';
}

function minCharsForTtsModel(model: string): number {
  if (model === 'local:ios-speech') return 24;
  if (model.startsWith('edge:')) return 60;
  if (model.endsWith(':free')) return 220;
  return 90;
}

/**
 * Conecta os eventos nativos do orb de voz (`Swift`) ao motor real do Zerith
 * usando uma ÚNICA conversa dedicada (`profile: 'voice'`, título "Voz").
 *
 * - TTS: padrão local (`local:ios-speech`, sem limite de requisições); se o usuário
 *   escolher um modelo OpenRouter (`:free` ou pago), agrupa frases para reduzir chamadas
 *   e faz fallback automático para `AVSpeechSynthesizer` em caso de 429/erro.
 * - STT: padrão grátis Apple Speech `pt-BR` (`local:ios-speech`); se o usuário escolher um
 *   modelo OpenRouter STT, transcreve o clip gravado com fallback para o texto local.
 * - Aprovação por voz: ações destrutivas só com a palavra "confirmo".
 */
export class VoiceController {
  private readonly deps: VoiceControllerDeps;
  private voiceSessionId: string | null = null;
  private voiceSessionTagged = false;
  private ensureSessionPromise: Promise<string> | null = null;
  private contextRefreshPromise: Promise<void> | null = null;
  /** The running task of the plain microphone; Live tasks are in `activeLiveStreams`. */
  private task: VoiceTask | null = null;
  private starting: Promise<void> | null = null;
  private unsubscribeNative: (() => void) | null = null;
  private unsubscribeLifecycle: (() => void) | null = null;
  private lastSpokenNorm = '';
  private ttsChain: Promise<void> = Promise.resolve();
  private ttsEpoch = 0;
  private notifiedTtsFallback = false;
  private defaultAutoTts: string | null = null;
  private conciergeAvailable: boolean | null = null;
  private geminiLiveAvailable: boolean | null = null;
  private recentTurns: Array<{ role: 'user' | 'assistant'; text: string }> = [];
  private activeLiveStreams = new Map<string, VoiceTask>();
  private narrationTick: number | null = null;
  // Serializes `executar_no_zerith` turns for the singleton Voz session:
  // Gemini Live may issue parallel NON_BLOCKING calls, but the mobile backend
  // accepts only one active turn per session (409 turn_in_progress otherwise).
  private liveTurnGate: Promise<void> = Promise.resolve();
  private queuedLiveCalls = new Set<string>();
  private pendingApprovalTurnId: string | null = null;
  private recentLiveRequests = new Map<string, { at: number; callId: string; running: boolean }>();
  /** Calls Gemini dropped because the user spoke; their tasks keep running. */
  private droppedLiveCalls = new Set<string>();
  /** Dropped call → the newer call that asked for the same thing. */
  private replyTo = new Map<string, string>();
  private seenLiveCallIds = new Map<string, number>();
  private liveToolActivities: NativeVoiceToolActivity[] = [];
  private liveToolClearTimer: number | null = null;
  private disposed = false;

  constructor(deps: VoiceControllerDeps) {
    this.deps = deps;
    this.voiceSessionId = getPref(PREF_KEYS.voiceSessionId) || null;
  }

  private get mode(): VoiceNarrationMode {
    const raw = getPref(PREF_KEYS.voiceNarration);
    return raw === 'balanced' || raw === 'detailed' ? raw : 'quiet';
  }

  private get ttsModel(): string {
    return getPref(PREF_KEYS.voiceTtsModel) || this.defaultAutoTts || 'local:ios-speech';
  }

  private get sttModel(): string {
    return getPref(PREF_KEYS.voiceSttModel) || 'local:ios-speech';
  }

  private shouldUseGeminiLive(): boolean {
    return this.geminiLiveAvailable === true && getPref(PREF_KEYS.voiceGeminiLive) !== '0';
  }

  private rememberTurn(role: 'user' | 'assistant', text: string): void {
    const clean = text.trim();
    if (!clean) return;
    this.recentTurns.push({ role, text: clean.slice(0, 300) });
    if (this.recentTurns.length > 10) {
      this.recentTurns = this.recentTurns.slice(-10);
    }
    const ctx = this.contextFromRecent();
    this.saveContextCache(ctx.initialFeed, ctx.conversationContext);
  }

  start(): void {
    if (this.unsubscribeNative) return;
    nativeVoiceSetConfig({
      useCloudStt: this.sttModel !== 'local:ios-speech',
      continuousMode: getPref(PREF_KEYS.voiceContinuous) === '1',
      turnMode: getVoiceTurnMode(),
      orbStyle: getPref(PREF_KEYS.voiceOrbStyle) || 'fluid',
    });
    void this.syncInventoryContextualTerms();
    void this.syncVoiceCapabilities();
    // Aquece o cache local de contexto em background para o próximo Live começar sem esperar rede.
    // Só faz isso se a sessão de voz já existe, para não criar uma sessão "Voz" em toda abertura do app.
    if (this.voiceSessionId) {
      void this.refreshVoiceContextSummary();
    }
    if (this.narrationTick === null) {
      // Tick leve (1s) só para vencimento/TTL de marcos; não gera fala por si.
      this.narrationTick = window.setInterval(() => this.tickNarration(), 1000);
    }
    if (!this.unsubscribeLifecycle) {
      this.unsubscribeLifecycle = onNativeLifecycle((state) => {
        if (state === 'active' && !this.disposed) {
          void this.syncVoiceCapabilities();
        }
      });
    }
    this.unsubscribeNative = onVoiceEvent((ev) => {
      if (this.disposed) return;
      switch (ev.type) {
        case 'transcript':
          if (ev.isFinal && ev.text.trim()) {
            void this.handleUserSpeech(ev.text.trim());
          }
          break;
        case 'transcriptAudio':
          void this.handleUserAudio(ev.audioBase64, ev.format, ev.fallbackText);
          break;
        case 'interrupt':
          void this.cancelActive();
          break;
        case 'approval':
          void this.handleApproval(ev.turnId, ev.approvalId, ev.decision);
          break;
        case 'continuousChanged':
          setPref(PREF_KEYS.voiceContinuous, ev.enabled ? '1' : '0');
          break;
        case 'openSession':
          void this.openVoiceSession();
          break;
        case 'liveStartRequested':
          void this.handleLiveStartRequested();
          break;
        case 'liveToolCall':
          void this.handleLiveToolCall(ev.callId, ev.pedido);
          break;
        case 'liveToolCancelled':
          // Gemini drops its open calls whenever the user speaks over it.
          // That is not "stop": the task goes on and its result is spoken.
          // Stopping is `liveCancelTasks`.
          for (const cid of ev.ids || []) {
            if (this.queuedLiveCalls.has(cid) || this.activeLiveStreams.has(cid)) this.droppedLiveCalls.add(cid);
          }
          break;
        case 'liveCancelTasks':
          void this.cancelLiveTasksFromVoice();
          break;
        case 'liveTaskStatus':
          this.handleLiveTaskStatus(ev.callId);
          break;
        case 'liveSteerTask':
          void this.handleLiveSteerTask(ev.callId, ev.instrucao);
          break;
        case 'liveAnswerQuestion':
          void this.handleLiveAnswerQuestion(ev.callId, ev.resposta);
          break;
        case 'liveGoAway':
          bumpVoiceDiagnostic('reconnects');
          // Reconexão proativa: contexto já está em memória/cache local.
          void this.handleLiveStartRequested();
          break;
        case 'orbStyleChanged':
          setPref(PREF_KEYS.voiceOrbStyle, ev.style);
          break;
        case 'liveDisconnected':
          if (ev.reason) {
            this.deps.pushToast('Gemini Live encerrado — toque para reconectar ou usar Concierge.', 'warning');
          }
          break;
        case 'speechDone':
          if (!this.task) {
            nativeVoiceSetState('idle', { status: 'Toque para falar' });
          } else if (!this.task.narration.snapshot().pendingApproval) {
            nativeVoiceSetState('acting', { status: 'Executando...' });
          }
          break;
      }
    });
  }

  private async syncVoiceCapabilities(): Promise<void> {
    try {
      const models = await this.deps.client.getVoiceModels();
      if (this.disposed) return;
      this.defaultAutoTts = models.edgeTtsAvailable ? 'edge:pt-BR-FranciscaNeural' : null;
      this.conciergeAvailable = Boolean(models.conciergeProvider);
      this.geminiLiveAvailable = Boolean(models.geminiLiveAvailable);
      nativeVoiceSetConfig({
        preferGeminiLive: this.shouldUseGeminiLive(),
        turnMode: getVoiceTurnMode(),
        orbStyle: getPref(PREF_KEYS.voiceOrbStyle) || 'fluid',
        narrationMode: this.mode,
      });
    } catch {
      // Silencioso: mantém voz local e tenta o fluxo normal.
    }
  }

  private cleanContextLine(raw: string): string {
    return raw
      .replace(/```[\s\S]*?```/g, ' [código] ')
      .replace(/[*`#]+/g, '')
      .replace(/\s+/g, ' ')
      .trim();
  }

  private formatContext(items: Array<{ id: string; role: 'user' | 'assistant'; text: string }>): {
    conversationContext: string;
    initialFeed: Array<{ id: string; role: 'user' | 'assistant'; text: string }>;
  } {
    const initialFeed = items
      .map((t) => ({
        id: t.id,
        role: t.role,
        text: this.cleanContextLine(t.text).slice(0, 280),
      }))
      .filter((t) => t.text.length > 0);
    const conversationContext = initialFeed
      .map((t) => `${t.role === 'user' ? 'Usuário' : 'Zerith'}: ${t.text}`)
      .join('\n')
      .slice(-2400);
    return { conversationContext, initialFeed };
  }

  private contextFromRecent(): {
    conversationContext: string;
    initialFeed: Array<{ id: string; role: 'user' | 'assistant'; text: string }>;
  } {
    return this.formatContext(
      this.recentTurns.slice(-10).map((t, i) => ({
        id: `recent-${i}`,
        role: t.role,
        text: t.text,
      })),
    );
  }

  private saveContextCache(
    initialFeed: Array<{ id: string; role: 'user' | 'assistant'; text: string }>,
    conversationContext: string,
  ): void {
    try {
      setPref(
        PREF_KEYS.voiceContextCache,
        JSON.stringify({
          baseUrl: this.deps.client.baseUrl,
          savedAt: Date.now(),
          initialFeed: initialFeed.slice(-10),
          conversationContext,
        }),
      );
    } catch {
      /* armazenamento indisponível: memória da sessão basta */
    }
  }

  private loadLocalVoiceContext(): {
    conversationContext: string;
    initialFeed: Array<{ id: string; role: 'user' | 'assistant'; text: string }>;
  } {
    const recent = this.contextFromRecent();
    if (recent.initialFeed.length > 0) return recent;
    const raw = getPref(PREF_KEYS.voiceContextCache);
    if (!raw) return { conversationContext: '', initialFeed: [] };
    try {
      const parsed = JSON.parse(raw) as {
        baseUrl?: string;
        savedAt?: number;
        initialFeed?: Array<{ id?: string; role?: string; text?: string }>;
      };
      if (
        parsed.baseUrl !== this.deps.client.baseUrl ||
        !parsed.savedAt ||
        Date.now() - parsed.savedAt > 24 * 60 * 60 * 1000 ||
        !Array.isArray(parsed.initialFeed)
      ) {
        return { conversationContext: '', initialFeed: [] };
      }
      const items = parsed.initialFeed
        .filter((m) => (m.role === 'user' || m.role === 'assistant') && typeof m.text === 'string')
        .map((m, i) => ({
          id: typeof m.id === 'string' && m.id ? m.id : `cache-${i}`,
          role: m.role as 'user' | 'assistant',
          text: String(m.text || ''),
        }));
      return this.formatContext(items);
    } catch {
      return { conversationContext: '', initialFeed: [] };
    }
  }

  private refreshVoiceContextSummary(): Promise<void> {
    if (this.disposed) return Promise.resolve();
    if (this.contextRefreshPromise) return this.contextRefreshPromise;
    const task = (async () => {
      const timeout = new Promise<null>((resolve) => window.setTimeout(() => resolve(null), 2500));
      const remote = await Promise.race([this.fetchRemoteVoiceContext(), timeout]).catch(() => null);
      if (!remote || this.disposed) return;
      // Só adota o histórico remoto quando ainda não há fala local mais nova.
      if (this.recentTurns.length === 0 && remote.turns.length > 0) {
        this.recentTurns = remote.turns.slice(-10);
      }
      const ctx = this.recentTurns.length > 0 ? this.contextFromRecent() : this.formatContext(remote.items);
      this.saveContextCache(ctx.initialFeed, ctx.conversationContext);
    })();
    let wrapped!: Promise<void>;
    wrapped = task.finally(() => {
      if (this.contextRefreshPromise === wrapped) this.contextRefreshPromise = null;
    });
    this.contextRefreshPromise = wrapped;
    return wrapped;
  }

  private async fetchRemoteVoiceContext(): Promise<{
    items: Array<{ id: string; role: 'user' | 'assistant'; text: string }>;
    turns: Array<{ role: 'user' | 'assistant'; text: string }>;
  } | null> {
    const sid = await this.ensureSession();
    const res = await this.deps.client.getSession(sid, 24);
    const filtered = (res.messages || [])
      .filter((m) => (m.role === 'user' || m.role === 'assistant') && typeof m.content === 'string')
      .filter((m) => {
        const c = m.content.trim();
        return c.length > 0 && !c.startsWith('<system-reminder>') && !c.startsWith('[clock]');
      })
      .slice(-10);
    if (filtered.length === 0) return null;
    const items = filtered
      .map((m) => ({
        id: `msg-${m.id}`,
        role: (m.role === 'user' ? 'user' : 'assistant') as 'user' | 'assistant',
        text: m.content,
      }))
      .map((t) => ({ ...t, text: this.cleanContextLine(t.text).slice(0, 280) }))
      .filter((t) => t.text.length > 0);
    if (items.length === 0) return null;
    return {
      items,
      turns: items.map((t) => ({ role: t.role, text: t.text })),
    };
  }

  private async handleLiveStartRequested(): Promise<void> {
    if (!this.shouldUseGeminiLive()) {
      nativeVoiceStart({ forceFallback: true });
      return;
    }
    nativeVoiceSetState('thinking', { status: 'Obtendo sessão Live...' });
    const voice = getPref(PREF_KEYS.voiceGeminiVoice) || 'Aoede';
    // Contexto local/cache primeiro: a rede não pode atrasar o início do Live.
    const ctx = this.loadLocalVoiceContext();
    const t0 = typeof performance !== 'undefined' ? performance.now() : Date.now();
    try {
      const live = await this.deps.client.createVoiceLiveToken(voice);
      const elapsed = (typeof performance !== 'undefined' ? performance.now() : Date.now()) - t0;
      recordVoiceDiagnostic({ liveTokenMs: Math.max(0, Math.round(elapsed)) });
      if (this.disposed) return;
      nativeVoiceStartLive({
        wsUrl: live.wsUrl,
        model: live.model,
        voiceName: live.voiceName,
        conversationContext: [ctx.conversationContext, this.pendingContext()].filter(Boolean).join('\n'),
        initialFeed: ctx.initialFeed,
      });
      // Atualiza o cache em background sem segurar a conexão.
      void this.refreshVoiceContextSummary();
    } catch {
      if (this.disposed) return;
      // Falha pontual: o app decide entre voltar à espera (fone) e o microfone comum.
      this.deps.pushToast('Gemini Live indisponível agora.', 'warning');
      nativeVoiceLiveUnavailable();
    }
  }

  /** What the running tasks wait for, so a new Live session can take the answer. */
  private pendingContext(): string {
    const lines: string[] = [];
    for (const task of this.activeLiveStreams.values()) {
      const question = task.pendingQuestion?.current();
      const snap = task.narration.snapshot();
      if (question) {
        lines.push(`Há uma pergunta pendente do Zerith: ${question.question} A próxima fala deve ser a resposta; use responder_pergunta.`);
      } else if (snap.pendingApproval) {
        lines.push(`Há uma aprovação pendente: ${snap.lastText} Use responder_aprovacao com a decisão.`);
      } else {
        lines.push('Há uma tarefa em andamento no Zerith.');
      }
    }
    return lines.join('\n');
  }

  private startVoiceTurn(sessionId: string, input: StartTurnInput) {
    return startTurnOnce(
      (id, body) => this.deps.client.startTurn(id, body),
      sessionId,
      input,
      () => {
        this.clearVoiceSessionId();
        return this.ensureSession();
      },
    );
  }

  private async handleLiveToolCall(callId: string, pedido: string): Promise<void> {
    const cleanPedido = pedido.trim();
    if (!cleanPedido) {
      nativeVoiceLiveToolResult(callId, 'Erro: pedido vazio.');
      return;
    }

    // Client-side duplicate filtering (recommended by Gemini docs): a
    // repeated callId or an identical request fired again within 8s must not
    // execute a state-changing action (e.g. releasing the same ONT) twice.
    const nowTs = Date.now();
    for (const [id, at] of this.seenLiveCallIds) {
      if (nowTs - at > 600_000) this.seenLiveCallIds.delete(id);
    }
    if (this.seenLiveCallIds.has(callId)) return;
    this.seenLiveCallIds.set(callId, nowTs);
    const normalized = cleanPedido
      .toLowerCase()
      .normalize('NFD')
      .replace(/[\u0300-\u036f]/g, '')
      .replace(/\s+/g, ' ')
      .trim();
    for (const [key, entry] of this.recentLiveRequests) {
      if (!entry.running && nowTs - entry.at > 60_000) this.recentLiveRequests.delete(key);
    }
    const duplicate = this.recentLiveRequests.get(normalized);
    if (duplicate?.running && this.droppedLiveCalls.has(duplicate.callId)) {
      // Asked again after speaking over it: same task, answered to the new call.
      const before = this.replyTo.get(duplicate.callId);
      if (before) nativeVoiceLiveToolResult(before, 'Continua em andamento.', undefined, true);
      this.replyTo.set(duplicate.callId, callId);
      return;
    }
    if (duplicate && (duplicate.running || nowTs - duplicate.at < 8000)) {
      nativeVoiceLiveToolResult(callId, 'Este mesmo pedido já está em andamento no Zerith; não vou repetir a ação.');
      return;
    }
    this.recentLiveRequests.set(normalized, { at: nowTs, callId, running: true });
    const answer = (text: string, outcome: 'ok' | 'error') => {
      // A failed request may be repeated at once.
      if (outcome === 'error') this.recentLiveRequests.delete(normalized);
      else this.recentLiveRequests.set(normalized, { at: Date.now(), callId, running: false });
      this.answerLiveCall(callId, text);
    };

    // Wait for the previous Live turn on the Voz session (if any) before
    // starting this one, so parallel `executar_no_zerith` calls never collide
    // with `409 turn_in_progress` on the backend.
    const previous = this.liveTurnGate;
    let releaseGate!: () => void;
    this.liveTurnGate = new Promise<void>((resolve) => {
      releaseGate = resolve;
    });
    let gateReleased = false;
    const release = () => {
      if (gateReleased) return;
      gateReleased = true;
      releaseGate();
    };
    this.queuedLiveCalls.add(callId);
    let queueNoticeTimer: number | null = null;
    if (this.activeLiveStreams.size > 0 || this.queuedLiveCalls.size > 1) {
      queueNoticeTimer = window.setTimeout(() => {
        if (this.disposed || !this.queuedLiveCalls.has(callId)) return;
        const text = 'Anotei. Começo assim que terminar a tarefa atual.';
        nativeVoiceSetState('acting', { status: 'Na fila de execução...', caption: text });
        nativeVoiceLiveCue(formatFixedStatusCue({ id: `queue:${callId}`, text }));
      }, 650);
    }
    await previous;
    if (queueNoticeTimer !== null) window.clearTimeout(queueNoticeTimer);
    if (this.disposed || !this.queuedLiveCalls.has(callId)) {
      this.recentLiveRequests.delete(normalized);
      release();
      return;
    }
    this.queuedLiveCalls.delete(callId);

    const turnStartedAt = Date.now();
    this.rememberTurn('user', cleanPedido);
    nativeVoiceSetState('acting', { status: 'Acionando o Zerith...' });

    let sessionId: string;
    try {
      sessionId = await this.ensureSession();
    } catch (err) {
      release();
      const msg = friendlyError(err);
      answer(`Não foi possível acessar a sessão do Zerith: ${msg}`, 'error');
      return;
    }
    if (this.disposed) {
      release();
      return;
    }

    let started: { turnId: string };
    try {
      started = await this.startVoiceTurn(sessionId, this.turnInput(cleanPedido));
    } catch (err) {
      release();
      answer(`Erro ao iniciar tarefa no Zerith: ${startFailure(err)}`, 'error');
      return;
    }

    const turnId = started.turnId;
    const narration = new VoiceNarrator(() => Date.now(), () => this.mode);
    narration.beginTurn(turnId, turnStartedAt);
    const entry: VoiceTask = {
      turnId,
      live: true,
      unsubscribe: () => undefined,
      release,
      startedAt: turnStartedAt,
      narration,
      firstProgressRecorded: false,
      pendingQuestion: null,
    };
    this.activeLiveStreams.set(callId, entry);
    if (this.liveToolClearTimer !== null) {
      window.clearTimeout(this.liveToolClearTimer);
      this.liveToolClearTimer = null;
    }
    if (this.activeLiveStreams.size <= 1) {
      this.liveToolActivities = [];
      nativeVoiceSetToolActivity([]);
    }
    let partialText = '';
    let settled = false;

    const finish = (resultText: string, outcome: 'ok' | 'error' = 'ok') => {
      if (settled) return;
      settled = true;
      narration.finish();
      recordVoiceDiagnostic({
        finalResultMs: Math.max(0, Date.now() - turnStartedAt),
      });
      if (this.pendingApprovalTurnId === turnId) {
        this.pendingApprovalTurnId = null;
      }
      this.cleanupLiveStream(callId);
      if (this.activeLiveStreams.size === 0) {
        nativeVoiceSetApproval(null);
      }
      if (this.liveToolActivities.length > 0 && this.activeLiveStreams.size === 0) {
        this.liveToolActivities = this.liveToolActivities.map((t) =>
          t.status === 'running' ? { ...t, status: outcome } : t,
        );
        nativeVoiceSetToolActivity(this.liveToolActivities);
        this.liveToolClearTimer = window.setTimeout(() => {
          if (this.activeLiveStreams.size === 0) {
            this.liveToolActivities = [];
            nativeVoiceSetToolActivity([]);
          }
          this.liveToolClearTimer = null;
        }, 5000);
      }
      const compact = resultText
        .replace(/```[\s\S]*?```/g, ' [bloco de código omitido] ')
        .replace(/^\|[\s|:-]+\|$/gm, '')
        .replace(/[*`#]+/g, '')
        .replace(/\n{2,}/g, '\n')
        .replace(/[ \t]{2,}/g, ' ')
        .trim();
      const clipped = compact.slice(0, 1200) || 'Tarefa concluída sem texto de retorno.';
      answer(clipped, outcome);
    };

    entry.unsubscribe = followTurn((h) => this.deps.client.subscribeTurn(turnId, h), {
      onEvent: (ev) => {
        if (this.disposed || !this.activeLiveStreams.has(callId)) return;
        switch (ev.type) {
          case 'delta': {
            const chunk = typeof ev.data?.text === 'string' ? ev.data.text : '';
            if (chunk) partialText += chunk;
            break;
          }
          case 'tool_call': {
            entry.pendingQuestion = null;
            const toolId = String(ev.data?.id || `${ev.data?.name || 'tool'}-${Date.now()}`);
            const toolName = String(ev.data?.name || ev.data?.tool || 'ferramenta');
            const rawArgs = ev.data?.args ?? '';
            const insight = describeToolCall(toolName, rawArgs);
            const existing = this.liveToolActivities.findIndex((t) => t.id === toolId);
            const item: NativeVoiceToolActivity = {
              id: toolId,
              name: insight?.toolLabel || toolName,
              summary: insight?.target || '',
              status: 'running',
            };
            if (existing >= 0) this.liveToolActivities[existing] = item;
            else this.liveToolActivities = [...this.liveToolActivities, item].slice(-4);
            nativeVoiceSetToolActivity(this.liveToolActivities);
            if (insight) {
              nativeVoiceSetState('acting', { status: insight.visualStatus });
            }
            const milestone = narration.onToolCall(toolId, toolName, rawArgs);
            if (milestone) this.emitNarration(entry, milestone);
            break;
          }
          case 'tool_progress': {
            const toolId = String(ev.data?.toolCallId || '');
            const toolName = String(ev.data?.tool || 'ferramenta');
            const chunk = typeof ev.data?.chunk === 'string' ? ev.data.chunk : '';
            const milestone = narration.onToolProgress(toolId, toolName, chunk);
            if (milestone) this.emitNarration(entry, milestone);
            break;
          }
          case 'tool_result': {
            const toolId = String(ev.data?.id || '');
            const toolName = String(ev.data?.name || 'ferramenta');
            const ok = ev.data?.ok !== false;
            const preview = typeof ev.data?.preview === 'string' ? ev.data.preview : '';
            this.liveToolActivities = this.liveToolActivities.map((t) =>
              t.id === toolId || (!toolId && t.status === 'running') ? { ...t, status: ok ? 'ok' : 'error' } : t,
            );
            nativeVoiceSetToolActivity(this.liveToolActivities);
            const milestone = narration.onToolResult(toolId, toolName, ok, preview);
            if (milestone) this.emitNarration(entry, milestone);
            break;
          }
          case 'tasks': {
            const items = Array.isArray(ev.data?.items) ? ev.data.items : [];
            const current = items.find(
              (t: { status?: string }) => String(t?.status || '').toLowerCase() === 'in_progress',
            );
            if (current && typeof current.subject === 'string') {
              const milestone = narration.onTaskSubject(current.subject);
              if (milestone) this.emitNarration(entry, milestone);
            }
            break;
          }
          case 'notice': {
            const noticeText = typeof ev.data?.text === 'string' ? ev.data.text : '';
            const milestone = narration.onNotice(noticeText);
            if (milestone) this.emitNarration(entry, milestone);
            break;
          }
          case 'steered': {
            const milestone = narration.onSteered();
            if (milestone) this.emitNarration(entry, milestone);
            break;
          }
          case 'question':
            this.askQuestion(entry, ev);
            break;
          case 'approval':
            this.askApproval(entry, ev);
            break;
          case 'done': {
            const finalRaw =
              (typeof ev.data?.text === 'string' && ev.data.text.trim()) || partialText.trim();
            if (finalRaw) this.rememberTurn('assistant', cleanForSpeech(finalRaw));
            if (currentLifecycle() !== 'active') {
              nativeNotifyLocal('Zerith concluiu', cleanForSpeech(finalRaw) || 'Tarefa finalizada no PC.');
            }
            finish(finalRaw, 'ok');
            break;
          }
          case 'failed': {
            const msg = String(ev.data?.message || ev.data?.error || 'Falha ao executar no Zerith.');
            finish(`Falha no Zerith: ${msg}`, 'error');
            break;
          }
          case 'cancelled': {
            finish('A tarefa foi cancelada pelo usuário.', 'error');
            break;
          }
        }
      },
      onLost: () => nativeVoiceSpeak(LOST),
      onGaveUp: () => finish(GAVE_UP, 'error'),
    });
  }

  private turnInput(text: string): StartTurnInput {
    const model = getPref(PREF_KEYS.voiceModel);
    return { text, mode: getVoiceTurnMode(), ...(model ? { model } : {}) };
  }

  /** Answers a Live call, or the newer one that took its place. */
  private answerLiveCall(callId: string, text: string, silent = false): void {
    const heir = this.replyTo.get(callId);
    this.replyTo.delete(callId);
    this.droppedLiveCalls.delete(callId);
    if (heir) nativeVoiceLiveToolResult(callId, text, undefined, true);
    nativeVoiceLiveToolResult(heir ?? callId, text, undefined, silent);
  }

  private askQuestion(task: VoiceTask, ev: TurnEvent): void {
    const questions = readQuestions(ev.data);
    if (!questions) return;
    task.pendingQuestion = questions;
    this.sayQuestion(task);
  }

  private sayQuestion(task: VoiceTask): void {
    const q = task.pendingQuestion?.current();
    const milestone = q && task.narration.onQuestion(q.question, q.options);
    if (!milestone) return;
    this.emitNarration(task, milestone);
    if (currentLifecycle() !== 'active') nativeNotifyLocal('Zerith precisa de uma resposta', milestone.text);
  }

  /** Records a spoken answer; what to say back, or null when the next question was asked. */
  private async answerQuestion(task: VoiceTask, text: string): Promise<string | null> {
    const pending = task.pendingQuestion;
    if (!pending) return 'Não há pergunta pendente do Zerith no momento.';
    const all = pending.answer(text);
    if (!all) {
      this.sayQuestion(task);
      return null;
    }
    task.pendingQuestion = null;
    try {
      const res = await this.deps.client.answerQuestion(task.turnId, pending.questionId, all);
      return res?.ok === false ? 'A pergunta já foi respondida ou expirou.' : 'Certo.';
    } catch (err) {
      return `Não foi possível enviar a resposta: ${friendlyError(err)}`;
    }
  }

  private askApproval(task: VoiceTask, ev: TurnEvent): void {
    const data = (ev.data || {}) as ApprovalEventData;
    if (typeof data.id !== 'number') return;
    const title = data.tool ? `Aprovar ${data.tool}?` : 'Aprovação necessária';
    const detail = data.summary || 'Confirme para continuar esta ação.';
    const how = approvalByVoice(data.tool || '', detail);
    const speech = approvalSpeech(data.tool || '', detail, how);
    task.narration.onApproval(data.tool || '', detail);
    if (task.live) this.pendingApprovalTurnId = task.turnId;
    else this.enqueueSentence(speech);
    nativeVoiceSetApproval({
      turnId: task.turnId,
      approvalId: data.id,
      title,
      detail,
      allowVoiceConfirm: how !== 'touch',
      critical: how === 'critical',
      speech,
    });
    if (currentLifecycle() !== 'active') nativeNotifyLocal('Aprovação necessária · Zerith', `${title}: ${detail}`);
  }

  private emitNarration(entry: VoiceTask, milestone: VoiceMilestone): void {
    if (this.disposed) return;
    const snap = entry.narration.snapshot();
    if (!entry.firstProgressRecorded) {
      entry.firstProgressRecorded = true;
      recordVoiceDiagnostic({
        firstProgressMs: Math.max(0, Date.now() - entry.startedAt),
      });
    }
    if (!snap.pendingApproval) {
      nativeVoiceSetState('acting', { status: milestone.visualStatus, caption: milestone.text });
    }
    if (milestone.speak && !snap.pendingApproval) {
      if (entry.live) nativeVoiceLiveCue(formatFixedStatusCue(milestone));
      else nativeVoiceSpeak(milestone.text);
      bumpVoiceDiagnostic('narrationSent');
    }
  }

  private tickNarration(): void {
    if (this.disposed) return;
    const now = Date.now();
    for (const entry of [...this.activeLiveStreams.values(), ...(this.task ? [this.task] : [])]) {
      const milestone = entry.narration.flushDue(now);
      if (milestone) this.emitNarration(entry, milestone);
    }
  }

  private cleanupLiveStream(callId: string): void {
    const entry = this.activeLiveStreams.get(callId);
    if (!entry) return;
    entry.narration.finish();
    entry.unsubscribe();
    this.activeLiveStreams.delete(callId);
    entry.release();
  }

  private cleanupAllLiveStreams(): void {
    for (const callId of Array.from(this.activeLiveStreams.keys())) {
      this.cleanupLiveStream(callId);
    }
  }

  private async syncInventoryContextualTerms(): Promise<void> {
    try {
      const inv = await this.deps.client.getInventory();
      if (this.disposed) return;
      const seen = new Set<string>();
      const terms: string[] = [];
      const push = (raw?: string | null) => {
        if (!raw) return;
        const clean = raw.trim();
        if (clean.length < 2 || clean.length > 32) return;
        const key = clean.toLowerCase();
        if (seen.has(key)) return;
        seen.add(key);
        terms.push(clean);
      };
      // Every client name first: a long inventory would otherwise use up the
      // limit on the first clients' devices.
      for (const group of inv.clients ?? []) push(group.client);
      for (const group of inv.clients ?? []) {
        for (const dev of group.devices ?? []) {
          push(dev.name);
          push(dev.site);
          push(dev.vendor);
          push(dev.role);
          if (terms.length >= 60) break;
        }
        if (terms.length >= 60) break;
      }
      if (terms.length > 0 && !this.disposed) {
        nativeVoiceSetConfig({ contextualTerms: terms.slice(0, 60) });
      }
    } catch {
      // Inventário opcional: segue apenas com os termos base.
    }
  }

  dispose(): void {
    this.disposed = true;
    this.ttsEpoch += 1;
    if (this.narrationTick !== null) {
      window.clearInterval(this.narrationTick);
      this.narrationTick = null;
    }
    nativeVoiceStopLive();
    this.unsubscribeNative?.();
    this.unsubscribeNative = null;
    this.unsubscribeLifecycle?.();
    this.unsubscribeLifecycle = null;
    this.queuedLiveCalls.clear();
    this.cleanupAllLiveStreams();
    this.cleanupStream();
  }

  private saveVoiceSessionId(id: string): void {
    this.voiceSessionId = id;
    setPref(PREF_KEYS.voiceSessionId, id);
  }

  private clearVoiceSessionId(): void {
    this.voiceSessionId = null;
    this.voiceSessionTagged = false;
    setPref(PREF_KEYS.voiceSessionId, '');
  }

  private async ensureSession(): Promise<string> {
    // Só confia no id guardado depois de confirmar no backend que ele é a
    // sessão `profile: "voice"`. Sessões antigas ("Voz" legadas, sem tag)
    // seriam tratadas como chat comum — perdendo fast-path de URL, instruções
    // curtas de voz e o perfil enxuto — se fossem reaproveitadas pelo título.
    if (this.voiceSessionId && this.voiceSessionTagged) return this.voiceSessionId;
    if (this.ensureSessionPromise) return this.ensureSessionPromise;

    const promise = (async () => {
      // O backend é idempotente em `ensure_tagged_session`: devolve a sessão
      // "Voz" já marcada ou adota/marca a legada mais recente sem duplicar.
      try {
        const { session } = await this.deps.client.createSession({ title: 'Voz', profile: 'voice' });
        this.saveVoiceSessionId(session.id);
        this.voiceSessionTagged = true;
        return session.id;
      } catch {
        // Falha momentânea de rede/servidor: se já existe um id salvo, segue
        // com ele (a sessão legada "Voz" também é reconhecida pelo backend) e
        // tenta marcar de novo no próximo comando.
        if (this.voiceSessionId) {
          return this.voiceSessionId;
        }
        // PC antigo que ainda não aceita `profile`: mantém o fallback.
        const { session } = await this.deps.client.createSession({ title: 'Voz' });
        this.saveVoiceSessionId(session.id);
        this.voiceSessionTagged = true;
        return session.id;
      }
    })();

    this.ensureSessionPromise = promise;
    try {
      return await promise;
    } finally {
      if (this.ensureSessionPromise === promise) {
        this.ensureSessionPromise = null;
      }
    }
  }

  private async openVoiceSession(): Promise<void> {
    try {
      const id = await this.ensureSession();
      this.deps.openChat(id);
    } catch (err) {
      this.deps.pushToast(friendlyError(err), 'error');
    }
  }

  private cleanupStream(): void {
    this.task?.narration.finish();
    this.task?.unsubscribe();
    this.task = null;
  }

  private async cancelActive(): Promise<void> {
    const turnId = this.task?.turnId;
    const liveEntries = Array.from(this.activeLiveStreams.entries()).map(([callId, entry]) => ({
      callId,
      turnId: entry.turnId,
    }));
    const liveTurnIds = liveEntries.map((e) => e.turnId);
    const queued = Array.from(this.queuedLiveCalls);
    this.ttsEpoch += 1;
    this.ttsChain = Promise.resolve();
    this.queuedLiveCalls.clear();
    this.pendingApprovalTurnId = null;
    this.recentLiveRequests.clear();
    this.cleanupAllLiveStreams();
    this.cleanupStream();
    this.lastSpokenNorm = '';
    nativeVoiceCancelSpeech();
    nativeVoiceSetApproval(null);
    // Answer the Live function calls we just aborted (silent fallback: if the
    // user interrupted the orb the Live socket may already be closed and we
    // must not start talking after an interrupt).
    for (const id of queued) {
      this.answerLiveCall(id, 'Tarefa cancelada pelo usuário.', true);
    }
    for (const e of liveEntries) {
      this.answerLiveCall(e.callId, 'Tarefa cancelada pelo usuário.', true);
    }
    if (turnId) {
      await this.deps.client.cancelTurn(turnId).catch(() => undefined);
    }
    // Interromper o orb durante uma tarefa do Gemini Live também cancela o
    // turno real no PC; senão ele continuaria rodando e travaria a sessão
    // "Voz" com `turn_in_progress` nos próximos comandos.
    await Promise.all(
      liveTurnIds.map((id) => this.deps.client.cancelTurn(id).catch(() => undefined)),
    );
  }

  /** "Para"/"cancela isso" falado no Gemini Live: cancela fila e tarefas. */
  private async cancelLiveTasksFromVoice(): Promise<void> {
    const entries = Array.from(this.activeLiveStreams.entries()).map(([callId, entry]) => ({
      callId,
      turnId: entry.turnId,
    }));
    const queued = Array.from(this.queuedLiveCalls);
    this.queuedLiveCalls.clear();
    this.pendingApprovalTurnId = null;
    this.recentLiveRequests.clear();
    this.cleanupAllLiveStreams();
    this.ttsEpoch += 1;
    this.ttsChain = Promise.resolve();
    this.lastSpokenNorm = '';
    nativeVoiceCancelSpeech();
    nativeVoiceSetApproval(null);
    for (const id of queued) {
      this.answerLiveCall(id, 'Tarefa cancelada pelo usuário.', true);
    }
    for (const e of entries) {
      this.answerLiveCall(e.callId, 'Tarefa cancelada pelo usuário.', true);
    }
    await Promise.all(entries.map((e) => this.deps.client.cancelTurn(e.turnId).catch(() => undefined)));
  }

  /** "Como está?"/"o que está fazendo?" falado no Gemini Live. */
  private handleLiveTaskStatus(callId: string): void {
    const active = Array.from(this.activeLiveStreams.values());
    const queued = this.queuedLiveCalls.size;
    let status = 'Nenhuma tarefa em execução no Zerith neste momento.';
    if (active.length > 0 || queued > 0) {
      const parts = active.slice(0, 2).map((entry) => this.statusLine(entry));
      if (queued > 0) parts.push(`${queued} pedido(s) na fila.`);
      status = parts.join(' ');
    }
    nativeVoiceLiveToolResult(callId, status, 'consultar_status_tarefa');
  }

  /** What the task is doing now, in one sentence. */
  private statusLine(task: VoiceTask): string {
    const snap = task.narration.snapshot(Date.now());
    if (snap.pendingApproval) return 'Estou esperando a sua aprovação.';
    if (task.pendingQuestion) return `Estou esperando a sua resposta. ${task.pendingQuestion.current()?.question ?? ''}`.trim();
    const secs = Math.floor(snap.elapsedMs / 1000);
    const time = secs < 60 ? `${secs} segundos` : `${Math.floor(secs / 60)} min`;
    const action = sanitizeSpeechText(snap.actionLabel, 90) || 'executando a tarefa no PC';
    return `Estou ${action}, há ${time}.${snap.waiting ? ' O equipamento ainda não respondeu.' : ''}`;
  }

  private async handleLiveAnswerQuestion(callId: string, rawAnswer: string): Promise<void> {
    const clean = String(rawAnswer || '').trim().slice(0, 400);
    const task = Array.from(this.activeLiveStreams.values()).find((t) => t.pendingQuestion);
    const said = !clean
      ? 'A resposta chegou vazia; peça para o usuário repetir.'
      : task
        ? await this.answerQuestion(task, clean)
        : 'Não há pergunta pendente do Zerith no momento.';
    nativeVoiceLiveToolResult(callId, said ?? 'Resposta anotada; a próxima pergunta já foi enviada.', 'responder_pergunta', said === null);
  }

  /** "Na verdade é a porta 2" / "usa o perfil X": corrige a tarefa sem cancelar. */
  private async handleLiveSteerTask(callId: string, instrucao: string): Promise<void> {
    const clean = instrucao.trim();
    if (!clean) {
      nativeVoiceLiveToolResult(callId, 'Erro: instrução vazia.', 'redirecionar_tarefa');
      return;
    }
    const active = Array.from(this.activeLiveStreams.values());
    if (active.length === 0) {
      const msg =
        this.queuedLiveCalls.size > 0
          ? 'A tarefa ainda está na fila; aguarde ela começar para redirecionar.'
          : 'Nenhuma tarefa em execução para redirecionar. Use executar_no_zerith para iniciar uma nova.';
      nativeVoiceLiveToolResult(callId, msg, 'redirecionar_tarefa');
      return;
    }
    try {
      await this.deps.client.steer(active[0].turnId, clean);
      const milestone = active[0].narration.onSteered();
      if (milestone) this.emitNarration(active[0], milestone);
      nativeVoiceLiveToolResult(
        callId,
        'Instrução enviada ao Zerith no PC; ele vai incorporar na tarefa em andamento.',
        'redirecionar_tarefa',
      );
    } catch (err) {
      nativeVoiceLiveToolResult(
        callId,
        `Não foi possível redirecionar: ${friendlyError(err)}`,
        'redirecionar_tarefa',
      );
    }
  }

  private enqueueSentence(sentence: string): void {
    const cleaned = cleanForSpeech(sentence);
    if (!cleaned) return;
    const norm = cleaned
      .toLowerCase()
      .normalize('NFD')
      .replace(/[\u0300-\u036f]/g, '')
      .replace(/[^a-z0-9]/g, '');
    if (norm && norm === this.lastSpokenNorm) {
      return;
    }
    if (norm) {
      this.lastSpokenNorm = norm;
    }
    const model = this.ttsModel;
    if (model === 'local:ios-speech') {
      nativeVoiceSpeak(cleaned);
      return;
    }
    const epoch = this.ttsEpoch;
    this.ttsChain = this.ttsChain.then(async () => {
      if (this.disposed || this.ttsEpoch !== epoch) return;
      try {
        const res = await this.deps.client.voiceTts({ text: cleaned, model });
        if (this.disposed || this.ttsEpoch !== epoch) return;
        if (res.audioBase64) {
          nativeVoicePlayAudio(res.audioBase64, cleaned);
        } else {
          nativeVoiceSpeak(cleaned);
        }
      } catch (err) {
        // Fallback automático para a voz nativa do iPhone se OpenRouter estiver em 429/offline.
        if (!this.disposed && this.ttsEpoch === epoch) {
          if (!this.notifiedTtsFallback) {
            this.notifiedTtsFallback = true;
            const msg = err instanceof Error ? err.message : String(err ?? '');
            this.deps.pushToast(
              RATE_LIMIT_RE.test(msg)
                ? 'Limite de requisições no modelo de voz — usando voz do iPhone'
                : 'Voz na nuvem indisponível — usando voz do iPhone',
              'warning',
            );
          }
          nativeVoiceSpeak(cleaned);
        }
      }
    });
  }

  private async handleUserAudio(audioBase64: string, format: string, fallbackText: string): Promise<void> {
    const model = this.sttModel;
    if (model === 'local:ios-speech' || !audioBase64) {
      if (fallbackText.trim()) await this.handleUserSpeech(fallbackText.trim());
      return;
    }
    nativeVoiceSetState('thinking', { status: 'Transcrevendo áudio...' });
    try {
      const res = await this.deps.client.voiceStt({ audioBase64, format, model, language: 'pt' });
      const text = (res.text || fallbackText || '').trim();
      if (text) {
        await this.handleUserSpeech(text);
      } else {
        nativeVoiceSetState('idle', { status: 'Não ouvi nada — toque para falar' });
      }
    } catch {
      if (fallbackText.trim()) {
        await this.handleUserSpeech(fallbackText.trim());
      } else {
        nativeVoiceSetState('error', { status: 'Falha ao transcrever', error: 'Tente novamente ou use o STT nativo do iPhone.' });
      }
    }
  }

  private async handleApproval(
    turnId: string,
    approvalId: number,
    decision: 'approve' | 'approve_session' | 'deny',
  ): Promise<void> {
    this.pendingApprovalTurnId = null;
    nativeVoiceSetApproval(null);
    for (const entry of [...this.activeLiveStreams.values(), ...(this.task ? [this.task] : [])]) {
      if (entry.turnId === turnId) entry.narration.clearApproval();
    }
    const mapped =
      decision === 'approve_session' ? 'allow_session' : decision === 'approve' ? 'allow' : 'deny';
    try {
      await this.deps.client.answerApproval(turnId, approvalId, mapped);
      nativeVoiceSetState('acting', {
        status:
          decision === 'deny'
            ? 'Ação cancelada'
            : decision === 'approve_session'
              ? 'Aprovado para a sessão — executando...'
              : 'Executando ação aprovada...',
      });
    } catch (err) {
      nativeVoiceSetState('error', { status: 'Erro ao responder', error: friendlyError(err) });
    }
  }

  private async handleUserSpeech(text: string): Promise<void> {
    // Spoken while the previous request is still on its way to the PC.
    if (this.starting) await this.starting;
    if (this.disposed) return;
    // A Live task goes on after Live itself drops to the plain microphone.
    const running = this.task ?? Array.from(this.activeLiveStreams.values())[0];
    if (running && (await this.speakToRunningTask(running, text))) return;
    if (spokenIntent(text) !== 'other') {
      this.say(spokenIntent(text) === 'cancel' ? 'Não há nada em execução.' : 'Nenhuma tarefa em execução.');
      return;
    }
    const run = this.startTask(text);
    this.starting = run;
    try {
      await run;
    } finally {
      if (this.starting === run) this.starting = null;
    }
  }

  private say(text: string): void {
    this.lastSpokenNorm = '';
    this.enqueueSentence(text);
  }

  /** Nobody is looking at the screen: a failure is said, not only shown. */
  private sayFailure(status: string, message: string): void {
    nativeVoiceSetState('error', { status, error: message });
    nativeVoiceSpeak(sanitizeSpeechText(message, 200) || status);
  }

  /**
   * A sentence spoken while a task runs works as in the PC's chat: it goes to
   * the running task. False when the task ended meanwhile.
   */
  private async speakToRunningTask(task: VoiceTask, text: string): Promise<boolean> {
    const intent = spokenIntent(text);
    if (intent === 'cancel') {
      await this.cancelActive();
      this.say('Cancelado.');
      return true;
    }
    if (intent === 'status') {
      this.say(this.statusLine(task));
      return true;
    }
    if (task.pendingQuestion) {
      const said = await this.answerQuestion(task, text);
      if (said) this.say(said);
      return true;
    }
    try {
      const res = await this.deps.client.steer(task.turnId, text);
      if (!res.ok) return false;
      this.rememberTurn('user', text);
      this.say('Certo.');
    } catch (err) {
      this.sayFailure('Não enviado', friendlyError(err));
    }
    return true;
  }

  private async startTask(text: string): Promise<void> {
    this.cleanupStream();
    this.ttsEpoch += 1;
    this.ttsChain = Promise.resolve();
    this.lastSpokenNorm = '';
    nativeVoiceCancelSpeech();
    nativeVoiceSetConfig({ useCloudStt: this.sttModel !== 'local:ios-speech' });
    this.notifiedTtsFallback = false;
    const historySnapshot = [...this.recentTurns];
    this.rememberTurn('user', text);
    nativeVoiceSetState('thinking', { status: 'Entendendo...' });

    // Ready by the time the quick step below answers.
    const session = this.ensureSession();
    session.catch(() => undefined);

    // Small talk is answered here, without waking the agent on the PC.
    let summarizer = false;
    if (this.conciergeAvailable !== false) {
      try {
        const routed = await this.deps.client.voiceConcierge({ mode: 'route', text, history: historySnapshot });
        if (this.disposed) return;
        this.conciergeAvailable = true;
        summarizer = true;
        const reply = (routed.reply || '').trim();
        if (routed.action === 'chat' && reply) {
          this.rememberTurn('assistant', reply);
          this.enqueueSentence(reply);
          return;
        }
      } catch {
        // PC antigo sem /v1/voice/concierge ou provedor offline -> segue o fluxo padrão.
      }
    }

    nativeVoiceSetState('thinking', { status: 'Acionando o Zerith...' });
    let turnId: string;
    try {
      const sessionId = await session;
      turnId = (await this.startVoiceTurn(sessionId, this.turnInput(text))).turnId;
    } catch (err) {
      this.sayFailure('Não enviado', startFailure(err));
      return;
    }
    if (this.disposed) return;
    // Local voice: heard at once, and all that is said until there is a result.
    nativeVoiceSpeak('Certo.');

    const narration = new VoiceNarrator(() => Date.now(), () => this.mode);
    narration.beginTurn(turnId);
    const task: VoiceTask = {
      turnId,
      live: false,
      unsubscribe: () => undefined,
      release: () => undefined,
      startedAt: Date.now(),
      narration,
      firstProgressRecorded: false,
      pendingQuestion: null,
    };
    this.task = task;
    let partial = '';
    const close = () => {
      nativeVoiceSetApproval(null);
      if (this.task === task) this.cleanupStream();
    };

    task.unsubscribe = followTurn((h) => this.deps.client.subscribeTurn(turnId, h), {
      onEvent: (ev) => {
        if (this.disposed || this.task !== task) return;
        const milestone = (m: VoiceMilestone | null) => {
          if (m) this.emitNarration(task, m);
        };
        const toolId = String(ev.data?.id || ev.data?.toolCallId || '');
        const tool = String(ev.data?.name || ev.data?.tool || 'ferramenta');
        switch (ev.type) {
          case 'delta':
            if (typeof ev.data?.text === 'string') partial += ev.data.text;
            break;
          case 'tool_call': {
            task.pendingQuestion = null;
            const insight = describeToolCall(tool, ev.data?.args ?? '');
            nativeVoiceSetState('acting', { status: insight?.visualStatus || `Usando ${tool}...` });
            milestone(narration.onToolCall(toolId, tool, ev.data?.args ?? ''));
            break;
          }
          case 'tool_progress':
            milestone(narration.onToolProgress(toolId, tool, String(ev.data?.chunk ?? '')));
            break;
          case 'tool_result':
            milestone(narration.onToolResult(toolId, tool, ev.data?.ok !== false, ''));
            break;
          case 'question':
            this.askQuestion(task, ev);
            break;
          case 'approval':
            this.askApproval(task, ev);
            break;
          case 'done': {
            const final = (typeof ev.data?.text === 'string' && ev.data.text.trim()) || partial.trim();
            close();
            if (currentLifecycle() !== 'active') {
              nativeNotifyLocal('Zerith concluiu', cleanForSpeech(final) || 'Tarefa finalizada no PC.');
            }
            void this.sayResult(text, final, summarizer);
            break;
          }
          case 'failed':
            close();
            this.sayFailure('Erro', String(ev.data?.message || ev.data?.error || 'Falha ao responder.'));
            break;
          case 'cancelled':
            close();
            nativeVoiceSetState('idle', { status: 'Toque para falar' });
            break;
        }
      },
      onLost: () => nativeVoiceSpeak(LOST),
      onGaveUp: () => {
        close();
        this.sayFailure('Conexão perdida', GAVE_UP);
      },
    });
  }

  private async sayResult(request: string, final: string, summarizer: boolean): Promise<void> {
    let spoken = cleanForSpeech(final);
    const epoch = this.ttsEpoch;
    if (summarizer && (spoken.length > 220 || final.includes('```') || final.includes('| ---'))) {
      const short = await this.deps.client
        .voiceConcierge({ mode: 'summarize', text: request, agentReply: final })
        .catch(() => null);
      if (this.disposed || this.ttsEpoch !== epoch) return;
      spoken = (short?.reply || '').trim() || spoken;
    }
    if (!spoken) spoken = 'Pronto.';
    this.rememberTurn('assistant', spoken);
    const splitter = new SentenceSplitter(minCharsForTtsModel(this.ttsModel));
    const tail = [...splitter.push(spoken), splitter.flush()];
    for (const sentence of tail) if (sentence) this.enqueueSentence(sentence);
  }
}
