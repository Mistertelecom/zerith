/**
 * Modelo da conversa ao vivo: reduz os eventos SSE do turno em "partes"
 * ordenadas (texto, raciocínio, ferramenta, aprovação, pergunta, tarefas,
 * subagente, avisos, uso…). Funções puras — o Chat só troca o estado.
 */

import { formatBytes, formatDuration, formatNumber, truncate } from './format';
import type {
  ApprovalDecision,
  ApprovalEventData,
  QuestionEventData,
  QuestionItem,
  RouteInfo,
  SubagentEventData,
  TaskItem,
  TurnEvent,
  UsageInfo,
} from './types';

export interface PendingApproval {
  id: number;
  tool: string;
  summary: string;
  always: string | null;
  turnId: string;
  receivedAt: number;
}

export interface PendingQuestion {
  id: number;
  questions: QuestionItem[];
  turnId: string;
  receivedAt: number;
}

export type ChatPart =
  | { kind: 'text'; id: string; text: string }
  | { kind: 'reasoning'; id: string; text: string; state: 'streaming' | 'done' }
  | {
      kind: 'tool';
      id: string;
      callId: string;
      name: string;
      args: string;
      status: 'running' | 'ok' | 'error';
      preview?: string;
      progress?: string;
    }
  | { kind: 'notice'; id: string; text: string }
  | { kind: 'compacted'; id: string; before: number; after: number }
  | { kind: 'tasks'; id: string; items: TaskItem[] }
  | { kind: 'subagent'; id: string; subId: string; name: string; state: string; summary?: string; model?: string }
  | { kind: 'skills'; id: string; names: string[] }
  | { kind: 'saved'; id: string; tool: string; beforeBytes: number; afterBytes: number }
  | {
      kind: 'approval';
      id: string;
      approvalId: number;
      tool: string;
      summary: string;
      always: string | null;
      decision?: ApprovalDecision;
      state: 'pending' | 'resolved' | 'expired';
    }
  | {
      kind: 'question';
      id: string;
      questionId: number;
      header?: string;
      questions: QuestionItem[];
      answers?: string[];
      state: 'pending' | 'resolved' | 'expired';
    }
  | { kind: 'steer'; id: string; text: string };

export type LiveStatus = 'streaming' | 'done' | 'failed' | 'cancelled';

export interface LiveTurn {
  turnId: string;
  sessionId: string;
  startedAt: number;
  endedAt?: number;
  durationMs?: number;
  status: LiveStatus;
  parts: ChatPart[];
  step?: number;
  route?: RouteInfo;
  usage?: UsageInfo;
  modelUsed?: string;
  accountId?: string;
  error?: string;
  errorKind?: 'runtime' | 'transport';
  pendingApproval?: PendingApproval;
  pendingQuestion?: PendingQuestion;
  stopReason?: string;
  messageId?: number | null;
  userMessageId?: number | null;
}

let partSeq = 0;
function pid(): string {
  partSeq += 1;
  return `p${partSeq}`;
}

export function createLiveTurn(turnId: string, sessionId: string, at: number = Date.now()): LiveTurn {
  return {
    turnId,
    sessionId,
    startedAt: at,
    status: 'streaming',
    parts: [],
  };
}

/**
 * Estende a última parte se ela for do tipo esperado; caso contrário, ANEXA
 * uma nova parte (nunca substitui a última). É o que garante que
 * raciocínio → ferramenta → raciocínio → texto fiquem na ordem cronológica.
 */
function appendOrExtend<T extends ChatPart['kind']>(
  parts: ChatPart[],
  kind: T,
  extend: (last: Extract<ChatPart, { kind: T }>, prev: ChatPart) => ChatPart,
  create: () => ChatPart,
): ChatPart[] {
  if (parts.length) {
    const last = parts[parts.length - 1];
    if (last.kind === kind) {
      const next = extend(last as Extract<ChatPart, { kind: T }>, last);
      if (next === last) return parts;
      const copy = parts.slice();
      copy[copy.length - 1] = next;
      return copy;
    }
  }
  return [...parts, create()];
}

