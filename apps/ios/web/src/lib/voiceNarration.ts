/**
 * Narração operacional determinística do Modo de Voz.
 *
 * O Gemini Live é ótimo para conversa, mas péssimo como gerador de status
 * genérico: pedir "diga algo curto" a cada 15s sem fato novo vira "estou
 * aguardando a OLT" repetido. Este módulo transforma eventos REAIS do turno
 * (tool_call/tool_progress/tool_result/tasks) em marcos curtos, com:
 * - dedupe por texto + chave semântica;
 * - cooldown e prioridade;
 * - TTL (marco atrasado é descartado, não falado fora de contexto);
 * - silêncio quando não há novidade;
 * - redação de segredos (senha/token/comando cru nunca vão para a fala).
 *
 * Puro (sem DOM/window) para rodar em testes com relógio falso.
 */

export type VoiceNarrationMode = 'balanced' | 'quiet' | 'detailed';

export type VoiceMilestoneKind = 'phase' | 'progress' | 'wait' | 'blocker' | 'steer';

export interface VoiceMilestone {
  id: string;
  kind: VoiceMilestoneKind;
  priority: number;
  text: string;
  visualStatus: string;
  key: string;
  createdAt: number;
  ttlMs: number;
  /** false = atualiza legenda/status sem pedir fala ao Live (ex.: card de aprovação já fala). */
  speak: boolean;
}

export interface NarrationSnapshot {
  actionLabel: string;
  target: string;
  elapsedMs: number;
  waiting: boolean;
  waitingSeconds: number;
  pendingApproval: boolean;
  checkIns: number;
  lastText: string;
}

export interface ToolInsight {
  actionLabel: string;
  target: string;
  text: string;
  visualStatus: string;
  key: string;
  toolLabel: string;
}

interface PendingDue {
  milestone: VoiceMilestone;
  dueAt: number;
  expiresAt: number;
}

/** Long enough that silence starts to feel like a failure. */
const STILL_WORKING_MS = 45_000;

