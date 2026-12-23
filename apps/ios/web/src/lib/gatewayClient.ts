import { GatewayError, isGatewayError } from './errors';
import { createSSEParser, type RawSSEEvent } from './sse';
import type {
  ApprovalDecision,
  Bootstrap,
  CreateSessionInput,
  DevicesResponse,
  DoneEventData,
  InventoryResponse,
  ListSessionsOptions,
  MemoryResponse,
  MeResponse,
  PairResponse,
  QuotasResponse,
  RevokeDeviceResponse,
  RevokeOthersResponse,
  SessionDetail,
  SessionInsights,
  RoutineInfo,
  SkillInfo,
  SkillDetailInfo,
  SessionSummary,
  StartTurnInput,
  StartTurnResponse,
  StreamStatus,
  TurnEvent,
  TurnState,
  TurnSubscriptionHandlers,
  UpdateSessionInput,
  UsageResponse,
  VoiceConciergeRequest,
  VoiceConciergeResponse,
  VoiceLiveTokenResponse,
  VoiceModelsResponse,
  VoiceSttResponse,
  VoiceTtsResponse,
  ZerithClient,
} from './types';

const TERMINAL_TYPES = new Set(['done', 'failed', 'cancelled']);
const RECONNECT_BACKOFF_MS = [500, 1000, 2000, 3500, 5000, 7000];
const MAX_RECONNECT_ATTEMPTS = 6;

