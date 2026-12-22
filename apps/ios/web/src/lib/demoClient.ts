import { demoInsights, demoRoutines, demoSkills } from './demoLibrary';
/**
 * DemoClient — mesma superfície do GatewayClient, 100% local.
 *
 * Motor de turnos próprio: cada turno tem um buffer de eventos com seq
 * crescente (igual ao gateway), então late subscribers recebem replay e o
 * streaming continua ao vivo. Approvals/questions bloqueiam o roteiro até a
 * resposta; cancelar encerra com `cancelled`; falhas viram `failed`.
 * Nenhuma chamada de rede é feita no modo demo.
 */

import { GatewayError } from './errors';
import {
  DEMO_CURRENT_DEVICE_ID,
  makeDemoDevices,
  makeDemoInventory,
  makeDemoMemory,
  makeDemoQuotas,
  makeDemoUsage,
} from './extensionData';
import {
  DEMO_AGENT_NAME,
  DEMO_BOOTSTRAP,
  DEMO_DEVICE_NAME,
  DEMO_GATEWAY_URL,
  DEMO_MODELS,
  DEMO_SESSION_IDS,
  createDemoDataset,
  createDemoMe,
  MODEL_HINTS,
} from './demoData';
import { runDemoScript, selectDemoScript, type DemoTurnContext, type DemoScriptKey, type ScriptRun } from './demoScripts';
import { deriveTitle, providerKey, providerLabel, sleep, truncate, uid } from './format';
import type {
  ApprovalDecision,
  ApprovalEventData,
  Bootstrap,
  CreateSessionInput,
  DevicesResponse,
  DeviceInfo,
  DoneEventData,
  InventoryResponse,
  ListSessionsOptions,
  MemoryResponse,
  MeResponse,
  MessageView,
  PairedDevice,
  PairResponse,
  QuestionEventData,
  QuotasResponse,
  RevokeDeviceResponse,
  RevokeOthersResponse,
  RouteInfo,
  SessionDetail,
  SessionInsights,
  RoutineInfo,
  SkillInfo,
  SkillDetailInfo,
  SessionSummary,
  StartTurnInput,
  StartTurnResponse,
  StreamStatus,
  SubagentEventData,
  TaskItem,
  TurnEvent,
  TurnState,
  TurnSubscriptionHandlers,
  UpdateSessionInput,
  UsageResponse,
  UsageInfo,
  VoiceConciergeRequest,
  VoiceConciergeResponse,
  VoiceLiveTokenResponse,
  VoiceModelsResponse,
  VoiceSttResponse,
  VoiceTtsResponse,
  ZerithClient,
} from './types';

export { MODEL_HINTS };

interface DemoEvent {
  seq: number;
  type: string;
  data: any;
}

interface DemoSubscriber {
  onEvent: (ev: TurnEvent) => void;
  onStatus?: (status: StreamStatus, detail?: string) => void;
  lastSeq: number;
  closed: boolean;
}

interface DemoPendingApproval {
  id: number;
  resolve: (decision: ApprovalDecision) => void;
}

interface DemoPendingQuestion {
  id: number;
  resolve: (answers: string[]) => void;
}

interface DemoTurn {
  id: string;
  sessionId: string;
  state: 'running' | 'done' | 'cancelled' | 'failed';
  startedAt: number;
  endedAt: number | null;
  events: DemoEvent[];
  report: DoneEventData | null;
  error: string | null;
  subscribers: Set<DemoSubscriber>;
  pendingApproval: DemoPendingApproval | null;
  pendingQuestion: DemoPendingQuestion | null;
  cancelRequested: boolean;
  run: ScriptRun;
  userText: string;
  userMessageId: number | null;
  assistantMessageId: number | null;
  partialText: string;
  reasoningText: string;
  finalText: string;
  lastUsage: UsageInfo | null;
  route: RouteInfo | null;
}

const DEFAULT_TITLE_RE = /^(nova conversa|untitled|nova sessão|new chat|new conversation)?$/i;

function isDefaultTitle(title: string | null | undefined): boolean {
  return !title || DEFAULT_TITLE_RE.test(title.trim());
}

function previewOf(content: string): string {
  const text = (content || '')
    .replace(/```[\s\S]*?```/g, ' ')
    .replace(/^\s{0,3}(?:[-*+]|\d+[.)])\s+/gm, '')
    .replace(/[#>*_`~|]/g, ' ')
    .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
    .replace(/\s+/g, ' ')
    .trim();
  if (!text) return '';
  return text.length > 160 ? `${text.slice(0, 159).trimEnd()}…` : text;
}

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T;
}

export class DemoClient implements ZerithClient {
  readonly mode = 'demo' as const;
  readonly baseUrl = DEMO_GATEWAY_URL;

