import type { ModelInfo } from './types';

const MONTHS_SHORT = ['jan', 'fev', 'mar', 'abr', 'mai', 'jun', 'jul', 'ago', 'set', 'out', 'nov', 'dez'];
const WEEKDAYS = ['domingo', 'segunda-feira', 'terça-feira', 'quarta-feira', 'quinta-feira', 'sexta-feira', 'sábado'];

export function relativeTime(ts: number | string | null | undefined, now: number = Date.now()): string {
  if (ts === null || ts === undefined) return '';
  const value = typeof ts === 'number' ? ts : Date.parse(ts);
  if (!Number.isFinite(value)) return '';
  // timestamps em segundos (defensivo) → ms
  const ms = value < 10_000_000_000 ? value * 1000 : value;
  const diff = Math.max(0, now - ms);
  const sec = Math.floor(diff / 1000);
  if (sec < 45) return 'agora';
  const min = Math.floor(sec / 60);
  if (min < 1) return 'agora';
  if (min < 60) return `há ${min} min`;
  const hours = Math.floor(min / 60);
  if (hours < 24) return `há ${hours} h`;
  const days = Math.floor(hours / 24);
  if (days === 1) return 'ontem';
  if (days < 7) return `há ${days} dias`;
  if (days < 30) return `há ${Math.floor(days / 7)} sem`;
  const d = new Date(ms);
  return `${d.getDate()} ${MONTHS_SHORT[d.getMonth()]}`;
}

export function lastSeenLabel(ts: number | string | null | undefined, now: number = Date.now()): string {
  if (ts === null || ts === undefined) return 'sem registro';
  const value = typeof ts === 'number' ? ts : Date.parse(ts);
  if (!Number.isFinite(value)) return 'sem registro';
  const ms = value < 10_000_000_000 ? value * 1000 : value;
  const diff = Math.max(0, now - ms);
  if (diff < 60_000) return 'agora há pouco';
  return relativeTime(ms, now).replace(/^há /, 'há ');
}

export function formatClock(ts: number): string {
  const d = new Date(ts);
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
}

export function formatLongDate(ts: number): string {
  try {
    return new Intl.DateTimeFormat('pt-BR', { day: '2-digit', month: 'long', year: 'numeric' }).format(new Date(ts));
  } catch {
    return new Date(ts).toLocaleDateString('pt-BR');
  }
}

export function formatDateTime(ts: number | string | null | undefined): string {
  if (ts === null || ts === undefined) return '—';
  const value = typeof ts === 'number' ? ts : Date.parse(ts);
  if (!Number.isFinite(value)) return '—';
  const ms = value < 10_000_000_000 ? value * 1000 : value;
  const d = new Date(ms);
  return `${String(d.getDate()).padStart(2, '0')}/${String(d.getMonth() + 1).padStart(2, '0')}/${d.getFullYear()} às ${formatClock(ms)}`;
}

export interface GreetingInfo {
  saudacao: string;
  name: string | null;
  dateLabel: string;
}

/** Saudação por período do dia + data editorial em pt-BR. */
export function greetingFor(now: Date, fullName?: string | null): GreetingInfo {
  const hour = now.getHours();
  let saudacao = 'Boa noite';
  if (hour >= 5 && hour < 12) saudacao = 'Bom dia';
  else if (hour >= 12 && hour < 18) saudacao = 'Boa tarde';
  let name: string | null = null;
  if (fullName) {
    const clean = fullName.trim();
    const m = clean.match(/^(?:iPhone|iPad|celular|telefone|dispositivo)\s+d[eo]\s+(.+)$/i);
    if (m && m[1]) name = m[1].split(/\s+/)[0];
    else if (clean.length <= 18 && !/iphone|ipad/i.test(clean)) name = clean.split(/\s+/)[0];
  }
  const weekday = WEEKDAYS[now.getDay()];
  const month = new Intl.DateTimeFormat('pt-BR', { month: 'long' }).format(now);
  const dateLabel = `${weekday}, ${now.getDate()} de ${month}`;
  return { saudacao, name, dateLabel };
}

/** Extrai "João" de "iPhone de João" / "PC-João". */
export function firstNameFromDevice(name?: string | null): string | null {
  if (!name) return null;
  const clean = name.trim();
  const m = clean.match(/^(?:iPhone|iPad|celular|telefone|dispositivo)\s+d[eo]\s+(.+)$/i);
  if (m && m[1]) return m[1].split(/\s+/)[0];
  return null;
}