const SECRET_WORD_RE = /(senha|password|passwd|passcode|token|secret|segredo|api[_-]?key|chave|authorization|bearer|cookie|credential)/i;
const WAIT_CHUNK_RE = /(executando h[aá]\s+\d+|sem nova sa[ií]da|aguardando|waiting|timed? ?out|timeout|tentando novamente|retrying|conectando|connecting|sem resposta)/i;
const APPROVAL_TARGET_RE = /\b(ONT|ONU|OLT|CTO|MikroTik|Huawei|ZTE|Fiberhome|Parks|porta|cliente)\b(?:[\s:#-]+([A-Za-z0-9À-ÿ_.-]{1,32}))?/gi;

export function normalizeSpeech(text: string): string {
  return text
    .toLowerCase()
    .normalize('NFD')
    .replace(/[\u0300-\u036f]/g, '')
    .replace(/[^a-z0-9]+/g, '')
    .trim();
}

/** Remove segredos/ruído e limita o texto que pode ir para voz ou legenda. */
export function sanitizeSpeechText(raw: string, maxLen = 140): string {
  let s = String(raw || '')
    .replace(/```[\s\S]*?```/g, ' ')
    .replace(/https?:\/\/\S+/gi, ' ')
    .replace(/\b(password|senha|passwd|token|secret|segredo|api[_-]?key|authorization|bearer)\b\s*[:=]\s*\S+/gi, ' ')
    .replace(/\s+/g, ' ')
    .trim();
  if (SECRET_WORD_RE.test(s)) {
    // Frases que mencionam credenciais são genéricas por segurança.
    return '';
  }
  // Pontuação final simples e nunca aspas que quebrem o cue do Live.
  s = s.replace(/["“”]/g, '').replace(/\s+([,.;!?])/g, '$1');
  if (s.length > maxLen) s = `${s.slice(0, Math.max(1, maxLen - 1)).trimEnd()}…`;
  return s;
}

function cleanLabel(raw: unknown, maxLen = 48): string {
  if (typeof raw !== 'string') return '';
  const trimmed = raw.replace(/[\r\n\t]+/g, ' ').replace(/\s+/g, ' ').trim();
  if (!trimmed || trimmed.length > 140 || SECRET_WORD_RE.test(trimmed)) return '';
  return trimmed.length > maxLen ? trimmed.slice(0, maxLen).trimEnd() : trimmed;
}

function parseArgs(raw: unknown): Record<string, unknown> {
  if (raw && typeof raw === 'object' && !Array.isArray(raw)) return raw as Record<string, unknown>;
  if (typeof raw !== 'string' || !raw.trim()) return {};
  try {
    const parsed = JSON.parse(raw);
    return parsed && typeof parsed === 'object' && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : {};
  } catch {
    return {};
  }
}

function pick(args: Record<string, unknown>, keys: string[]): string {
  for (const key of keys) {
    const value = args[key];
    if (typeof value === 'string') {
      const clean = cleanLabel(value);
      if (clean) return clean;
    }
  }
  return '';
}

/** Texto bruto (ex.: comando shell) usado só para extrair alvo; nunca vai para fala. */
function rawText(args: Record<string, unknown>, keys: string[], maxLen = 2000): string {
  for (const key of keys) {
    const value = args[key];
    if (typeof value === 'string' && value.trim()) return value.slice(0, maxLen);
  }
  return '';
}

function basename(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] || path;
}

function hostLabel(url: string): string {
  const clean = cleanLabel(url, 120);
  if (!clean) return '';
  try {
    const withScheme = /^[a-z][a-z0-9+.-]*:\/\//i.test(clean) ? clean : `https://${clean}`;
    const u = new URL(withScheme);
    return cleanLabel(u.hostname.replace(/^www\./i, ''), 40);
  } catch {
    return '';
  }
}

function capitalize(text: string): string {
  const t = text.trim();
  if (!t) return '';
  return t.charAt(0).toUpperCase() + t.slice(1);
}

function prettyToolLabel(name: string): string {
  const n = String(name || '').trim();
  if (!n) return 'Ferramenta';
  const low = n.toLowerCase();
  if (/net_connect|ssh|olt|mikrotik/.test(low)) return 'Equipamento';
  if (/browser|desktop/.test(low)) return 'Tela/Navegador';
  if (/read_file/.test(low)) return 'Ler arquivo';
  if (/edit|write|patch/.test(low)) return 'Editar arquivo';
  if (/shell|terminal/.test(low)) return 'Terminal';
  if (/memory/.test(low)) return 'Memória';
  if (/task_/.test(low)) return 'Tarefa';
  const human = low.replace(/[_-]+/g, ' ').replace(/\s+/g, ' ').trim();
  return cleanLabel(human, 26) || 'Ferramenta';
}

/** Traduz nome+argumentos de ferramenta em uma frase curta, útil e sem segredos. */
export function describeToolCall(name: string, rawArgs: unknown): ToolInsight | null {
  const tool = String(name || '').trim();
  const low = tool.toLowerCase();
  const args = parseArgs(rawArgs);
  // Eventos de checklist já chegam como `tasks`; não narra a ferramenta crua.
  if (/^task_(plan|create|update|list|get)/.test(low)) return null;

  let actionLabel = '';
  let target = '';
  let text = '';
  let toolLabel = prettyToolLabel(tool);
  let keyBase = low || 'tool';

  if (/net_connect|olt|mikrotik/.test(low)) {
    target = pick(args, ['device', 'target', 'host', 'client', 'name', 'site']);
    actionLabel = target ? `conectando a ${target}` : 'conectando ao equipamento';
    text = `Conectando ${target ? `a ${target}` : 'ao equipamento'}.`;
    toolLabel = 'Equipamento';
    keyBase = `connect:${target || 'equipamento'}`;
  } else if (/browser|open_url|navigate/.test(low)) {
    const url = pick(args, ['url', 'href', 'site']);
    const query = pick(args, ['query', 'q', 'search', 'text']);
    const host = url ? hostLabel(url) : '';
    if (host) {
      target = host;
      actionLabel = `abrindo ${host} no navegador`;
      text = `Abrindo ${host} no navegador.`;
      keyBase = `browser:open:${host}`;
    } else if (query) {
      target = query;
      actionLabel = `pesquisando ${query} no navegador`;
      text = `Pesquisando ${query} no navegador.`;
      keyBase = `browser:search:${query}`;
    } else {
      actionLabel = 'abrindo o navegador';
      text = 'Abrindo o navegador.';
      keyBase = 'browser:open';
    }
    toolLabel = 'Navegador';
  } else if (/desktop_inspect/.test(low)) {
    actionLabel = 'inspecionando a tela do PC';
    text = 'Inspecionando a tela do PC.';
    toolLabel = 'Tela do PC';
    keyBase = 'desktop:inspect';
  } else if (/read_file|cat_file/.test(low)) {
    const path = pick(args, ['path', 'file', 'filename']);
    target = path ? basename(path) : '';
    actionLabel = target ? `lendo ${target}` : 'lendo o arquivo';
    text = `Lendo ${target || 'o arquivo'}.`;
    toolLabel = 'Ler arquivo';
    keyBase = `read:${target || 'arquivo'}`;
  } else if (/edit_file|write_file|apply_patch|patch_file/.test(low)) {
    const path = pick(args, ['path', 'file', 'filename']);
    target = path ? basename(path) : '';
    actionLabel = target ? `alterando ${target}` : 'aplicando a alteração';
    text = `Aplicando a alteração${target ? ` em ${target}` : ''}.`;
    toolLabel = 'Editar arquivo';
    keyBase = `edit:${target || 'arquivo'}`;
  } else if (/shell|terminal|run_command|exec_command/.test(low)) {
    const command = rawText(args, ['command', 'cmd', 'script']);
    const lowCmd = command.toLowerCase();
    const sshMatch = command.match(/\b(?:ssh|telnet)\s+(?:[^@\s]+@)?([A-Za-z0-9_.:-]+)/i);
    if (/ssh|telnet|olt|parks|netmiko|telnetlib|routeros|mikrotik/.test(lowCmd)) {
      target = sshMatch ? cleanLabel(sshMatch[1]) : '';
      actionLabel = target ? `consultando ${target}` : 'consultando o equipamento';
      text = `Consultando ${target || 'o equipamento'}.`;
      keyBase = `shell:net:${target || 'equipamento'}`;
    } else if (/\b(ping|traceroute|tracert|dig|nslookup)\b/.test(lowCmd)) {
      const hostM = command.match(/\b(?:ping|traceroute|tracert|dig|nslookup)\s+(?:-\S+\s+)*([A-Za-z0-9_.-]+)/i);
      target = hostM ? cleanLabel(hostM[1]) : '';
      actionLabel = 'testando a conectividade';
      text = `Testando a conectividade${target ? ` com ${target}` : ''}.`;
      keyBase = `shell:netcheck:${target || 'rede'}`;
    } else if (/\b(cargo|npm|pnpm|yarn|pytest|go test|make|git)\b/.test(lowCmd)) {
      actionLabel = 'executando a verificação no PC';
      text = 'Executando a verificação no PC.';
      keyBase = 'shell:verify';
    } else {
      actionLabel = 'executando o comando no PC';
      text = 'Executando o comando no PC.';
      keyBase = 'shell:run';
    }
    toolLabel = 'Terminal';
  } else if (/memory|recall/.test(low)) {
    actionLabel = 'consultando a memória';
    text = 'Consultando a memória.';
    toolLabel = 'Memória';
    keyBase = 'memory';
  } else {
    const label = toolLabel === 'Ferramenta' ? 'a ferramenta' : toolLabel.toLowerCase();
    actionLabel = `executando ${label} no PC`;
    text = `Executando ${label} no PC.`;
    keyBase = `tool:${low || 'generic'}`;
  }

  const cleanText = sanitizeSpeechText(text, 120);
  if (!cleanText) {
    actionLabel = 'executando a tarefa no PC';
    text = 'Executando a tarefa no PC.';
    keyBase = 'tool:generic';
  } else {
    text = cleanText;
  }
  return {
    actionLabel,
    target,
    text: capitalize(text),
    visualStatus: capitalize(text.replace(/\.$/, '')),
    key: keyBase,
    toolLabel,
  };
}

function approvalTarget(summary: string): string {
  const clean = cleanLabel(summary, 160);
  if (!clean) return '';
  let best = '';
  let bestScore = -1;
  for (const m of clean.matchAll(APPROVAL_TARGET_RE)) {
    const kind = m[1];
    let rest = m[2] ? cleanLabel(m[2], 24) : '';
    // Evita capturar palavras genéricas depois do alvo ("porta de ...").
    if (rest && /^(de|da|do|para|com|no|na|em|e)$/i.test(rest)) rest = '';
    const hyphenated = m[0].toLowerCase().startsWith(`${kind.toLowerCase()}-`);
    const candidate = rest ? (hyphenated ? `${kind}-${rest}` : `${kind} ${rest}`) : kind;
    const score = (rest ? 100 : 0) + candidate.length;
    if (score > bestScore) {
      bestScore = score;
      best = candidate;
    }
  }
  return best;
}

function friendlyApprovalAction(tool: string): string {
  const low = String(tool || '').toLowerCase();
  if (/shell|terminal|command/.test(low)) return 'executar o comando';
  if (/net_connect|ssh|olt|mikrotik/.test(low)) return 'conectar ao equipamento';
  if (/edit|write|patch/.test(low)) return 'alterar o arquivo';
  if (/delete|remove|erase/.test(low)) return 'remover o item';
  if (/browser|navigate/.test(low)) return 'agir no navegador';
  return 'continuar esta ação';
}

export type ApprovalByVoice = 'simple' | 'critical' | 'touch';

/**
 * What is said when an action waits for approval. With no screen in sight the
 * sentence must carry the target, and a critical action also says what it is.
 */
export function approvalSpeech(tool: string, summary: string, how: ApprovalByVoice = 'simple'): string {
  const action = friendlyApprovalAction(tool);
  const target = approvalTarget(summary);
  const what = target ? `${action} em ${target}` : action;
  if (how === 'critical') {
    const detail = sanitizeSpeechText(summary, 110).replace(/[.…\s]+$/, '');
    return `Ação crítica: ${detail || what}. Para executar, diga confirmo. Para desistir, diga cancelar.`;
  }
  return how === 'touch' ? `Preciso que você aprove na tela: ${what}.` : `Posso ${what}? Diga aprovar ou cancelar.`;
}

/** Texto enviado ao Gemini Live: frase fixa, sem espaço para o modelo inventar status. */
export function formatFixedStatusCue(milestone: Pick<VoiceMilestone, 'id' | 'text'>): string {
  const clean = sanitizeSpeechText(milestone.text, 160).replace(/"/g, '');
  return `[STATUS FIXO #${milestone.id} — leia exatamente o texto abaixo, uma única vez, sem acrescentar, resumir ou repetir: "${clean}"]`;
}

function textForStatus(status: string): string {
  return sanitizeSpeechText(status, 120);
}

export class VoiceNarrator {
  private readonly clock: () => number;
  private readonly modeGetter: () => VoiceNarrationMode;
  private turnId = '';
  private startedAt = 0;
  private lastSpokenAt = 0;
  private lastTextNorm = '';
  private recentNorm = new Map<string, number>();
  private seq = 0;
  private pending: PendingDue | null = null;
  private pendingApproval = false;
  private currentInsight: ToolInsight | null = null;
  private firstToolSeen = false;
  private lastPhaseKey = '';
  private waitSince: number | null = null;
  private waitTarget = '';
  private waitAction = '';
  private waitCheckIns = 0;
  private lastFailureAt = 0;
  private lastTaskKey = '';
  private lastStatusText = '';
  private toldStillWorking = false;

  constructor(clock: () => number = () => Date.now(), modeGetter: () => VoiceNarrationMode = () => 'quiet') {
    this.clock = clock;
    this.modeGetter = modeGetter;
  }

  beginTurn(turnId: string, startedAt = this.clock()): void {
    this.turnId = turnId;
    this.startedAt = startedAt;
    this.lastSpokenAt = startedAt - 60_000;
    this.lastTextNorm = '';
    this.recentNorm.clear();
    this.seq = 0;
    this.pending = null;
    this.pendingApproval = false;
    this.currentInsight = null;
    this.firstToolSeen = false;
    this.lastPhaseKey = '';
    this.waitSince = null;
    this.waitTarget = '';
    this.waitAction = '';
    this.waitCheckIns = 0;
    this.lastFailureAt = startedAt - 60_000;
    this.lastTaskKey = '';
    this.lastStatusText = '';
    this.toldStillWorking = false;
  }

  private get mode(): VoiceNarrationMode {
    const m = this.modeGetter();
    return m === 'quiet' || m === 'detailed' || m === 'balanced' ? m : 'quiet';
  }

  private get cooldownMs(): number {
    return this.mode === 'detailed' ? 4000 : 8000;
  }

  private createMilestone(
    kind: VoiceMilestoneKind,
    text: string,
    key: string,
    visualStatus: string,
    priority: number,
    ttlMs: number,
    speak = true,
    now = this.clock(),
  ): VoiceMilestone | null {
    const clean = textForStatus(text);
    if (!clean) return null;
    return {
      id: `${this.turnId || 'turn'}:${kind}:${this.seq++}`,
      kind,
      priority,
      text: clean,
      visualStatus: textForStatus(visualStatus || clean).replace(/[.!?]+$/, ''),
      key,
      createdAt: now,
      ttlMs,
      speak,
    };
  }

  private recentDuplicate(norm: string, now: number): boolean {
    for (const [key, at] of this.recentNorm) {
      if (now - at > 60_000) this.recentNorm.delete(key);
    }
    return norm.length > 0 && (norm === this.lastTextNorm || this.recentNorm.has(norm));
  }

  private accept(milestone: VoiceMilestone, now: number): VoiceMilestone | null {
    if (now > milestone.createdAt + milestone.ttlMs) return null;
    const norm = normalizeSpeech(milestone.text);
    if (!norm || this.recentDuplicate(norm, now)) return null;
    this.lastSpokenAt = now;
    this.lastTextNorm = norm;
    this.lastStatusText = milestone.text;
    this.recentNorm.set(norm, now);
    return milestone;
  }

  private emitOrDefer(
    milestone: VoiceMilestone,
    now: number,
    minGap = this.cooldownMs,
  ): VoiceMilestone | null {
    if (this.pendingApproval) return null;
    const norm = normalizeSpeech(milestone.text);
    if (!norm || this.recentDuplicate(norm, now)) return null;
    const notBefore = this.lastSpokenAt + minGap;
    if (now < notBefore) {
      // Mantém apenas o marco mais recente; se ficar velho, será descartado.
      this.pending = {
        milestone: { ...milestone, createdAt: now },
        dueAt: notBefore,
        expiresAt: now + milestone.ttlMs,
      };
      return null;
    }
    this.pending = null;
    return this.accept(milestone, now);
  }

  onToolCall(callId: string, toolName: string, rawArgs: unknown): VoiceMilestone | null {
    const now = this.clock();
    const insight = describeToolCall(toolName, rawArgs);
    if (!insight) return null;
    this.currentInsight = insight;
    this.waitSince = null;
    this.waitTarget = '';
    this.waitAction = '';
    if (this.pendingApproval) return null;
    if (insight.key === this.lastPhaseKey) return null;
    this.lastPhaseKey = insight.key;
    if (this.mode === 'quiet') return null;

    const milestone = this.createMilestone(
      'phase',
      insight.text,
      insight.key,
      insight.visualStatus,
      50,
      10_000,
      true,
      now,
    );
    if (!milestone) return null;

    // O Live normalmente dá um ack curto no início; o primeiro marco concreto
    // entra depois de ~3s para não atropelar nem duplicar o ack.
    if (!this.firstToolSeen) {
      this.firstToolSeen = true;
      const dueAt = Math.max(now, this.startedAt + 3200);
      if (dueAt > now) {
        this.pending = { milestone, dueAt, expiresAt: now + milestone.ttlMs };
        return null;
      }
    }
    return this.emitOrDefer(milestone, now, Math.min(this.cooldownMs, 6000));
  }

  onToolProgress(_callId: string, _tool: string, chunk: string): VoiceMilestone | null {
    if (this.pendingApproval) return null;
    const text = String(chunk || '');
    if (!WAIT_CHUNK_RE.test(text)) return null;
    const now = this.clock();
    if (this.waitSince === null) {
      this.waitSince = now;
      this.waitTarget = this.currentInsight?.target || '';
      this.waitAction = this.currentInsight?.actionLabel || 'executando a tarefa no PC';
    }
    // Progresso bruto não vira fala; o check-in factual é decidido em flushDue().
    return null;
  }

  onToolResult(_callId: string, _toolName: string, ok: boolean, _preview: string): VoiceMilestone | null {
    const now = this.clock();
    this.waitSince = null;
    this.waitTarget = '';
    this.waitAction = '';
    if (ok || this.pendingApproval || this.mode === 'quiet') return null;
    if (now - this.lastFailureAt < 12_000) return null;
    this.lastFailureAt = now;
    const m = this.createMilestone(
      'progress',
      'Uma etapa falhou; vou tentar o próximo caminho.',
      'failure',
      'Uma etapa falhou; tentando outro caminho',
      45,
      9000,
      true,
      now,
    );
    return m ? this.emitOrDefer(m, now, Math.min(this.cooldownMs, 7000)) : null;
  }

  onTaskSubject(subject: string): VoiceMilestone | null {
    const clean = cleanLabel(subject, 70);
    if (!clean || clean.toLowerCase() === this.lastTaskKey) return null;
    this.lastTaskKey = clean.toLowerCase();
    if (this.pendingApproval || this.mode === 'quiet') return null;
    const now = this.clock();
    const m = this.createMilestone(
      'progress',
      `Agora: ${clean}.`,
      `task:${clean.toLowerCase()}`,
      `Agora: ${clean}`,
      55,
      10_000,
      true,
      now,
    );
    return m ? this.emitOrDefer(m, now, Math.min(this.cooldownMs, 5000)) : null;
  }

  onApproval(tool: string, summary: string): VoiceMilestone | null {
    const now = this.clock();
    this.pendingApproval = true;
    this.pending = null;
    this.waitSince = null;
    const text = approvalSpeech(tool, summary);
    this.toldStillWorking = true;
    const m = this.createMilestone(
      'blocker',
      text,
      `approval:${friendlyApprovalAction(tool)}`,
      'Aguardando sua confirmação',
      100,
      20_000,
      false,
      now,
    );
    if (!m) return null;
    const norm = normalizeSpeech(m.text);
    if (this.recentDuplicate(norm, now)) return null;
    this.lastSpokenAt = now;
    this.lastTextNorm = norm;
    this.lastStatusText = m.text;
    this.recentNorm.set(norm, now);
    return m;
  }

  clearApproval(): void {
    this.pendingApproval = false;
    const now = this.clock();
    // Pequena carência para o modelo não emendar status antigo após a decisão.
    this.lastSpokenAt = Math.max(this.lastSpokenAt, now);
  }

  onQuestion(question: string, optionLabels: string[] = []): VoiceMilestone | null {
    const clean = cleanLabel(question, 160);
    if (!clean) return null;
    const opts = optionLabels
      .slice(0, 3)
      .map((o) => cleanLabel(o, 32))
      .filter(Boolean);
    const optionsPart = opts.length > 0 ? ` Opções: ${opts.join(', ')}.` : '';
    const now = this.clock();
    const m = this.createMilestone(
      'blocker',
      `Pergunta do Zerith: ${/[.?!]$/.test(clean) ? clean : `${clean}?`}${optionsPart}`,
      `question:${clean.toLowerCase()}`,
      'Pergunta do Zerith · aguardando resposta',
      95,
      25_000,
      true,
      now,
    );
    if (!m) return null;
    const norm = normalizeSpeech(m.text);
    if (this.recentDuplicate(norm, now)) return null;
    this.pending = null;
    this.lastSpokenAt = now;
    this.lastTextNorm = norm;
    this.lastStatusText = m.text;
    this.recentNorm.set(norm, now);
    // Enquanto o Zerith espera a resposta, não gera marcos de progresso.
    this.waitSince = null;
    return m;
  }

  onSteered(): VoiceMilestone | null {
    if (this.pendingApproval || this.mode === 'quiet') return null;
    const now = this.clock();
    const m = this.createMilestone(
      'steer',
      'Instrução recebida; ajustando a execução.',
      'steer',
      'Ajustando a execução',
      60,
      8000,
      true,
      now,
    );
    return m ? this.emitOrDefer(m, now, 4000) : null;
  }

  onNotice(text: string): VoiceMilestone | null {
    if (this.pendingApproval || this.mode === 'quiet') return null;
    const clean = cleanLabel(text, 100);
    if (!clean) return null;
    const now = this.clock();
    const m = this.createMilestone(
      'progress',
      clean,
      `notice:${clean.toLowerCase()}`,
      clean,
      40,
      9000,
      true,
      now,
    );
    return m ? this.emitOrDefer(m, now) : null;
  }

  /**
   * Chamado periodicamente (1s) pela camada de voz. Só devolve algo quando:
   * - um marco adiado venceu e ainda está fresco;
   * - uma espera longa REAL (tool_progress de espera) pede um único check-in factual.
   */
  flushDue(now = this.clock()): VoiceMilestone | null {
    if (this.pendingApproval) return null;
    if (this.pending) {
      const p = this.pending;
      if (now > p.expiresAt) {
        this.pending = null;
      } else if (now >= p.dueAt) {
        this.pending = null;
        const accepted = this.accept(p.milestone, now);
        if (accepted) return accepted;
      } else {
        return null;
      }
    }
    if (this.mode === 'quiet') return this.stillWorking(now);
    if (this.waitSince === null) return null;
    const maxCheckIns = this.mode === 'detailed' ? 3 : 2;
    if (this.waitCheckIns >= maxCheckIns) return null;
    const minWait = this.mode === 'detailed' ? 15_000 : 25_000;
    const minGap = this.mode === 'detailed' ? 35_000 : 40_000;
    if (now - this.waitSince < minWait || now - this.lastSpokenAt < minGap) return null;
    const secs = Math.max(1, Math.round((now - this.waitSince) / 1000));
    const target = cleanLabel(this.waitTarget, 32);
    const text = target
      ? `A ${target} ainda não respondeu; já são ${secs} segundos de espera.`
      : `O equipamento ainda não respondeu; já são ${secs} segundos de espera.`;
    const m = this.createMilestone(
      'wait',
      text,
      `wait:${this.waitCheckIns + 1}`,
      `Aguardando resposta · ${secs}s`,
      30,
      15_000,
      true,
      now,
    );
    if (!m) return null;
    const accepted = this.accept(m, now);
    if (accepted) {
      // Mantém `waitSince` para o próximo check-in informar a espera TOTAL
      // ("já são X segundos"), não só o trecho desde o aviso anterior.
      this.waitCheckIns += 1;
    }
    return accepted;
  }

  /** The one thing the quiet mode says on its own: the task is still running. */
  private stillWorking(now: number): VoiceMilestone | null {
    if (this.toldStillWorking || now - this.startedAt < STILL_WORKING_MS) return null;
    this.toldStillWorking = true;
    const m = this.createMilestone('wait', 'Ainda estou nisso, te aviso.', 'still', 'Ainda em execução', 30, 15_000, true, now);
    return m ? this.accept(m, now) : null;
  }

  finish(): void {
    this.pending = null;
    this.waitSince = null;
    this.lastSpokenAt = this.clock();
  }

  snapshot(now = this.clock()): NarrationSnapshot {
    return {
      actionLabel: this.currentInsight?.actionLabel || this.waitAction || 'executando a tarefa no PC',
      target: this.currentInsight?.target || this.waitTarget || '',
      elapsedMs: Math.max(0, now - this.startedAt),
      waiting: this.waitSince !== null,
      waitingSeconds: this.waitSince !== null ? Math.max(0, Math.round((now - this.waitSince) / 1000)) : 0,
      pendingApproval: this.pendingApproval,
      checkIns: this.waitCheckIns,
      lastText: this.lastStatusText,
    };
  }
}