  private sessions: SessionSummary[];
  private messages: Record<string, MessageView[]>;
  private turns = new Map<string, DemoTurn>();
  private activeBySession = new Map<string, string>();
  private nextMessageId = 5000;
  private nextTurnSeq = 0;
  private disposed = false;
  private devices: PairedDevice[];
  private readonly createdAt: number;

  constructor() {
    const now = Date.now();
    this.createdAt = now;
    this.devices = makeDemoDevices(now);
    const dataset = createDemoDataset(now);
    this.sessions = dataset.sessions;
    this.messages = dataset.messages;

    // O turno de triagem já está rodando quando o demo abre: a Home mostra o
    // indicador "Respondendo" e o chat dessa sessão pode ser acompanhado ao vivo.
    const triageId: string = DEMO_SESSION_IDS.triage;
    const triage = this.sessions.find((s) => s.id === triageId);
    if (triage) {
      const firstUser = this.messages[triageId]?.find((m) => m.role === 'user');
      const text = firstUser?.content || 'Faça a triagem dos alertas críticos da região Sul.';
      this.launchTurn(triage, { text, addUser: false, scriptKey: 'triagem' });
    }
  }

  // ── Helpers internos ────────────────────────────────────────────────────
  private findSession(id: string): SessionSummary {
    const session = this.sessions.find((s) => s.id === id);
    if (!session) throw new GatewayError('not_found', 'Conversa não encontrada.', 404);
    return session;
  }

  private resolveModel(modelId: string | null | undefined): { id: string; label: string; provider: string; accountId: string } {
    const fallback = DEMO_MODELS[0];
    const found = DEMO_MODELS.find((m) => m.id === modelId) || fallback;
    return {
      id: found.id,
      label: found.label,
      provider: found.provider,
      accountId: found.accountId || providerKey(found.provider, found.id),
    };
  }

  private launchTurn(
    session: SessionSummary,
    opts: { text: string; addUser: boolean; scriptKey?: DemoScriptKey; model?: string },
  ): { turn: DemoTurn; userMessageId: number | null } {
    const now = Date.now();
    const modelId = opts.model || session.model || DEMO_BOOTSTRAP.defaultModel;
    const model = this.resolveModel(modelId);
    const list = this.messages[session.id] || (this.messages[session.id] = []);
    let userMessageId: number | null = null;
    if (opts.addUser) {
      userMessageId = this.nextMessageId;
      this.nextMessageId += 1;
      list.push({ id: userMessageId, role: 'user', content: opts.text, createdAt: now });
      if (list.filter((m) => m.role === 'user').length === 1 && isDefaultTitle(session.title)) {
        session.title = deriveTitle(opts.text, 60);
      }
      session.preview = truncate(opts.text.replace(/\s+/g, ' ').trim(), 160);
      session.model = model.id;
      session.provider = providerKey(model.provider, model.id);
    }
    session.messageCount = list.length;
    session.updatedAt = now;
    session.running = true;

    this.nextTurnSeq += 1;
    const turnId = `demo${Date.now().toString(16)}${this.nextTurnSeq.toString(16).padStart(4, '0')}`;
    const key: DemoScriptKey = opts.scriptKey || selectDemoScript(opts.text, { workspace: session.workspace, model: model.id });
    const run: ScriptRun = {
      key,
      turnId,
      sessionId: session.id,
      userText: opts.text,
      modelId: model.id,
      modelLabel: model.label,
      provider: model.provider,
      accountId: model.accountId,
      workspace: session.workspace || DEMO_BOOTSTRAP.defaultWorkspace,
      providerLabel: providerLabel(model.provider, model.id),
    };
    const turn: DemoTurn = {
      id: turnId,
      sessionId: session.id,
      state: 'running',
      startedAt: now,
      endedAt: null,
      events: [],
      report: null,
      error: null,
      subscribers: new Set(),
      pendingApproval: null,
      pendingQuestion: null,
      cancelRequested: false,
      run,
      userText: opts.text,
      userMessageId,
      assistantMessageId: null,
      partialText: '',
      reasoningText: '',
      finalText: '',
      lastUsage: null,
      route: null,
    };
    this.turns.set(turnId, turn);
    this.activeBySession.set(session.id, turnId);

    const ctx = this.makeContext(turn);
    void runDemoScript(ctx)
      .catch((err) => {
        if (turn.state !== 'running') return;
        const message =
          err instanceof Error && err.message
            ? `Não consegui concluir o turno: ${err.message}`
            : 'Não consegui concluir o turno. Tente novamente.';
        this.emit(turn, 'failed', { turnId, sessionId: session.id, message });
      })
      .finally(() => {
        // segurança: se o roteiro terminou sem evento terminal, encerra como failed
        if (turn.state === 'running' && !this.disposed && !turn.cancelRequested) {
          this.emit(turn, 'failed', { turnId, sessionId: session.id, message: 'O turno terminou sem uma resposta final.' });
        }
      });

    return { turn, userMessageId };
  }