/** Basename de caminho Windows ou POSIX. */
export function basename(path: string | null | undefined): string {
  if (!path) return '';
  const clean = path.replace(/[\\/]+$/, '');
  if (!clean) return path;
  const parts = clean.split(/[\\/]/);
  return parts[parts.length - 1] || clean;
}

/** Encurta caminho preservando o final (mais útil em telas pequenas). */
export function shortenPath(path: string | null | undefined, max = 34): string {
  if (!path) return '';
  if (path.length <= max) return path;
  const sep = path.includes('\\') ? '\\' : '/';
  const parts = path.split(/[\\/]/);
  let tail = parts[parts.length - 1] || path;
  if (tail.length > max - 4) return `…${tail.slice(-(max - 1))}`;
  let out = tail;
  for (let i = parts.length - 2; i >= 0; i -= 1) {
    const candidate = `${parts[i]}${sep}${out}`;
    if (candidate.length > max - 1) break;
    out = candidate;
  }
  return `…${sep}${out}`;
}

export function formatNumber(n: number | null | undefined): string {
  if (n === null || n === undefined || !Number.isFinite(Number(n))) return '0';
  try {
    return new Intl.NumberFormat('pt-BR').format(Number(n));
  } catch {
    return String(n);
  }
}

export function formatBytes(n: number | null | undefined): string {
  const value = Number(n) || 0;
  if (value < 1024) return `${value} B`;
  if (value < 1024 * 1024) return `${(value / 1024).toFixed(1).replace('.', ',')} KB`;
  return `${(value / (1024 * 1024)).toFixed(1).replace('.', ',')} MB`;
}