function markReasoningDone(parts: ChatPart[]): ChatPart[] {
  let changed = false;
  const next = parts.map((p) => {
    if (p.kind === 'reasoning' && p.state === 'streaming') {
      changed = true;
      return { ...p, state: 'done' as const };
    }
    return p;
  });
  return changed ? next : parts;
}

function normalizeQuestions(data: QuestionEventData | any): QuestionItem[] {
  const raw = Array.isArray(data?.questions) ? data.questions : [];
  return raw.map((q: any) => ({
    question: String(q?.question || ''),
    header: q?.header ? String(q.header) : undefined,
    options: Array.isArray(q?.options)
      ? q.options.map((o: any) => ({ label: String(o?.label ?? o ?? ''), description: o?.description ? String(o.description) : undefined }))
      : [],
    multiSelect: Boolean(q?.multiSelect),
  }));
}

function expirePendingParts(parts: ChatPart[]): ChatPart[] {
  let changed = false;
  const next = parts.map((p) => {
    if (p.kind === 'approval' && p.state === 'pending') {
      changed = true;
      return { ...p, state: 'expired' as const };
    }
    if (p.kind === 'question' && p.state === 'pending') {
      changed = true;
      return { ...p, state: 'expired' as const };
    }
    return p;
  });
  return changed ? next : parts;
}

function findToolIndex(parts: ChatPart[], callId: string | undefined, name?: string): number {
  if (callId) {
    for (let i = parts.length - 1; i >= 0; i -= 1) {
      const p = parts[i];
      if (p.kind === 'tool' && p.callId === callId) return i;
    }
  }
  for (let i = parts.length - 1; i >= 0; i -= 1) {
    const p = parts[i];
    if (p.kind === 'tool' && p.status === 'running' && (!name || p.name === name)) return i;
  }
  return -1;
}