  private makeContext(turn: DemoTurn): DemoTurnContext {
    const run = turn.run;
    const emit = (type: string, data: any) => this.emit(turn, type, data);
    const cancelled = () => turn.state !== 'running' || turn.cancelRequested || this.disposed;
    return {
      run,
      isCancelled: cancelled,
      sleep: (ms: number) => sleep(Math.max(0, Math.min(ms, 8000))),
      emit,
      streamReasoning: async (text: string) => {
        const tokens = text.match(/\s*\S+\s*/g) || [text];
        for (const token of tokens) {
          if (cancelled()) return;
          emit('reasoning', { text: token });
          await sleep(Math.min(26, 10 + token.length * 1.1));
        }
      },
      streamText: async (text: string) => {
        const tokens = text.match(/\s*\S+\s*/g) || [text];
        for (const token of tokens) {
          if (cancelled()) return;
          emit('delta', { text: token });
          await sleep(Math.min(34, 11 + token.length * 1.9));
        }
      },
      toolCall: (id, name, args) => emit('tool_call', { id, name, args: JSON.stringify(args) }),
      toolProgress: async (id, tool, chunks, delayMs = 170) => {
        for (const chunk of chunks) {
          if (cancelled()) return;
          emit('tool_progress', { toolCallId: id, tool, chunk });
          await sleep(delayMs);
        }
      },
      toolResult: (id, name, ok, preview) => emit('tool_result', { id, name, ok, preview }),
      approval: (payload: ApprovalEventData) =>
        new Promise<ApprovalDecision>((resolve) => {
          if (cancelled()) {
            resolve('deny');
            return;
          }
          turn.pendingApproval = {
            id: payload.id,
            resolve: (decision) => {
              turn.pendingApproval = null;
              resolve(decision);
            },
          };
          emit('approval', payload);
          if (turn.state !== 'running') {
            turn.pendingApproval = null;
            resolve('deny');
          }
        }),
      question: (payload: QuestionEventData) =>
        new Promise<string[]>((resolve) => {
          if (cancelled()) {
            resolve([]);
            return;
          }
          turn.pendingQuestion = {
            id: payload.id,
            resolve: (answers) => {
              turn.pendingQuestion = null;
              resolve(answers);
            },
          };
          emit('question', payload);
          if (turn.state !== 'running') {
            turn.pendingQuestion = null;
            resolve([]);
          }
        }),
      notice: (text) => emit('notice', { text }),
      subagent: (payload: SubagentEventData) => emit('subagent', payload),
      tasks: (items: TaskItem[]) => emit('tasks', { items }),
      usage: (payload: UsageInfo) => {
        turn.lastUsage = payload;
        emit('usage', payload);
      },
      route: (payload: RouteInfo) => {
        turn.route = payload;
        emit('route', payload);
      },
      done: (payload: { text: string; stopReason?: string }) => {
        const usage = turn.lastUsage || {};
        if (turn.assistantMessageId === null) {
          turn.assistantMessageId = this.nextMessageId;
          this.nextMessageId += 1;
        }
        const text = typeof payload.text === 'string' && payload.text ? payload.text : turn.partialText;
        emit('done', {
          turnId: turn.id,
          sessionId: turn.sessionId,
          messageId: turn.assistantMessageId,
          userMessageId: turn.userMessageId,
          text,
          promptTokens: usage.input ?? 0,
          completionTokens: usage.output ?? 0,
          cacheReadTokens: usage.cacheRead ?? 0,
          cacheWriteTokens: usage.cacheWrite ?? 0,
          savedTokens: 0,
          modelUsed: run.modelId,
          accountId: run.accountId,
          stopReason: payload.stopReason || 'end_turn',
        });
      },
    };
  }

  private emit(turn: DemoTurn, type: string, data: any): void {
    if (turn.state !== 'running') return;
    const ev: DemoEvent = { seq: turn.events.length + 1, type, data };
    turn.events.push(ev);
    if (type === 'delta' && typeof data?.text === 'string') turn.partialText += data.text;
    if (type === 'reasoning' && typeof data?.text === 'string') turn.reasoningText += data.text;
    const terminal = type === 'done' || type === 'failed' || type === 'cancelled';
    if (terminal) {
      turn.endedAt = Date.now();
      turn.state = type as DemoTurn['state'];
      if (type === 'done') {
        turn.finalText = typeof data?.text === 'string' ? data.text : turn.partialText;
        turn.report = data as DoneEventData;
        if (typeof data?.messageId === 'number') turn.assistantMessageId = data.messageId;
      } else if (type === 'failed') {
        turn.error = String(data?.message || 'O turno falhou.');
      } else {
        turn.finalText = turn.partialText;
      }
    }
    for (const sub of [...turn.subscribers]) {
      if (sub.closed) continue;
      if (ev.seq <= sub.lastSeq) continue;
      sub.lastSeq = ev.seq;
      try {
        sub.onEvent({ seq: ev.seq, type: ev.type, data: ev.data });
      } catch {
        /* handler nunca derruba o motor */
      }
    }
    if (terminal) {
      for (const sub of [...turn.subscribers]) {
        if (sub.closed) continue;
        sub.closed = true;
        try {
          sub.onStatus?.('closed');
        } catch {
          /* noop */
        }
      }
      turn.subscribers.clear();
      // libera quem estiver esperando aprovação/pergunta
      const pa = turn.pendingApproval;
      turn.pendingApproval = null;
      if (pa) pa.resolve('deny');
      const pq = turn.pendingQuestion;
      turn.pendingQuestion = null;
      if (pq) pq.resolve([]);
      this.finalizeTurn(turn, type);
    }
  }