export function normalizeBaseUrl(raw: string): string {
  let value = (raw || '').trim();
  if (!value) return '';
  if (!/^[a-z][a-z0-9+.-]*:\/\//i.test(value)) value = `https://${value}`;
  value = value.replace(/\/+$/, '');
  try {
    const parsed = new URL(value);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return '';
    // remove query/hash acidentais; mantém path base se houver
    return `${parsed.origin}${parsed.pathname.replace(/\/+$/, '')}`;
  } catch {
    return '';
  }
}

export function isValidGatewayUrl(raw: string): boolean {
  return normalizeBaseUrl(raw).length > 0;
}

/** Código de pareamento: 8 chars do alfabeto do contrato (sem I/O/0/1). */
export const PAIR_CODE_ALPHABET = 'ABCDEFGHJKLMNPQRSTUVWXYZ23456789';

export function normalizePairCode(raw: string): string {
  return (raw || '').toUpperCase().replace(/[^A-Z0-9]/g, '').slice(0, 8);
}

export function formatPairCode(raw: string): string {
  const clean = normalizePairCode(raw);
  return clean.length > 4 ? `${clean.slice(0, 4)}-${clean.slice(4)}` : clean;
}

export function validatePairCode(raw: string): { ok: boolean; code: string; reason?: 'incomplete' | 'alphabet' } {
  const clean = normalizePairCode(raw);
  if (clean.length !== 8) return { ok: false, code: clean, reason: 'incomplete' };
  for (const ch of clean) {
    if (!PAIR_CODE_ALPHABET.includes(ch)) return { ok: false, code: clean, reason: 'alphabet' };
  }
  return { ok: true, code: `${clean.slice(0, 4)}-${clean.slice(4)}` };
}

export interface GatewayClientOptions {
  baseUrl: string;
  token?: string;
  deviceName?: string;
}

interface RequestOptions {
  method?: string;
  body?: unknown;
  auth?: boolean;
  timeoutMs?: number;
  signal?: AbortSignal;
}

const DEFAULT_TIMEOUT_MS = 30_000;

/**
 * Cliente real do gateway (docs/mobile-protocol.md).
 * - Bearer deviceToken em todas as rotas /v1/* exceto /v1/pair;
 * - erros tipados em GatewayError(code);
 * - SSE via fetch + ReadableStream (Authorization + Accept: text/event-stream),
 *   com Last-Event-ID/after, backoff e fallback GET /v1/turns/:id.
 */
export class GatewayClient implements ZerithClient {
  readonly mode = 'live' as const;
  baseUrl: string;
  token: string;
  deviceName: string;

  constructor(options: GatewayClientOptions) {
    this.baseUrl = normalizeBaseUrl(options.baseUrl);
    this.token = options.token || '';
    this.deviceName = options.deviceName || 'iPhone';
  }

  apiUrl(path: string): string {
    return `${this.baseUrl}${path.startsWith('/') ? path : `/${path}`}`;
  }

  setToken(token: string): void {
    this.token = token;
  }

  private authHeaders(auth: boolean): Record<string, string> {
    const headers: Record<string, string> = { Accept: 'application/json' };
    if (auth && this.token) headers.Authorization = `Bearer ${this.token}`;
    return headers;
  }

  async errorFromResponse(res: Response): Promise<GatewayError> {
    let body: any = null;
    try {
      const text = await res.text();
      body = text ? JSON.parse(text) : null;
    } catch {
      body = null;
    }
    let code: string;
    if (body && typeof body.code === 'string' && body.code) code = body.code;
    else if (res.status === 401 || res.status === 403) code = 'unauthorized';
    else if (res.status === 404) code = 'not_found';
    else if (res.status === 429) code = 'rate_limited';
    else if (res.status === 400) code = 'bad_request';
    else if (res.status >= 500) code = 'gateway_unavailable';
    else code = 'http_error';
    const message =
      body && typeof body.error === 'string' && body.error
        ? body.error
        : body && typeof body.message === 'string' && body.message
          ? body.message
          : `O gateway respondeu ${res.status}.`;
    const activeTurnId =
      body && (typeof body.activeTurnId === 'string' || typeof body.activeTurnId === 'number')
        ? String(body.activeTurnId)
        : undefined;
    const retryAfterMs =
      body && typeof body.retryAfterMs === 'number'
        ? body.retryAfterMs
        : res.headers.get('retry-after')
          ? Number(res.headers.get('retry-after')) * 1000
          : undefined;
    return new GatewayError(code, message, res.status, { activeTurnId, retryAfterMs });
  }

  private async request<T>(path: string, options: RequestOptions = {}): Promise<T> {
    const { method = 'GET', body, auth = true, timeoutMs = DEFAULT_TIMEOUT_MS, signal } = options;
    if (auth && !this.token) {
      throw new GatewayError('unauthorized', 'Este dispositivo ainda não está pareado.', 401);
    }
    if (!this.baseUrl) {
      throw new GatewayError('bad_request', 'A URL do gateway não foi configurada.', 400);
    }
    const controller = new AbortController();
    let timedOut = false;
    let externallyAborted = false;
    const timer = setTimeout(() => {
      timedOut = true;
      controller.abort();
    }, timeoutMs);
    const onExternalAbort = () => {
      externallyAborted = true;
      controller.abort();
    };
    if (signal) {
      if (signal.aborted) {
        clearTimeout(timer);
        throw new GatewayError('aborted', 'Operação cancelada.', 0);
      }
      signal.addEventListener('abort', onExternalAbort, { once: true });
    }
    const headers = this.authHeaders(auth);
    if (body !== undefined) headers['Content-Type'] = 'application/json';
    let res: Response;
    try {
      res = await fetch(this.apiUrl(path), {
        method,
        headers,
        body: body !== undefined ? JSON.stringify(body) : undefined,
        signal: controller.signal,
        cache: 'no-store',
      });
    } catch (err) {
      clearTimeout(timer);
      signal?.removeEventListener('abort', onExternalAbort);
      if (externallyAborted) throw new GatewayError('aborted', 'Operação cancelada.', 0);
      if (timedOut) throw new GatewayError('timeout', 'A conexão demorou demais para responder.', 0);
      throw new GatewayError('network_error', 'Não foi possível falar com o gateway.', 0);
    }
    clearTimeout(timer);
    signal?.removeEventListener('abort', onExternalAbort);

    if (!res.ok) {
      throw await this.errorFromResponse(res);
    }
    if (res.status === 204) return undefined as T;
    let text: string;
    try {
      text = await res.text();
    } catch {
      throw new GatewayError('network_error', 'A conexão caiu enquanto a resposta chegava.', 0);
    }
    if (!text) return undefined as T;
    try {
      return JSON.parse(text) as T;
    } catch {
      throw new GatewayError('bad_response', 'O gateway respondeu em um formato inesperado.', res.status);
    }
  }

  // ── Pareamento ────────────────────────────────────────────────────────────
  async pair(input: { code: string; deviceName: string; platform?: string }): Promise<PairResponse> {
    const code = input.code.trim();
    if (!code) throw new GatewayError('bad_request', 'Informe o código de pareamento.', 400);
    if (!this.baseUrl) throw new GatewayError('bad_request', 'Informe a URL do gateway.', 400);
    const data = await this.request<PairResponse>('/v1/pair', {
      method: 'POST',
      auth: false,
      body: { code, deviceName: input.deviceName || 'iPhone', platform: input.platform || 'ios' },
    });
    if (!data || typeof data.deviceToken !== 'string' || !data.deviceToken) {
      throw new GatewayError('bad_response', 'O gateway não devolveu o token do dispositivo.', 200);
    }
    return data;
  }

  // ── Estado ────────────────────────────────────────────────────────────────
  me(): Promise<MeResponse> {
    return this.request<MeResponse>('/v1/me', { timeoutMs: 12_000 });
  }

  bootstrap(): Promise<Bootstrap> {
    return this.request<Bootstrap>('/v1/bootstrap', { timeoutMs: 25_000 });
  }

  // ── Sessões ───────────────────────────────────────────────────────────────
  listSessions(opts: ListSessionsOptions = {}): Promise<{ sessions: SessionSummary[]; total: number }> {
    const limit = opts.limit ?? 50;
    const offset = opts.offset ?? 0;
    const query = opts.query ? `&query=${encodeURIComponent(opts.query)}` : '';
    return this.request<{ sessions: SessionSummary[]; total: number }>(
      `/v1/sessions?limit=${limit}&offset=${offset}${query}`,
      { timeoutMs: 25_000 },
    ).then((res) => ({
      sessions: Array.isArray(res?.sessions) ? res.sessions : [],
      total: typeof res?.total === 'number' ? res.total : Array.isArray(res?.sessions) ? res.sessions.length : 0,
    }));
  }

  getSession(id: string, limit = 200, rev?: string): Promise<SessionDetail> {
    const known = rev ? `&rev=${encodeURIComponent(rev)}` : '';
    return this.request<SessionDetail>(`/v1/sessions/${encodeURIComponent(id)}?limit=${limit}${known}`, {
      timeoutMs: 25_000,
    });
  }

  getRoutines(): Promise<{ routines: RoutineInfo[] }> {
    return this.request<{ routines: RoutineInfo[] }>('/v1/routines', { timeoutMs: 20_000 });
  }

  getSkills(): Promise<{ skills: SkillInfo[] }> {
    return this.request<{ skills: SkillInfo[] }>('/v1/skills', { timeoutMs: 20_000 });
  }

  getSkill(name: string): Promise<SkillDetailInfo> {
    return this.request<SkillDetailInfo>(`/v1/skills/${encodeURIComponent(name)}`, { timeoutMs: 20_000 });
  }

  getInsights(id: string): Promise<SessionInsights> {
    return this.request<SessionInsights>(`/v1/sessions/${encodeURIComponent(id)}/insights`, { timeoutMs: 25_000 });
  }

  createSession(input: CreateSessionInput): Promise<{ session: SessionSummary }> {
    const body: Record<string, unknown> = {};
    const title = input.title?.trim();
    if (title) body.title = title;
    if (input.workspace) body.workspace = input.workspace;
    if (input.model) body.model = input.model;
    if (input.profile) body.profile = input.profile.trim();
    return this.request<{ session: SessionSummary }>('/v1/sessions', { method: 'POST', body });
  }

  updateSession(id: string, patch: UpdateSessionInput): Promise<{ session: SessionSummary }> {
    const body: Record<string, unknown> = {};
    if (typeof patch.title === 'string' && patch.title.trim()) body.title = patch.title.trim().slice(0, 120);
    if (typeof patch.model === 'string' && patch.model.trim()) body.model = patch.model.trim();
    return this.request<{ session: SessionSummary }>(`/v1/sessions/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      body,
      timeoutMs: 20_000,
    });
  }

  deleteSession(id: string): Promise<{ ok: boolean }> {
    return this.request<{ ok: boolean }>(`/v1/sessions/${encodeURIComponent(id)}`, {
      method: 'DELETE',
      timeoutMs: 20_000,
    });
  }

  // ── Turnos ────────────────────────────────────────────────────────────────
  startTurn(sessionId: string, input: StartTurnInput): Promise<StartTurnResponse> {
    const text = (input.text || '').trim();
    const hasAttachments = Array.isArray(input.attachments) && input.attachments.length > 0;
    if (!text && !hasAttachments) {
      return Promise.reject(new GatewayError('bad_request', 'Escreva uma mensagem ou anexe uma foto antes de enviar.', 400));
    }
    if (text.length > 100_000) {
      return Promise.reject(new GatewayError('bad_request', 'A mensagem é longa demais (limite de 100.000 caracteres).', 400));
    }
    const body: Record<string, unknown> = { text };
    if (input.model) body.model = input.model;
    if (input.mode) body.mode = input.mode;
    if (input.reasoningEffort) body.reasoningEffort = input.reasoningEffort;
    if (input.clientRequestId) body.clientRequestId = input.clientRequestId;
    if (hasAttachments) body.attachments = input.attachments;
    return this.request<StartTurnResponse>(`/v1/sessions/${encodeURIComponent(sessionId)}/turns`, {
      method: 'POST',
      body,
      timeoutMs: hasAttachments ? 60_000 : 30_000,
    });
  }

  getTurn(turnId: string): Promise<TurnState> {
    return this.request<TurnState>(`/v1/turns/${encodeURIComponent(turnId)}`, { timeoutMs: 15_000 });
  }

  cancelTurn(turnId: string): Promise<{ ok: boolean; state: string }> {
    return this.request<{ ok: boolean; state: string }>(`/v1/turns/${encodeURIComponent(turnId)}/cancel`, {
      method: 'POST',
      body: {},
      timeoutMs: 15_000,
    });
  }

  answerApproval(turnId: string, approvalId: number, decision: ApprovalDecision): Promise<{ ok: boolean }> {
    return this.request<{ ok: boolean }>(`/v1/turns/${encodeURIComponent(turnId)}/approvals`, {
      method: 'POST',
      body: { approvalId, decision },
      timeoutMs: 15_000,
    });
  }

  answerQuestion(turnId: string, questionId: number, answers: string[]): Promise<{ ok: boolean }> {
    return this.request<{ ok: boolean }>(`/v1/turns/${encodeURIComponent(turnId)}/questions`, {
      method: 'POST',
      body: { questionId, answers },
      timeoutMs: 15_000,
    });
  }

  steer(turnId: string, text: string): Promise<{ ok: boolean }> {
    const clean = (text || '').trim();
    if (!clean) return Promise.resolve({ ok: false });
    return this.request<{ ok: boolean }>(`/v1/turns/${encodeURIComponent(turnId)}/steer`, {
      method: 'POST',
      body: { text: clean },
      timeoutMs: 15_000,
    });
  }

  subscribeTurn(turnId: string, handlers: TurnSubscriptionHandlers): () => void {
    return new TurnStream(this, turnId, handlers).start();
  }

  // ── Extensões v1.2 (docs/mobile-extensions.md) ────────────────────────────
  // Somente leitura no PC; dispositivos são atendidos pelo gateway.
  getInventory(): Promise<InventoryResponse> {
    return this.request<InventoryResponse>('/v1/inventory', { timeoutMs: 20_000 });
  }

  getMemory(limit = 200): Promise<MemoryResponse> {
    const safe = Math.min(500, Math.max(1, Math.round(Number.isFinite(limit) ? limit : 200)));
    return this.request<MemoryResponse>(`/v1/memory?limit=${safe}`, { timeoutMs: 20_000 });
  }

  getUsage(hours: number): Promise<UsageResponse> {
    const safe = [24, 168, 720].includes(hours) ? hours : 24;
    return this.request<UsageResponse>(`/v1/usage?hours=${safe}`, { timeoutMs: 20_000 });
  }

  getQuotas(): Promise<QuotasResponse> {
    return this.request<QuotasResponse>('/v1/quotas', { timeoutMs: 25_000 });
  }

  getVoiceModels(): Promise<VoiceModelsResponse> {
    return this.request<VoiceModelsResponse>('/v1/voice/models', { timeoutMs: 15_000 });
  }

  voiceTts(input: { text: string; model?: string; voice?: string; speed?: number }): Promise<VoiceTtsResponse> {
    return this.request<VoiceTtsResponse>('/v1/voice/tts', {
      method: 'POST',
      body: input,
      timeoutMs: 25_000,
    });
  }

  voiceStt(input: { audioBase64: string; format?: string; model?: string; language?: string }): Promise<VoiceSttResponse> {
    return this.request<VoiceSttResponse>('/v1/voice/stt', {
      method: 'POST',
      body: input,
      timeoutMs: 25_000,
    });
  }

  voiceConcierge(input: VoiceConciergeRequest): Promise<VoiceConciergeResponse> {
    return this.request<VoiceConciergeResponse>('/v1/voice/concierge', {
      method: 'POST',
      body: input,
      timeoutMs: 6_500,
    });
  }

  createVoiceLiveToken(voice?: string): Promise<VoiceLiveTokenResponse> {
    return this.request<VoiceLiveTokenResponse>('/v1/voice/live-token', {
      method: 'POST',
      body: voice ? { voice } : {},
      timeoutMs: 12_000,
    });
  }

  listDevices(): Promise<DevicesResponse> {
    return this.request<DevicesResponse>('/v1/devices', { timeoutMs: 15_000 });
  }

  revokeDevice(id: string): Promise<RevokeDeviceResponse> {
    return this.request<RevokeDeviceResponse>(`/v1/devices/${encodeURIComponent(id)}`, {
      method: 'DELETE',
      timeoutMs: 15_000,
    });
  }

  revokeOtherDevices(): Promise<RevokeOthersResponse> {
    return this.request<RevokeOthersResponse>('/v1/devices/revoke-others', {
      method: 'POST',
      body: {},
      timeoutMs: 15_000,
    });
  }
}

type ReadOutcome =
  | { kind: 'terminal' }
  | { kind: 'ended' }
  | { kind: 'not_found' }
  | { kind: 'fatal'; error: GatewayError };

/**
 * Uma assinatura SSE de turno. Ciclo de vida:
 *   connect → open → eventos … → terminal (fecha)  OU  cai → backoff → reconecta com after/Last-Event-ID
 *   → após N falhas ou 404 stream_not_found → fallback GET /v1/turns/:id
 *   → se o turno já terminou, sintetiza o evento terminal; se segue rodando, faz polling até terminar.
 */
class TurnStream {
  private closed = false;
  private terminal = false;
  private lastSeq: number;
  private attempt = 0;
  private hasOpened = false;
  private abortCtrl: AbortController | null = null;
  private wakeTimer: ReturnType<typeof setTimeout> | null = null;
  private wakeResolve: (() => void) | null = null;
  private lastStatus: StreamStatus | null = null;
  /// Início da janela em que o SSE ainda não existe no gateway (404
  /// stream_not_found): o stream só é criado quando o PC publica o 1º evento.
  private notFoundSince = 0;

  constructor(
    private readonly client: GatewayClient,
    private readonly turnId: string,
    private readonly handlers: TurnSubscriptionHandlers,
  ) {
    this.lastSeq = handlers.after && handlers.after > 0 ? handlers.after : 0;
  }

  start(): () => void {
    void this.run();
    return () => this.finish('closed');
  }

  private setStatus(status: StreamStatus): void {
    if (this.closed) return;
    if (this.lastStatus === status) return;
    this.lastStatus = status;
    try {
      this.handlers.onStatus?.(status);
    } catch {
      /* handler nunca deve derrubar o stream */
    }
  }

  private finish(status: StreamStatus): void {
    if (this.closed) return;
    this.closed = true;
    try {
      this.abortCtrl?.abort();
    } catch {
      /* noop */
    }
    this.wake();
    if (this.lastStatus !== status) {
      this.lastStatus = status;
      try {
        this.handlers.onStatus?.(status);
      } catch {
        /* noop */
      }
    }
  }

  private wait(ms: number): Promise<void> {
    return new Promise((resolve) => {
      if (this.closed) {
        resolve();
        return;
      }
      this.wakeResolve = resolve;
      this.wakeTimer = setTimeout(() => {
        this.wakeTimer = null;
        this.wakeResolve = null;
        resolve();
      }, ms);
    });
  }

  private wake(): void {
    if (this.wakeTimer) clearTimeout(this.wakeTimer);
    this.wakeTimer = null;
    const resolve = this.wakeResolve;
    this.wakeResolve = null;
    resolve?.();
  }

  private emitSynthetic(type: 'done' | 'failed' | 'cancelled', data: any): void {
    if (this.closed || this.terminal) return;
    this.lastSeq += 1;
    this.terminal = true;
    try {
      this.handlers.onEvent({ seq: this.lastSeq, type, data });
    } finally {
      this.finish('closed');
    }
  }

  private handleRaw(raw: RawSSEEvent): void {
    if (this.closed || this.terminal) return;
    const type = raw.event || 'message';
    if (!raw.data) return;
    let data: any;
    try {
      data = JSON.parse(raw.data);
    } catch {
      return;
    }
    if (type === 'message') return; // gateway sempre nomeia o evento
    let seq: number | undefined;
    if (raw.id !== undefined && /^\d+$/.test(raw.id)) {
      seq = Number(raw.id);
      // replay duplicado (após reconexão): ignora o que já foi entregue
      if (seq <= this.lastSeq) return;
      this.lastSeq = seq;
    }
    const isTerminal = TERMINAL_TYPES.has(type);
    try {
      this.handlers.onEvent({ seq, type, data: data ?? {} });
    } catch {
      /* UI nunca deve derrubar o stream */
    }
    if (isTerminal) {
      this.terminal = true;
      this.finish('closed');
    }
  }

  private async run(): Promise<void> {
    while (!this.closed && !this.terminal) {
      this.setStatus(this.hasOpened || this.attempt > 0 ? 'reconnecting' : 'connecting');
      const outcome = await this.readOnce();
      if (this.closed || this.terminal) return;

      if (outcome.kind === 'fatal') {
        this.reportError(outcome.error);
        return;
      }

      if (outcome.kind === 'not_found') {
        // O gateway só cria o stream do turno quando o PC publica o primeiro
        // evento. Logo após startTurn (202) o SSE quase sempre chega antes
        // disso e recebe 404 stream_not_found. Antes isso caía na hora no
        // polling lento de GET /v1/turns/:id (sem deltas; resposta só no fim).
        // Agora insistimos no SSE por alguns segundos até o stream existir.
        if (this.notFoundSince === 0) this.notFoundSince = Date.now();
        if (Date.now() - this.notFoundSince < 45_000) {
          this.setStatus(this.hasOpened ? 'reconnecting' : 'connecting');
          this.attempt += 1;
          // O turno pode já ter terminado e o stream expirado: sem perguntar,
          // a resposta pronta esperava os 45 s inteiros.
          if (this.attempt % 4 === 0) {
            const turn = await this.client.getTurn(this.turnId).catch(() => null);
            if (turn && ['done', 'failed', 'cancelled'].includes(turn.state)) {
              await this.recoverFromGetTurn(true);
              return;
            }
          }
          await this.wait(Math.min(250 + this.attempt * 100, 900));
          continue;
        }
        this.setStatus('fallback');
        const recovered = await this.recoverFromGetTurn(true);
        if (this.closed || this.terminal) return;
        if (recovered === 'unavailable') return;
        this.attempt += 1;
        await this.wait(Math.min(700 * this.attempt, 3000));
        continue;
      }

      // EOF prematuro, erro de rede ou 5xx transitório
      this.attempt += 1;
      if (this.attempt >= MAX_RECONNECT_ATTEMPTS) {
        this.setStatus('fallback');
        const recovered = await this.recoverFromGetTurn(false);
        if (this.closed || this.terminal) return;
        if (recovered === 'unavailable') return;
        this.attempt = 0;
      }
      this.setStatus('reconnecting');
      const base = RECONNECT_BACKOFF_MS[Math.min(this.attempt - 1, RECONNECT_BACKOFF_MS.length - 1)] ?? 5000;
      await this.wait(base + Math.floor(Math.random() * 160));
    }
  }

  private reportError(error: GatewayError): void {
    if (this.closed) return;
    try {
      this.handlers.onError?.(error);
    } finally {
      this.finish('error');
    }
  }

  private async recoverFromGetTurn(pollWhileRunning: boolean): Promise<'terminal' | 'running' | 'unavailable'> {
    let consecutiveErrors = 0;
    while (!this.closed && !this.terminal) {
      let turn: TurnState;
      try {
        turn = await this.client.getTurn(this.turnId);
        consecutiveErrors = 0;
      } catch (err) {
        if (this.closed) return 'unavailable';
        const ge = isGatewayError(err)
          ? err
          : new GatewayError('network_error', 'Não foi possível consultar o turno.', 0);
        if (ge.code === 'aborted') return 'unavailable';
        if (ge.code === 'not_found') {
          this.emitSynthetic('failed', {
            turnId: this.turnId,
            message: 'O acompanhamento deste turno expirou. Recarregue a conversa para ver o resultado.',
          });
          return 'terminal';
        }
        if (ge.code === 'unauthorized' || ge.code === 'bad_request') {
          this.reportError(ge);
          return 'unavailable';
        }
        consecutiveErrors += 1;
        const limit = pollWhileRunning ? 6 : 1;
        if (consecutiveErrors >= limit) {
          if (pollWhileRunning) this.reportError(ge);
          else this.handlers.onError?.(ge);
          if (!pollWhileRunning) this.finish('error');
          return 'unavailable';
        }
        await this.wait(1200 * consecutiveErrors);
        continue;
      }
      if (turn.state === 'done') {
        const report = (turn.report || {}) as DoneEventData;
        this.emitSynthetic('done', {
          ...report,
          turnId: turn.turnId || report.turnId,
          sessionId: turn.sessionId || report.sessionId,
        });
        return 'terminal';
      }
      if (turn.state === 'failed') {
        this.emitSynthetic('failed', {
          turnId: turn.turnId,
          sessionId: turn.sessionId,
          message: turn.error || turn.report?.text || 'O turno falhou.',
        });
        return 'terminal';
      }
      if (turn.state === 'cancelled') {
        this.emitSynthetic('cancelled', { turnId: turn.turnId, sessionId: turn.sessionId });
        return 'terminal';
      }
      // ainda rodando
      if (!pollWhileRunning) return 'running';
      this.setStatus('fallback');
      await this.wait(1400);
    }
    return this.terminal ? 'terminal' : 'unavailable';
  }

  private async readOnce(): Promise<ReadOutcome> {
    const ctrl = new AbortController();
    this.abortCtrl = ctrl;
    const token = this.client.token;
    if (!token) {
      return { kind: 'fatal', error: new GatewayError('unauthorized', 'Este dispositivo ainda não está pareado.', 401) };
    }
    const path = `/v1/turns/${encodeURIComponent(this.turnId)}/events?after=${this.lastSeq}`;
    const headers: Record<string, string> = {
      Accept: 'text/event-stream',
      Authorization: `Bearer ${token}`,
    };
    // after e Last-Event-ID coerentes; o gateway prioriza Last-Event-ID quando presente.
    if (this.lastSeq > 0) headers['Last-Event-ID'] = String(this.lastSeq);

    let res: Response;
    try {
      res = await fetch(this.client.apiUrl(path), {
        method: 'GET',
        headers,
        signal: ctrl.signal,
        cache: 'no-store',
      });
    } catch {
      if (this.abortCtrl === ctrl) this.abortCtrl = null;
      return { kind: 'ended' };
    }
    if (this.closed) {
      try {
        ctrl.abort();
      } catch {
        /* noop */
      }
      return { kind: 'ended' };
    }

    if (res.status === 404) {
      try {
        await res.body?.cancel();
      } catch {
        /* noop */
      }
      if (this.abortCtrl === ctrl) this.abortCtrl = null;
      return { kind: 'not_found' };
    }
    if (!res.ok) {
      const error = await this.client.errorFromResponse(res);
      if (this.abortCtrl === ctrl) this.abortCtrl = null;
      if (error.code === 'unauthorized' || error.code === 'bad_request' || res.status === 401 || res.status === 403 || res.status === 400) {
        return { kind: 'fatal', error };
      }
      return { kind: 'ended' };
    }

    const reader = res.body?.getReader();
    if (!reader) {
      if (this.abortCtrl === ctrl) this.abortCtrl = null;
      return { kind: 'ended' };
    }
    this.hasOpened = true;
    this.attempt = 0;
    this.notFoundSince = 0;
    this.setStatus('open');

    const decoder = new TextDecoder('utf-8');
    const parser = createSSEParser((raw) => this.handleRaw(raw));
    try {
      while (!this.closed && !this.terminal) {
        const { done, value } = await reader.read();
        if (done) break;
        if (value && value.byteLength > 0) parser.feed(decoder.decode(value, { stream: true }));
      }
      if (!this.closed && !this.terminal) {
        const tail = decoder.decode();
        if (tail) parser.feed(tail);
        parser.flush();
      }
    } catch {
      /* conexão caiu no meio: o loop externo reconecta com after */
    } finally {
      if (this.abortCtrl === ctrl) this.abortCtrl = null;
      try {
        void reader.cancel().catch(() => undefined);
      } catch {
        /* noop */
      }
      try {
        ctrl.abort();
      } catch {
        /* noop */
      }
    }
    return this.terminal ? { kind: 'terminal' } : { kind: 'ended' };
  }
}