/** Aplica um evento do turno ao estado, de forma imutável. */
export function applyTurnEvent(live: LiveTurn, ev: TurnEvent): LiveTurn {
  if (live.status !== 'streaming') return live;
  const type = ev.type;
  const data: any = ev.data || {};
  switch (type) {
    case 'step': {
      return { ...live, step: Number(data.n) || live.step };
    }
    case 'reasoning': {
      const text = typeof data.text === 'string' ? data.text : '';
      if (!text) return live;
      return {
        ...live,
        parts: appendOrExtend(
          live.parts,
          'reasoning',
          (last) => (last.state === 'streaming' ? { ...last, text: last.text + text } : last),
          () => ({ kind: 'reasoning', id: pid(), text, state: 'streaming' }),
        ),
      };
    }
    case 'delta': {
      const text = typeof data.text === 'string' ? data.text : '';
      if (!text) return live;
      const parts = markReasoningDone(live.parts);
      return {
        ...live,
        parts: appendOrExtend(
          parts,
          'text',
          (last) => ({ ...last, text: last.text + text }),
          () => ({ kind: 'text', id: pid(), text }),
        ),
      };
    }
    case 'tool_call': {
      const callId = String(data.id ?? `call-${pid()}`);
      const name = String(data.name || 'tool');
      const args = typeof data.args === 'string' ? data.args : JSON.stringify(data.args ?? {}, null, 2);
      const exists = live.parts.some((p) => p.kind === 'tool' && p.callId === callId);
      if (exists) {
        return {
          ...live,
          parts: live.parts.map((p) => (p.kind === 'tool' && p.callId === callId ? { ...p, name, args, status: 'running' as const } : p)),
        };
      }
      return {
        ...live,
        parts: [...markReasoningDone(live.parts), { kind: 'tool', id: pid(), callId, name, args, status: 'running', progress: '' }],
      };
    }
    case 'tool_progress': {
      const callId = data.toolCallId ? String(data.toolCallId) : undefined;
      const chunk = typeof data.chunk === 'string' ? data.chunk : '';
      if (!chunk) return live;
      const idx = findToolIndex(live.parts, callId, data.tool ? String(data.tool) : undefined);
      if (idx === -1) {
        // progresso sem tool_call correspondente: cria um card em andamento
        return {
          ...live,
          parts: [
            ...live.parts,
            { kind: 'tool', id: pid(), callId: callId || `call-${pid()}`, name: String(data.tool || 'tool'), args: '', status: 'running', progress: chunk },
          ],
        };
      }
      const parts = live.parts.slice();
      const tool = parts[idx] as Extract<ChatPart, { kind: 'tool' }>;
      parts[idx] = { ...tool, progress: (tool.progress || '') + chunk };
      return { ...live, parts };
    }
    case 'tool_result': {
      const callId = data.id ? String(data.id) : undefined;
      const name = String(data.name || 'tool');
      const ok = data.ok !== false;
      const preview = typeof data.preview === 'string' ? data.preview : data.preview != null ? String(data.preview) : '';
      const idx = findToolIndex(live.parts, callId, name);
      if (idx === -1) {
        return {
          ...live,
          parts: [
            ...live.parts,
            { kind: 'tool', id: pid(), callId: callId || `call-${pid()}`, name, args: '', status: ok ? 'ok' : 'error', preview },
          ],
        };
      }
      const parts = live.parts.slice();
      const tool = parts[idx] as Extract<ChatPart, { kind: 'tool' }>;
      parts[idx] = { ...tool, status: ok ? 'ok' : 'error', preview };
      return { ...live, parts };
    }
    case 'approval': {
      const payload = data as ApprovalEventData;
      const approvalId = Number(payload.id);
      const always = typeof payload.always === 'string' && payload.always ? payload.always : null;
      const part: ChatPart = {
        kind: 'approval',
        id: pid(),
        approvalId,
        tool: String(payload.tool || 'tool'),
        summary: String(payload.summary || ''),
        always,
        state: 'pending',
      };
      return {
        ...live,
        parts: [...markReasoningDone(live.parts), part],
        pendingApproval: {
          id: approvalId,
          tool: part.tool,
          summary: part.summary,
          always,
          turnId: live.turnId,
          receivedAt: Date.now(),
        },
      };
    }
    case 'question': {
      const payload = data as QuestionEventData;
      const questionId = Number(payload.id);
      const questions = normalizeQuestions(payload);
      const part: ChatPart = {
        kind: 'question',
        id: pid(),
        questionId,
        header: questions[0]?.header,
        questions,
        state: 'pending',
      };
      return {
        ...live,
        parts: [...markReasoningDone(live.parts), part],
        pendingQuestion: { id: questionId, questions, turnId: live.turnId, receivedAt: Date.now() },
      };
    }
    case 'notice': {
      const text = String(data.text ?? '').trim();
      if (!text) return live;
      return { ...live, parts: [...markReasoningDone(live.parts), { kind: 'notice', id: pid(), text }] };
    }
    case 'compacted': {
      return {
        ...live,
        parts: [...live.parts, { kind: 'compacted', id: pid(), before: Number(data.before) || 0, after: Number(data.after) || 0 }],
      };
    }
    case 'tasks': {
      const items: TaskItem[] = Array.isArray(data.items)
        ? data.items.map((it: any, i: number) => ({
            id: String(it?.id ?? `task-${i}`),
            sessionId: it?.sessionId,
            subject: String(it?.subject || it?.title || 'Tarefa'),
            description: it?.description ? String(it.description) : undefined,
            // A failed or skipped step is stored as completed, with the
            // outcome at the start of the description.
            status: /^\[(failed|skipped)\]/.exec(String(it?.description ?? ''))?.[1] ?? (it?.status ? String(it.status) : 'pending'),
            blocks: Array.isArray(it?.blocks) ? it.blocks : undefined,
            blockedBy: Array.isArray(it?.blockedBy) ? it.blockedBy : undefined,
            createdAt: it?.createdAt,
            updatedAt: it?.updatedAt,
          }))
        : [];
      const existingIdx = live.parts.findIndex((p) => p.kind === 'tasks');
      if (existingIdx !== -1) {
        const parts = live.parts.slice();
        parts[existingIdx] = { kind: 'tasks', id: parts[existingIdx].id, items };
        return { ...live, parts };
      }
      return { ...live, parts: [...live.parts, { kind: 'tasks', id: pid(), items }] };
    }
    case 'subagent': {
      const payload = data as SubagentEventData;
      const subId = String(payload.id ?? pid());
      const existing = live.parts.find((p) => p.kind === 'subagent' && p.subId === subId) as
        | Extract<ChatPart, { kind: 'subagent' }>
        | undefined;
      const next: ChatPart = {
        kind: 'subagent',
        id: existing?.id || pid(),
        subId,
        name: String(payload.name || existing?.name || 'subagente'),
        state: String(payload.state || existing?.state || 'running'),
        summary: payload.summary ?? existing?.summary,
        model: payload.model ?? existing?.model,
      };
      if (existing) {
        return { ...live, parts: live.parts.map((p) => (p === existing ? next : p)) };
      }
      return { ...live, parts: [...live.parts, next] };
    }
    case 'subagent_change': {
      // mudança incremental repassada do runtime: anexa ao resumo do subagente, se houver
      const id = data.id ? String(data.id) : '';
      const change = typeof data.change === 'string' ? data.change : '';
      if (!id || !change) return live;
      let changed = false;
      const parts = live.parts.map((p) => {
        if (p.kind === 'subagent' && p.subId === id) {
          changed = true;
          const summary = (p.summary ? `${p.summary} ` : '') + truncate(change.replace(/\s+/g, ' '), 140);
          return { ...p, summary };
        }
        return p;
      });
      return changed ? { ...live, parts } : live;
    }
    case 'route': {
      return {
        ...live,
        route: {
          accountId: data.accountId ? String(data.accountId) : undefined,
          provider: data.provider ? String(data.provider) : undefined,
          model: data.model ? String(data.model) : undefined,
          attempts: typeof data.attempts === 'number' ? data.attempts : undefined,
        },
      };
    }
    case 'token_saved': {
      return {
        ...live,
        parts: [
          ...live.parts,
          {
            kind: 'saved',
            id: pid(),
            tool: String(data.tool || 'ferramenta'),
            beforeBytes: Number(data.beforeBytes) || 0,
            afterBytes: Number(data.afterBytes) || 0,
          },
        ],
      };
    }
    case 'steered': {
      const text = String(data.text ?? '').trim();
      if (!text) return live;
      return { ...live, parts: [...live.parts, { kind: 'steer', id: pid(), text }] };
    }
    case 'skills_loaded': {
      const names: string[] = Array.isArray(data.names) ? data.names.map(String).filter(Boolean) : [];
      if (!names.length) return live;
      return { ...live, parts: [...live.parts, { kind: 'skills', id: pid(), names }] };
    }
    case 'usage': {
      return { ...live, usage: { ...(live.usage || {}), ...data } };
    }
    case 'done': {
      const now = Date.now();
      let parts = markReasoningDone(live.parts);
      const finalText = typeof data.text === 'string' ? data.text : '';
      const accumulated = parts
        .filter((p): p is Extract<ChatPart, { kind: 'text' }> => p.kind === 'text')
        .map((p) => p.text)
        .join('');
      if (finalText && finalText !== accumulated) {
        // perda de deltas ou texto final consolidado: substitui os blocos de texto
        parts = parts.filter((p) => p.kind !== 'text');
        parts = [...parts, { kind: 'text', id: pid(), text: finalText }];
      }
      const usage: UsageInfo = { ...(live.usage || {}) };
      if (typeof data.promptTokens === 'number') usage.input = data.promptTokens;
      else if (typeof data.input === 'number') usage.input = data.input;
      if (typeof data.completionTokens === 'number') usage.output = data.completionTokens;
      if (typeof data.cacheReadTokens === 'number') usage.cacheRead = data.cacheReadTokens;
      if (typeof data.cacheWriteTokens === 'number') usage.cacheWrite = data.cacheWriteTokens;
      return {
        ...live,
        parts: expirePendingParts(parts),
        status: 'done',
        endedAt: now,
        durationMs: Math.max(0, now - live.startedAt),
        usage,
        modelUsed: data.modelUsed ? String(data.modelUsed) : live.modelUsed,
        accountId: data.accountId ? String(data.accountId) : live.accountId,
        stopReason: data.stopReason ? String(data.stopReason) : undefined,
        messageId: typeof data.messageId === 'number' ? data.messageId : null,
        userMessageId: typeof data.userMessageId === 'number' ? data.userMessageId : null,
        pendingApproval: undefined,
        pendingQuestion: undefined,
        error: undefined,
      };
    }
    case 'failed': {
      const now = Date.now();
      return {
        ...live,
        parts: expirePendingParts(markReasoningDone(live.parts)),
        status: 'failed',
        endedAt: now,
        durationMs: Math.max(0, now - live.startedAt),
        error: String(data.message || 'O turno falhou.'),
        errorKind: 'runtime',
        pendingApproval: undefined,
        pendingQuestion: undefined,
      };
    }
    case 'cancelled': {
      const now = Date.now();
      return {
        ...live,
        parts: expirePendingParts(markReasoningDone(live.parts)),
        status: 'cancelled',
        endedAt: now,
        durationMs: Math.max(0, now - live.startedAt),
        pendingApproval: undefined,
        pendingQuestion: undefined,
      };
    }
    default:
      return live;
  }
}