  private finalizeTurn(turn: DemoTurn, type: 'done' | 'failed' | 'cancelled'): void {
    const session = this.sessions.find((s) => s.id === turn.sessionId);
    if (!session) return;
    const now = turn.endedAt || Date.now();
    const list = this.messages[session.id] || (this.messages[session.id] = []);
    const content = (turn.finalText || '').trim();
    const reasoning = turn.reasoningText.trim();
    // done → persiste resposta final; cancelled com texto parcial → persiste parcial; failed → não persiste parcial
    if (type !== 'failed' && (content || (type === 'done' && reasoning))) {
      const assistantId = turn.assistantMessageId ?? this.nextMessageId++;
      if (!list.some((m) => m.id === assistantId)) {
        // Como o PC: as chamadas e os resultados ficam no histórico.
        const calls = turn.events.filter((e) => e.type === 'tool_call').map((e) => e.data as { id: string; name: string; args: unknown });
        if (calls.length) {
          list.push({
            id: this.nextMessageId++,
            role: 'assistant',
            content: '',
            createdAt: now,
            toolCalls: calls.map((c) => ({ id: c.id, name: c.name, arguments: typeof c.args === 'string' ? c.args : JSON.stringify(c.args ?? {}) })),
          });
          for (const c of calls) {
            const result = turn.events.find((e) => e.type === 'tool_result' && (e.data as { id?: string }).id === c.id);
            list.push({
              id: this.nextMessageId++,
              role: 'tool',
              content: String((result?.data as { preview?: unknown } | undefined)?.preview ?? ''),
              createdAt: now,
              toolName: c.name,
              toolCalls: { tool_call_id: c.id },
            });
          }
        }
        list.push({
          id: assistantId,
          role: 'assistant',
          content: content || '',
          createdAt: now,
          reasoning: reasoning || null,
          tokenCount: turn.lastUsage?.output ?? null,
        });
      }
    }
    session.messageCount = list.length;
    session.running = false;
    session.updatedAt = now;
    if (type === 'done' && content) {
      session.preview = previewOf(content);
      session.model = turn.run.modelId;
      session.provider = providerKey(turn.run.provider, turn.run.modelId);
    }
    if (this.activeBySession.get(session.id) === turn.id) this.activeBySession.delete(session.id);
    // ordena sessões por updatedAt desc (a Home já mostra a conversa no topo)
    this.sessions.sort((a, b) => b.updatedAt - a.updatedAt);
  }

  // ── Contrato: pareamento / estado ────────────────────────────────────────
  async pair(input: { code: string; deviceName: string; platform?: string }): Promise<PairResponse> {
    await sleep(120);
    if (this.disposed) throw new GatewayError('network_error', 'Demonstração encerrada.', 0);
    const me = createDemoMe(Date.now());
    void input;
    return {
      deviceToken: 'demo-token',
      device: me.device,
      agent: me.agent,
      gateway: { url: DEMO_GATEWAY_URL },
    };
  }

  async me(): Promise<MeResponse> {
    await sleep(16 + Math.floor(Math.random() * 22));
    if (this.disposed) throw new GatewayError('network_error', 'Demonstração encerrada.', 0);
    return createDemoMe(Date.now());
  }

  async bootstrap(): Promise<Bootstrap> {
    await sleep(70);
    if (this.disposed) throw new GatewayError('network_error', 'Demonstração encerrada.', 0);
    return clone(DEMO_BOOTSTRAP);
  }

  // ── Contrato: sessões ────────────────────────────────────────────────────
  async listSessions(opts: ListSessionsOptions = {}): Promise<{ sessions: SessionSummary[]; total: number }> {
    await sleep(90);
    if (this.disposed) throw new GatewayError('network_error', 'Demonstração encerrada.', 0);
    const q = (opts.query || '').trim().toLowerCase();
    let list = [...this.sessions].sort((a, b) => b.updatedAt - a.updatedAt);
    if (q) {
      list = list.filter((s) =>
        [s.title, s.preview, s.workspace || '', s.model || ''].some((field) => field.toLowerCase().includes(q)),
      );
    }
    const total = list.length;
    const offset = opts.offset ?? 0;
    const limit = opts.limit ?? 50;
    return { sessions: clone(list.slice(offset, offset + limit)), total };
  }