export function formatDuration(ms: number | null | undefined): string {
  if (!ms || ms < 0) return '0,0 s';
  if (ms < 1000) return `${Math.round(ms)} ms`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(1).replace('.', ',')} s`;
  const min = Math.floor(ms / 60_000);
  const sec = Math.round((ms % 60_000) / 1000);
  return `${min} min ${sec} s`;
}

export function formatElapsed(ms: number): string {
  const sec = Math.max(0, Math.floor(ms / 1000));
  if (sec < 60) return `${sec}s`;
  return `${Math.floor(sec / 60)}m ${sec % 60}s`;
}

export function providerLabel(provider: string | null | undefined, modelId?: string | null): string {
  const key = providerKey(provider, modelId);
  switch (key) {
    case 'anthropic':
      return 'Anthropic';
    case 'openai':
      return 'OpenAI';
    case 'google':
      return 'Google';
    case 'groq':
      return 'Groq';
    case 'openrouter':
      return 'OpenRouter';
    case 'ollama':
      return 'Ollama';
    case 'deepseek':
      return 'DeepSeek';
    case 'xai':
      return 'xAI';
    case 'mistral':
      return 'Mistral';
    default:
      return provider ? provider.charAt(0).toUpperCase() + provider.slice(1) : 'Modelo';
  }
}

/** Chave normalizada de provider (para cores/pontos). */
export function providerKey(provider?: string | null, modelId?: string | null): string {
  const raw = (provider || '').toLowerCase();
  if (raw) {
    if (raw.includes('anthropic') || raw.includes('claude')) return 'anthropic';
    if (raw.includes('openai') || raw.includes('codex') || raw.includes('gpt')) return 'openai';
    if (raw.includes('google') || raw.includes('gemini')) return 'google';
    if (raw.includes('groq')) return 'groq';
    if (raw.includes('openrouter')) return 'openrouter';
    if (raw.includes('ollama')) return 'ollama';
    if (raw.includes('deepseek')) return 'deepseek';
    if (raw.includes('xai') || raw.includes('grok')) return 'xai';
    if (raw.includes('mistral')) return 'mistral';
    return raw;
  }
  const id = (modelId || '').toLowerCase();
  if (id.startsWith('claude') || id.includes('anthropic')) return 'anthropic';
  if (id.startsWith('gpt') || id.startsWith('o') || id.includes('openai') || id.includes('codex')) return 'openai';
  if (id.startsWith('gemini') || id.includes('google')) return 'google';
  if (id.startsWith('deepseek')) return 'deepseek';
  return 'other';
}

/** Nome curto do modelo para cartões e cabeçalhos. */
export function shortModelLabel(label: string | null | undefined): string {
  if (!label) return 'Modelo padrão';
  return label
    .replace(/^Claude\s+/i, '')
    .replace(/^GPT-/i, 'GPT-')
    .replace(/\s+Preview$/i, '');
}

export function modelLabelFor(modelId: string | null | undefined, models?: ModelInfo[] | null): string {
  if (!modelId) return 'Modelo padrão';
  const found = models?.find((m) => m.id === modelId);
  if (found?.label) return found.label;
  // fallback quando o bootstrap ainda não chegou: tenta um rótulo legível a partir do id
  const known: Array<[RegExp, string]> = [
    [/opus[-_ ]?5[-_.]?5/i, 'Claude Opus 5.5'],
    [/opus[-_ ]?4[-_.]?6/i, 'Claude Opus 4.6'],
    [/sonnet[-_ ]?4[-_.]?6/i, 'Claude Sonnet 4.6'],
    [/sonnet[-_ ]?4[-_.]?5/i, 'Claude Sonnet 4.5'],
    [/haiku/i, 'Claude Haiku'],
    [/gpt[-_ ]?5\.?3[-_ ]?codex/i, 'GPT-5.3 Codex'],
    [/gpt[-_ ]?5/i, 'GPT-5'],
    [/gemini[-_ ]?3\.?1[-_ ]?pro/i, 'Gemini 3.1 Pro'],
    [/gemini/i, 'Gemini'],
  ];
  for (const [re, label] of known) {
    if (re.test(modelId)) return label;
  }
  const tail = modelId.includes(':') ? modelId.slice(modelId.lastIndexOf(':') + 1) : modelId;
  return tail
    .replace(/(\d+)[-_](\d+)(?=$|[-_])/g, '$1.$2')
    .split(/[-_]/)
    .filter(Boolean)
    .map((part) => (part.length <= 2 ? part.toUpperCase() : part.charAt(0).toUpperCase() + part.slice(1)))
    .join(' ');
}

export function providerForModel(modelId: string | null | undefined, models?: ModelInfo[] | null): string | null {
  if (!modelId) return null;
  const found = models?.find((m) => m.id === modelId);
  if (found) return found.provider;
  if (modelId.includes(':')) return modelId.slice(0, modelId.indexOf(':'));
  return null;
}

export function osLabel(os?: string | null): string {
  const key = (os || '').toLowerCase();
  if (key.includes('win')) return 'Windows';
  if (key === 'macos' || key === 'darwin' || key.includes('mac')) return 'macOS';
  if (key.includes('linux')) return 'Linux';
  if (key.includes('ios')) return 'iOS';
  if (key.includes('android')) return 'Android';
  if (!os) return 'Sistema';
  return os.charAt(0).toUpperCase() + os.slice(1);
}

export function platformLabel(platform?: string | null): string {
  const key = (platform || '').toLowerCase();
  if (key === 'ios') return 'iOS';
  if (key === 'android') return 'Android';
  if (key === 'web' || key === 'browser') return 'Web';
  if (key.includes('win')) return 'Windows';
  if (key.includes('mac') || key === 'darwin') return 'macOS';
  if (key.includes('linux')) return 'Linux';
  return platform || 'Dispositivo';
}

export function plural(n: number, one: string, many: string): string {
  return `${formatNumber(n)} ${n === 1 ? one : many}`;
}

/** Primeira linha não vazia, cortada em `max` chars com elipse (título derivado). */
export function deriveTitle(text: string, max = 60): string {
  const line = (text || '')
    .split(/\r?\n/)
    .map((l) => l.replace(/^[#>*\-\s]+/, '').trim())
    .find(Boolean);
  if (!line) return 'Nova conversa';
  return line.length > max ? `${line.slice(0, max - 1).trimEnd()}…` : line;
}

export function truncate(text: string, max = 80): string {
  if (text.length <= max) return text;
  return `${text.slice(0, max - 1).trimEnd()}…`;
}

export function uid(prefix = 'id'): string {
  return `${prefix}-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
}

export function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export function prefersReducedMotion(): boolean {
  try {
    return window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  } catch {
    return false;
  }
}