/** Resolve a aprovação localmente (após o gateway confirmar). */
export function resolveApproval(live: LiveTurn, approvalId: number, decision: ApprovalDecision): LiveTurn {
  return {
    ...live,
    parts: live.parts.map((p) =>
      p.kind === 'approval' && p.approvalId === approvalId
        ? { ...p, state: 'resolved' as const, decision }
        : p,
    ),
    pendingApproval: live.pendingApproval && live.pendingApproval.id === approvalId ? undefined : live.pendingApproval,
  };
}

export function expireApproval(live: LiveTurn, approvalId: number): LiveTurn {
  return {
    ...live,
    parts: live.parts.map((p) =>
      p.kind === 'approval' && p.approvalId === approvalId ? { ...p, state: 'expired' as const } : p,
    ),
    pendingApproval: live.pendingApproval && live.pendingApproval.id === approvalId ? undefined : live.pendingApproval,
  };
}

export function resolveQuestion(live: LiveTurn, questionId: number, answers: string[]): LiveTurn {
  return {
    ...live,
    parts: live.parts.map((p) =>
      p.kind === 'question' && p.questionId === questionId ? { ...p, state: 'resolved' as const, answers } : p,
    ),
    pendingQuestion: live.pendingQuestion && live.pendingQuestion.id === questionId ? undefined : live.pendingQuestion,
  };
}