  async getSession(id: string, limit = 200, known?: string): Promise<SessionDetail> {
    await sleep(80);
    if (this.disposed) throw new GatewayError('network_error', 'Demonstração encerrada.', 0);
    const session = this.findSession(id);
    const list = (this.messages[id] || []).slice(-limit);
    const rev = `${session.updatedAt}.${list.length}.${session.running}`;
    if (known === rev) return { session: clone(session), messages: [], rev, unchanged: true };
    return { session: clone(session), messages: clone(list), rev };
  }

  async createSession(input: CreateSessionInput): Promise<{ session: SessionSummary }> {
    await sleep(160);
    if (this.disposed) throw new GatewayError('network_error', 'Demonstração encerrada.', 0);
    if (input.profile === 'voice') {
      const existing = this.sessions.find((s) => s.sourceProfile === 'voice');
      if (existing) {
        existing.archived = false;
        return { session: clone(existing) };
      }
    }
    const now = Date.now();
    const title = (input.title || '').trim().slice(0, 120) || (input.profile === 'voice' ? 'Voz' : 'Nova conversa');
    const workspace = input.workspace || DEMO_BOOTSTRAP.defaultWorkspace;
    const modelId = input.model || DEMO_BOOTSTRAP.defaultModel;
    const model = this.resolveModel(modelId);
    const session: SessionSummary = {
      id: `demo-${uid('s')}`,
      title,
      source: 'native',
      sourceProfile: input.profile || null,
      createdAt: now,
      updatedAt: now,
      archived: false,
      model: model.id,
      provider: providerKey(model.provider, model.id),
      workspace,
      preview: '',
      messageCount: 0,
      running: false,
    };
    this.sessions.unshift(session);
    this.messages[session.id] = [];
    return { session: clone(session) };
  }

  async updateSession(id: string, patch: UpdateSessionInput): Promise<{ session: SessionSummary }> {
    await sleep(130);
    if (this.disposed) throw new GatewayError('network_error', 'Demonstração encerrada.', 0);
    const session = this.findSession(id);
    if (typeof patch.title === 'string' && patch.title.trim()) {
      session.title = patch.title.trim().slice(0, 120);
    }
    if (typeof patch.model === 'string' && patch.model.trim()) {
      const model = this.resolveModel(patch.model.trim());
      session.model = model.id;
      session.provider = providerKey(model.provider, model.id);
    }
    session.updatedAt = Date.now();
    return { session: clone(session) };
  }

  async deleteSession(id: string): Promise<{ ok: boolean }> {
    await sleep(150);
    if (this.disposed) throw new GatewayError('network_error', 'Demonstração encerrada.', 0);
    const session = this.findSession(id);
    const activeId = this.activeBySession.get(session.id);
    const active = activeId ? this.turns.get(activeId) : null;
    if (session.running || (active && active.state === 'running')) {
      throw new GatewayError('turn_in_progress', 'O Zerith ainda está respondendo nesta conversa. Interrompa o turno antes de excluir.', 409, {
        activeTurnId: activeId,
      });
    }
    this.sessions = this.sessions.filter((s) => s.id !== id);
    delete this.messages[id];
    return { ok: true };
  }

  // ── Contrato: turnos ─────────────────────────────────────────────────────
  async startTurn(sessionId: string, input: StartTurnInput): Promise<StartTurnResponse> {
    await sleep(140);
    if (this.disposed) throw new GatewayError('network_error', 'Demonstração encerrada.', 0);
    const session = this.findSession(sessionId);
    const text = (input.text || '').trim();
    const hasAttachments = Array.isArray(input.attachments) && input.attachments.length > 0;
    if (!text && !hasAttachments) throw new GatewayError('bad_request', 'Escreva uma mensagem antes de enviar.', 400);
    if (text.length > 100_000) throw new GatewayError('bad_request', 'A mensagem é longa demais.', 400);
    const activeId = this.activeBySession.get(sessionId);
    const active = activeId ? this.turns.get(activeId) : null;
    if (active && active.state === 'running') {
      throw new GatewayError('turn_in_progress', 'Já existe um turno em andamento nesta conversa.', 409, { activeTurnId: active.id });
    }
    const { turn, userMessageId } = this.launchTurn(session, {
      text,
      addUser: true,
      model: input.model || session.model || undefined,
    });
    return { turnId: turn.id, sessionId, userMessageId };
  }