export function expireQuestion(live: LiveTurn, questionId: number): LiveTurn {
  return {
    ...live,
    parts: live.parts.map((p) =>
      p.kind === 'question' && p.questionId === questionId ? { ...p, state: 'expired' as const } : p,
    ),
    pendingQuestion: live.pendingQuestion && live.pendingQuestion.id === questionId ? undefined : live.pendingQuestion,
  };
}

/** Falha de transporte/reconexão que impediu acompanhar o turno. */
export function failTransport(live: LiveTurn, message: string): LiveTurn {
  const now = Date.now();
  return {
    ...live,
    parts: expirePendingParts(markReasoningDone(live.parts)),
    status: 'failed',
    error: message,
    errorKind: 'transport',
    endedAt: now,
    durationMs: Math.max(0, now - live.startedAt),
    pendingApproval: undefined,
    pendingQuestion: undefined,
  };
}

// ── Helpers de apresentação ─────────────────────────────────────────────────

export interface ToolVisual {
  label: string;
  icon: 'terminal' | 'file' | 'edit' | 'search' | 'globe' | 'list' | 'bot' | 'wrench' | 'db' | 'network';
  tone: 'sapphire' | 'violet' | 'green' | 'amber' | 'cyan';
}

const TOOL_VISUALS: Array<{ re: RegExp; visual: ToolVisual }> = [
  { re: /^(net_connect|terminal_open)$/i, visual: { label: 'Conectou', icon: 'network', tone: 'sapphire' } },
  { re: /^(terminal_\w+|remote_shell)$/i, visual: { label: 'Terminal', icon: 'terminal', tone: 'sapphire' } },
  { re: /^net_\w+$/i, visual: { label: 'Diagnóstico de rede', icon: 'network', tone: 'amber' } },
  { re: /^(ssh_exec|ssh|remote_exec|shell|bash|terminal|exec|run_command|run)$/i, visual: { label: 'Terminal', icon: 'terminal', tone: 'sapphire' } },
  { re: /^(apply_patch|edit|edit_file|str_replace|replace|patch|write|write_file|create_file)$/i, visual: { label: 'Editou arquivo', icon: 'edit', tone: 'violet' } },
  { re: /^(read|read_file|cat|view|open_file|open)$/i, visual: { label: 'Leu arquivo', icon: 'file', tone: 'cyan' } },
  { re: /^(grep|search|find|search_code|rg|glob|list_files|ls)$/i, visual: { label: 'Buscou no código', icon: 'search', tone: 'cyan' } },
  { re: /^(web|web_fetch|fetch|http|http_get|browser|web_search)$/i, visual: { label: 'Consultou a web', icon: 'globe', tone: 'green' } },
  { re: /^(zabbix|zabbix_query|query|sql|db|database|prometheus|metric|metrics)$/i, visual: { label: 'Consultou monitoramento', icon: 'db', tone: 'amber' } },
  { re: /^(ask_user|question|todo|todo_write|tasks|plan)$/i, visual: { label: 'Organizou tarefas', icon: 'list', tone: 'violet' } },
  { re: /^(subagent|agent|delegate|task_agent|spawn_agent)$/i, visual: { label: 'Acionou subagente', icon: 'bot', tone: 'violet' } },
  { re: /^(network|bgp|snmp|ping|traceroute|dns)$/i, visual: { label: 'Diagnóstico de rede', icon: 'network', tone: 'amber' } },
];

export function toolVisual(name: string): ToolVisual {
  const clean = (name || '').trim();
  const found = TOOL_VISUALS.find((t) => t.re.test(clean));
  if (found) return found.visual;
  if (/exec|shell|bash|run|cmd/i.test(clean)) return { label: 'Terminal', icon: 'terminal', tone: 'sapphire' };
  if (/edit|patch|write|apply/i.test(clean)) return { label: 'Editou arquivo', icon: 'edit', tone: 'violet' };
  if (/read|cat|file/i.test(clean)) return { label: 'Leu arquivo', icon: 'file', tone: 'cyan' };
  return { label: clean ? clean.replace(/[_-]+/g, ' ') : 'Ferramenta', icon: 'wrench', tone: 'sapphire' };
}

/** Rótulo amigável para o nome da ferramenta em aprovações. */
export function approvalToolLabel(tool: string): string {
  const t = (tool || '').toLowerCase();
  if (/ssh|exec|shell|bash|terminal|cmd|run/.test(t)) return 'Executar comando';
  if (/edit|patch|write|apply|str_replace/.test(t)) return 'Editar arquivo';
  if (/delete|remove|rm\b/.test(t)) return 'Remover arquivo';
  if (/web|fetch|http|browser/.test(t)) return 'Acessar a internet';
  if (/read|cat|file/.test(t)) return 'Ler arquivo';
  return tool || 'Ação do agente';
}

export interface ApprovalRisk {
  tone: 'warn' | 'info';
  title: string;
  detail: string;
}