  async getTurn(turnId: string): Promise<TurnState> {
    await sleep(50);
    const turn = this.turns.get(turnId);
    if (!turn) throw new GatewayError('not_found', 'Turno não encontrado.', 404);
    return {
      turnId: turn.id,
      sessionId: turn.sessionId,
      state: turn.state,
      startedAt: turn.startedAt,
      endedAt: turn.endedAt,
      report: turn.report ? clone(turn.report) : null,
      error: turn.error,
    };
  }

  async cancelTurn(turnId: string): Promise<{ ok: boolean; state: string }> {
    await sleep(90);
    const turn = this.turns.get(turnId);
    if (!turn) throw new GatewayError('not_found', 'Turno não encontrado.', 404);
    if (turn.state !== 'running') return { ok: true, state: turn.state };
    turn.cancelRequested = true;
    this.emit(turn, 'cancelled', { turnId: turn.id, sessionId: turn.sessionId });
    return { ok: true, state: 'cancelled' };
  }

  async answerApproval(turnId: string, approvalId: number, decision: ApprovalDecision): Promise<{ ok: boolean }> {
    await sleep(150 + Math.floor(Math.random() * 90));
    const turn = this.turns.get(turnId);
    if (!turn) throw new GatewayError('not_found', 'Turno não encontrado.', 404);
    if (turn.state !== 'running' || turn.cancelRequested) return { ok: false };
    const pending = turn.pendingApproval;
    if (!pending || pending.id !== approvalId) return { ok: false };
    turn.pendingApproval = null;
    pending.resolve(decision);
    return { ok: true };
  }

  async answerQuestion(turnId: string, questionId: number, answers: string[]): Promise<{ ok: boolean }> {
    await sleep(160 + Math.floor(Math.random() * 90));
    const turn = this.turns.get(turnId);
    if (!turn) throw new GatewayError('not_found', 'Turno não encontrado.', 404);
    if (turn.state !== 'running' || turn.cancelRequested) return { ok: false };
    const pending = turn.pendingQuestion;
    if (!pending || pending.id !== questionId) return { ok: false };
    const clean = (Array.isArray(answers) ? answers : []).map((a) => String(a).trim()).filter(Boolean);
    if (!clean.length) return { ok: false };
    turn.pendingQuestion = null;
    pending.resolve(clean);
    return { ok: true };
  }

  async steer(turnId: string, text: string): Promise<{ ok: boolean }> {
    await sleep(110);
    const turn = this.turns.get(turnId);
    if (!turn) throw new GatewayError('not_found', 'Turno não encontrado.', 404);
    const clean = (text || '').trim();
    if (turn.state !== 'running' || turn.cancelRequested || !clean) return { ok: false };
    this.emit(turn, 'steered', { text: clean });
    return { ok: true };
  }

  // ── Extensões v1.2 (dados fictícios; somente leitura no PC) ───────────────
  async getInventory(): Promise<InventoryResponse> {
    await sleep(180);
    return makeDemoInventory(Date.now());
  }

  async getMemory(limit = 200): Promise<MemoryResponse> {
    await sleep(180);
    const data = makeDemoMemory(Date.now());
    const max = Math.min(500, Math.max(1, Math.round(Number.isFinite(limit) ? limit : 200)));
    return { ...data, facts: data.facts.slice(0, max) };
  }

  async getUsage(hours: number): Promise<UsageResponse> {
    await sleep(160);
    return makeDemoUsage(hours, Date.now());
  }

  async getQuotas(): Promise<QuotasResponse> {
    await sleep(140);
    return makeDemoQuotas(Date.now());
  }

  async getRoutines(): Promise<{ routines: RoutineInfo[] }> {
    await sleep(140);
    return { routines: demoRoutines(Date.now()) };
  }

  async getSkills(): Promise<{ skills: SkillInfo[] }> {
    await sleep(140);
    return { skills: demoSkills().map(({ body: _body, ...s }) => s) };
  }

  async getSkill(name: string): Promise<SkillDetailInfo> {
    await sleep(120);
    const found = demoSkills().find((s) => s.name === name);
    if (!found) throw new Error('Skill não encontrada.');
    return found;
  }

  async getInsights(id: string): Promise<SessionInsights> {
    const { session } = await this.getSession(id);
    return demoInsights(session);
  }

  async getVoiceModels(): Promise<VoiceModelsResponse> {
    await sleep(120);
    return {
      configured: false,
      defaults: { tts: 'fish-audio/s3-pro:free', stt: 'local:ios-speech' },
      sttNote:
        'A OpenRouter não possui modelo STT gratuito (:free) hoje; o reconhecimento nativo do iPhone (SFSpeechRecognizer) é o único 100% grátis.',
      ttsModels: [
        { id: 'fish-audio/s3-pro:free', label: 'Fish Audio S3 Pro', provider: 'OpenRouter', kind: 'tts', isFree: true, isLocal: false, ptBr: true, priceLabel: 'Grátis ($0 · fair-use)', note: 'Flagship de baixa latência para agentes de voz.' },
        { id: 'heygen/heygen-voice-1-turbo:free', label: 'HeyGen Voice 1 Turbo', provider: 'OpenRouter', kind: 'tts', isFree: true, isLocal: false, ptBr: true, priceLabel: 'Grátis ($0 · fair-use)', note: 'Alternativa gratuita rápida (sabrina/bram).', defaultVoice: 'sabrina', voices: ['sabrina', 'bram'] },
        { id: 'fish-audio/s2.1-pro-free:free', label: 'Fish Audio S2.1 Pro Free', provider: 'OpenRouter', kind: 'tts', isFree: true, isLocal: false, ptBr: true, priceLabel: 'Grátis ($0 · fair-use)', note: 'Variante gratuita estável da família Fish Audio.' },
        { id: 'local:ios-speech', label: 'Voz nativa do iPhone', provider: 'iOS', kind: 'tts', isFree: true, isLocal: true, ptBr: true, priceLabel: 'Grátis (offline)', note: 'AVSpeechSynthesizer no aparelho — latência zero.' },
        { id: 'qwen/qwen-audio-3.1-tts-flash', label: 'Qwen Audio 3.1 TTS Flash', provider: 'OpenRouter', kind: 'tts', isFree: false, isLocal: false, ptBr: true, priceLabel: '$0,23 in / $1,87 out (1M tok)', note: 'Melhor custo-benefício moderno com voz pt-BR nativa.', defaultVoice: 'qwen-audio-3.1-tts-flash-aurora_pt_br' },
        { id: 'hexgrad/kokoro-82m', label: 'Kokoro 82M', provider: 'OpenRouter', kind: 'tts', isFree: false, isLocal: false, ptBr: true, priceLabel: '$0,99 / 1M chars (~5.000 resp./$1)', note: 'Modelo pago mais barato; vozes em português.', defaultVoice: 'pf_dora' },
        { id: 'google/gemini-3.8-flash-lite-tts', label: 'Gemini 3.8 Flash Lite TTS', provider: 'OpenRouter', kind: 'tts', isFree: false, isLocal: false, ptBr: true, priceLabel: '$0,50 in / $6,00 out (1M tok)', note: 'Rápido e consistente em alto volume.', defaultVoice: 'Umbriel' },
        { id: 'microsoft/mai-voice-2.1-flash', label: 'Microsoft MAI-Voice 2.1 Flash', provider: 'OpenRouter', kind: 'tts', isFree: false, isLocal: false, ptBr: true, priceLabel: '$15 / 1M chars', note: '6 vozes brasileiras naturais para tempo real.', defaultVoice: 'pt-BR-Luana:MAI-Voice-2.1-Flash' },
        { id: 'fish-audio/s3-pro', label: 'Fish Audio S3 Pro (pago)', provider: 'OpenRouter', kind: 'tts', isFree: false, isLocal: false, ptBr: true, priceLabel: '$15 / 1M bytes', note: 'Mesmo motor do gratuito, sem limite de fair-use.' },
        { id: 'elevenlabs/eleven-v3', label: 'ElevenLabs Eleven v3', provider: 'OpenRouter', kind: 'tts', isFree: false, isLocal: false, ptBr: true, priceLabel: '$80 / 1M chars', note: 'Máxima expressividade (custo premium).' },
      ],
      sttModels: [
        { id: 'local:ios-speech', label: 'Fala nativa do iPhone', provider: 'iOS', kind: 'stt', isFree: true, isLocal: true, ptBr: true, priceLabel: 'Grátis (offline)', note: 'SFSpeechRecognizer pt-BR — único STT 100% grátis hoje.' },
        { id: 'openai/whisper-large-v3-turbo', label: 'Whisper Large V3 Turbo', provider: 'OpenRouter', kind: 'stt', isFree: false, isLocal: false, ptBr: true, priceLabel: '~$0,000003/s (~$0,01/hora)', note: 'Ultra barato e ótimo em português e termos técnicos.' },
        { id: 'cohere/transcribe-2-nano', label: 'Cohere Transcribe 2 Nano', provider: 'OpenRouter', kind: 'stt', isFree: false, isLocal: false, ptBr: true, priceLabel: '~$0,000008/s (~$0,03/hora)', note: 'Compacto e rápido com timestamps.' },
        { id: 'mistralai/voxtral-mini-transcribe-3-0', label: 'Mistral Voxtral Mini Transcribe 3', provider: 'OpenRouter', kind: 'stt', isFree: false, isLocal: false, ptBr: true, priceLabel: 'Pago por segundo (OpenRouter)', note: 'Suporta keyterms (ONT, OLT, Parks, GPON, PPPoE).' },
        { id: 'deepgram/nova-3', label: 'Deepgram Nova-3', provider: 'OpenRouter', kind: 'stt', isFree: false, isLocal: false, ptBr: true, priceLabel: 'Pago por segundo (OpenRouter)', note: 'Baixíssima latência + keyterms.' },
      ],
    };
  }