export function approvalRisk(tool: string, always: string | null): ApprovalRisk {
  const t = (tool || '').toLowerCase();
  if (/ssh|exec|shell|bash|terminal|cmd|run/.test(t)) {
    return {
      tone: 'warn',
      title: 'Executa um comando no seu computador',
      detail: always
        ? 'Pode alterar serviços, arquivos ou configurações. Revise o comando antes de permitir.'
        : 'Pode alterar serviços, arquivos ou configurações. Revise o comando antes de permitir.',
    };
  }
  if (/edit|patch|write|apply|str_replace/.test(t)) {
    return {
      tone: 'warn',
      title: 'Altera arquivos do seu projeto',
      detail: 'As mudanças ficam no workspace e podem ser revertidas pelo Git.',
    };
  }
  if (/delete|remove/.test(t)) {
    return { tone: 'warn', title: 'Pode remover arquivos', detail: 'Verifique o caminho com atenção antes de permitir.' };
  }
  if (/web|fetch|http|browser/.test(t)) {
    return { tone: 'info', title: 'Acessa a internet', detail: 'O conteúdo acessado será enviado ao modelo para análise.' };
  }
  return { tone: 'info', title: 'O agente quer executar uma ação', detail: 'Revise o resumo abaixo antes de decidir.' };
}

/** Rótulo do escopo "sempre" (campo `always` do evento approval). */
export function alwaysScopeLabel(always: string | null): string {
  if (!always) return 'Permitir sempre neste projeto';
  const key = always.toLowerCase();
  if (/network|rede/.test(key)) return 'Permitir sempre neste projeto · mudanças de rede';
  if (/workspace|write|edit|arquivo/.test(key)) return 'Permitir sempre neste projeto · escrita no workspace';
  if (/lab|olt/.test(key)) return 'Permitir sempre neste projeto · laboratório OLT';
  if (always.length > 28) return 'Permitir sempre neste projeto';
  return `Permitir sempre neste projeto · ${always}`;
}