  async voiceTts(): Promise<VoiceTtsResponse> {
    throw new GatewayError('openrouter_not_configured', 'No modo demonstração, a voz usa o sintetizador nativo do iPhone.', 503);
  }

  async voiceStt(): Promise<VoiceSttResponse> {
    throw new GatewayError('openrouter_not_configured', 'No modo demonstração, a transcrição usa o reconhecimento do iPhone.', 503);
  }

  async voiceConcierge(input: VoiceConciergeRequest): Promise<VoiceConciergeResponse> {
    await sleep(160);
    if (input.mode === 'summarize') {
      return {
        ok: true,
        mode: 'summarize',
        reply: (input.agentReply || 'Pronto, concluí a verificação.').slice(0, 180),
        provider: 'demo',
        model: 'demo-fast',
      };
    }
    return {
      ok: true,
      mode: 'route',
      action: 'delegate',
      reply: 'Beleza, já estou verificando isso agora.',
      provider: 'demo',
      model: 'demo-fast',
    };
  }

  async createVoiceLiveToken(): Promise<VoiceLiveTokenResponse> {
    throw new GatewayError(
      'gemini_not_configured',
      'No modo demonstração, o Gemini Live não está disponível (usa o fluxo local).',
      503,
    );
  }

  async listDevices(): Promise<DevicesResponse> {
    await sleep(140);
    const sorted = [...this.devices].sort((a, b) => {
      if (a.current !== b.current) return a.current ? -1 : 1;
      return Number(b.lastSeenAt || 0) - Number(a.lastSeenAt || 0);
    });
    return { devices: sorted, currentDeviceId: DEMO_CURRENT_DEVICE_ID };
  }

  async revokeDevice(id: string): Promise<RevokeDeviceResponse> {
    await sleep(180);
    const target = this.devices.find((d) => d.id === id);
    if (!target) throw new GatewayError('not_found', 'Dispositivo não encontrado.', 404);
    if (target.current) {
      this.devices = this.devices.filter((d) => d.id !== id);
      return { ok: true, revokedCurrent: true };
    }
    this.devices = this.devices.filter((d) => d.id !== id);
    return { ok: true, revokedCurrent: false };
  }

  async revokeOtherDevices(): Promise<RevokeOthersResponse> {
    await sleep(180);
    const before = this.devices.length;
    this.devices = this.devices.filter((d) => d.current);
    return { ok: true, revoked: before - this.devices.length };
  }

  subscribeTurn(turnId: string, handlers: TurnSubscriptionHandlers): () => void {
    const turn = this.turns.get(turnId);
    let active = true;
    if (!turn) {
      queueMicrotask(() => {
        if (!active) return;
        handlers.onStatus?.('connecting');
        handlers.onError?.(new GatewayError('not_found', 'Turno não encontrado.', 404));
        handlers.onStatus?.('error');
      });
      return () => {
        active = false;
      };
    }
    const sub: DemoSubscriber = {
      onEvent: handlers.onEvent,
      onStatus: handlers.onStatus,
      lastSeq: handlers.after && handlers.after > 0 ? handlers.after : 0,
      closed: false,
    };
    queueMicrotask(() => {
      if (!active) return;
      handlers.onStatus?.('connecting');
      for (const ev of turn.events) {
        if (ev.seq <= sub.lastSeq) continue;
        sub.lastSeq = ev.seq;
        try {
          handlers.onEvent({ seq: ev.seq, type: ev.type, data: clone(ev.data) });
        } catch {
          /* noop */
        }
      }
      if (turn.state === 'running') {
        if (!active) return;
        turn.subscribers.add(sub);
        handlers.onStatus?.('open');
      } else {
        sub.closed = true;
        handlers.onStatus?.('closed');
      }
    });
    return () => {
      active = false;
      sub.closed = true;
      turn.subscribers.delete(sub);
    };
  }

  /** Encerra timers/assinaturas ao sair da demonstração. */
  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    for (const turn of this.turns.values()) {
      if (turn.state === 'running') {
        turn.cancelRequested = true;
        this.emit(turn, 'cancelled', { turnId: turn.id, sessionId: turn.sessionId });
      }
      for (const sub of turn.subscribers) {
        sub.closed = true;
        try {
          sub.onStatus?.('closed');
        } catch {
          /* noop */
        }
      }
      turn.subscribers.clear();
    }
  }
}

export { DEMO_AGENT_NAME, DEMO_DEVICE_NAME, DEMO_GATEWAY_URL };