/** Resumo curto do comando/arquivo para o cabeçalho do card de ferramenta. */
export function summarizeToolArgs(name: string, argsRaw: string): string {
  const raw = (argsRaw || '').trim();
  let obj: Record<string, any> | null = null;
  if (raw) {
    try {
      const parsed = JSON.parse(raw);
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) obj = parsed as Record<string, any>;
    } catch {
      obj = null;
    }
  }
  if (!obj) {
    return truncate(raw.replace(/\s+/g, ' '), 76) || name;
  }
  const pick = (...keys: string[]): string | undefined => {
    for (const k of keys) {
      const v = obj?.[k];
      if (typeof v === 'string' && v.trim()) return v;
      if (Array.isArray(v) && v.length) return v.join(' ');
      if (typeof v === 'number') return String(v);
    }
    return undefined;
  };
  const host = pick('host', 'hostname', 'server', 'target');
  const command = pick('command', 'cmd', 'script', 'query');
  const path = pick('path', 'file', 'file_path', 'filepath', 'filename');
  const pattern = pick('pattern', 'query', 'search', 'term');
  const url = pick('url', 'uri', 'endpoint');
  const summary = pick('summary', 'description');
  const base = name.toLowerCase();
  if (command) {
    const oneLine = command.replace(/\s+/g, ' ').trim();
    return truncate(host ? `${host}: ${oneLine}` : oneLine, 82);
  }
  if (path) {
    if (host) return truncate(`${host}: ${path}`, 82);
    return truncate(path, 82);
  }
  if (pattern) return truncate(pattern, 82);
  if (url) return truncate(url.replace(/^https?:\/\//, ''), 82);
  if (summary) return truncate(summary, 82);
  if (/bgp|ssh/.test(base) && host) return truncate(host, 82);
  const first = Object.entries(obj).find(([, v]) => typeof v === 'string' && v.trim());
  if (first) return truncate(String(first[1]).replace(/\s+/g, ' '), 82);
  return truncate(raw.replace(/\s+/g, ' '), 76) || name;
}

/** A call's arguments as name and value, for a person to read. */
export function argLines(argsRaw: string): [string, string][] {
  const raw = (argsRaw || '').trim();
  if (!raw) return [];
  try {
    const v: unknown = JSON.parse(raw);
    if (v && typeof v === 'object' && !Array.isArray(v)) {
      return Object.entries(v).map(([k, x]) => [k.replace(/_/g, ' '), typeof x === 'string' ? x : JSON.stringify(x)]);
    }
  } catch {
    // Still arriving, or not JSON: shown as it came.
  }
  return [['conteúdo', raw]];
}

export type TaskVisualState = 'done' | 'active' | 'pending' | 'cancelled' | 'failed';

export function taskVisualState(status?: string | null): TaskVisualState {
  const s = (status || '').toLowerCase();
  if (/complet|done|finished|success/.test(s)) return 'done';
  if (/progress|active|running|doing|started/.test(s)) return 'active';
  if (/cancel|skip/.test(s)) return 'cancelled';
  if (/fail|error|blocked/.test(s)) return 'failed';
  return 'pending';
}

export function tasksProgress(items: TaskItem[]): { done: number; total: number } {
  const done = items.filter((it) => taskVisualState(it.status) === 'done').length;
  return { done, total: items.length };
}

export function subagentStateLabel(state: string): { label: string; tone: 'sapphire' | 'green' | 'amber' | 'red' | 'neutral' } {
  const s = (state || '').toLowerCase();
  if (/running|active|working|started/.test(s)) return { label: 'Trabalhando', tone: 'sapphire' };
  if (/done|complete|success|finished/.test(s)) return { label: 'Concluído', tone: 'green' };
  if (/limited|limit/.test(s)) return { label: 'Limite atingido', tone: 'amber' };
  if (/fail|error/.test(s)) return { label: 'Falhou', tone: 'red' };
  if (/cancel/.test(s)) return { label: 'Cancelado', tone: 'neutral' };
  return { label: state || 'Em andamento', tone: 'neutral' };
}

export interface MetaChip {
  text: string;
}

/** Modelo e duração; tokens e contexto ficam em "Informações da conversa". */
export function buildMetaLine(opts: { modelLabel?: string | null; durationMs?: number | null }): string[] {
  const bits: string[] = [];
  const label = opts.modelLabel;
  if (label) bits.push(label);
  if (typeof opts.durationMs === 'number' && opts.durationMs > 0) bits.push(formatDuration(opts.durationMs));
  return bits;
}

export function savedSummary(tool: string, beforeBytes: number, afterBytes: number): string {
  const saved = Math.max(0, beforeBytes - afterBytes);
  return `${formatBytes(saved)} economizados em ${tool}`;
}

/** Texto do status ao vivo no cabeçalho do chat. */
export function liveActivityLabel(live: LiveTurn): string {
  if (live.pendingApproval) return 'Aguardando sua aprovação';
  if (live.pendingQuestion) return 'Aguardando sua resposta';
  if (live.status === 'done') return 'Resposta concluída';
  if (live.status === 'failed') return live.errorKind === 'transport' ? 'Conexão interrompida' : 'O turno falhou';
  if (live.status === 'cancelled') return 'Resposta interrompida';
  const last = live.parts[live.parts.length - 1];
  if (last?.kind === 'tool' && last.status === 'running') {
    return live.step && live.step > 1 ? 'Executando ferramenta…' : 'Executando ferramenta…';
  }
  if (last?.kind === 'tool') return last.status === 'error' ? 'Analisando a falha…' : 'Analisando o resultado…';
  if (last?.kind === 'reasoning' && last.state === 'streaming') return 'Pensando…';
  if (last?.kind === 'reasoning') return 'Organizando os próximos passos…';
  if (last?.kind === 'text') return 'Escrevendo resposta…';
  if (last?.kind === 'subagent') return /running|active/i.test(last.state) ? 'Subagente trabalhando…' : 'Consolidando resultados…';
  if (last?.kind === 'tasks') return 'Atualizando tarefas…';
  if (last?.kind === 'notice') return 'Continuando…';
  if (last?.kind === 'skills') return 'Preparando o próximo passo…';
  if (!live.parts.length) return 'Iniciando raciocínio…';
  return live.step && live.step > 1 ? 'Continuando…' : 'Trabalhando…';
}
