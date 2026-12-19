import {
  nativeVoiceCancelSpeech,
  nativeVoicePlayAudio,
  nativeVoiceSetApproval,
  nativeVoiceSetConfig,
  nativeVoiceSetState,
  nativeVoiceSpeak,
  onVoiceEvent,
} from './bridge';
import { friendlyError } from './errors';
import { getPref, PREF_KEYS, setPref } from './storage';
import { cleanForSpeech, SentenceSplitter } from './voiceSentences';
import type { ApprovalEventData, ZerithClient } from './types';

export interface VoiceControllerDeps {
  client: ZerithClient;
  openChat: (sessionId: string) => void;
  pushToast: (msg: string, tone?: 'default' | 'info' | 'success' | 'warning' | 'error') => void;
}

const DESTRUCTIVE_RE = /\b(reboot|reload|reset|factory|erase|wipe|format|shutdown|poweroff|delete|remove|rm\s+-rf|drop\s+table|truncate|uninstall)\b/i;
const RATE_LIMIT_RE = /\b429\b|rate[\s_-]?limit|too many requests|limite de requisi|quota/i;

function canConfirmByVoice(tool: string, summary: string): boolean {
  if (getPref(PREF_KEYS.voiceApproval) === '0') return false;
  return !DESTRUCTIVE_RE.test(`${tool} ${summary}`);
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
 * - Aprovação por voz: habilitada apenas para ações não destrutivas.
 */
export class VoiceController {
  private readonly deps: VoiceControllerDeps;
  private voiceSessionId: string | null = null;
  private activeTurnId: string | null = null;
  private unsubscribeStream: (() => void) | null = null;
  private unsubscribeNative: (() => void) | null = null;
  private splitter = new SentenceSplitter(24);
  private ttsChain: Promise<void> = Promise.resolve();
  private ttsEpoch = 0;
  private spokenAny = false;
  private announcedTool = false;
  private notifiedTtsFallback = false;
  private disposed = false;

  constructor(deps: VoiceControllerDeps) {
    this.deps = deps;
  }

  private get ttsModel(): string {
    return getPref(PREF_KEYS.voiceTtsModel) || 'local:ios-speech';
  }

  private get sttModel(): string {
    return getPref(PREF_KEYS.voiceSttModel) || 'local:ios-speech';
  }

  start(): void {
    if (this.unsubscribeNative) return;
    nativeVoiceSetConfig({
      useCloudStt: this.sttModel !== 'local:ios-speech',
      continuousMode: getPref(PREF_KEYS.voiceContinuous) === '1',
    });
    void this.syncInventoryContextualTerms();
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
        case 'speechDone':
          if (!this.activeTurnId) {
            nativeVoiceSetState('idle', { status: 'Toque para falar' });
          }
          break;
      }
    });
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
      for (const group of inv.clients ?? []) {
        push(group.client);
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
    this.unsubscribeNative?.();
    this.unsubscribeNative = null;
    this.cleanupStream();
  }

  private async ensureSession(): Promise<string> {
    if (this.voiceSessionId) return this.voiceSessionId;
    try {
      const { session } = await this.deps.client.createSession({ title: 'Voz', profile: 'voice' });
      this.voiceSessionId = session.id;
      return session.id;
    } catch {
      // Compatibilidade com PCs em versão anterior sem suporte a `profile: 'voice'`.
      try {
        const listed = await this.deps.client.listSessions({ query: 'Voz', limit: 10 });
        const existing = listed.sessions.find((s) => s.title.trim().toLowerCase() === 'voz' && !s.archived);
        if (existing) {
          this.voiceSessionId = existing.id;
          return existing.id;
        }
      } catch {
        // Ignora e tenta criar uma sessão simples.
      }
      const { session } = await this.deps.client.createSession({ title: 'Voz' });
      this.voiceSessionId = session.id;
      return session.id;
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
    this.unsubscribeStream?.();
    this.unsubscribeStream = null;
  }

  private async cancelActive(): Promise<void> {
    const turnId = this.activeTurnId;
    this.activeTurnId = null;
    this.ttsEpoch += 1;
    this.ttsChain = Promise.resolve();
    this.cleanupStream();
    this.splitter.reset();
    nativeVoiceCancelSpeech();
    nativeVoiceSetApproval(null);
    if (turnId) {
      await this.deps.client.cancelTurn(turnId).catch(() => undefined);
    }
  }

  private enqueueSentence(sentence: string): void {
    const cleaned = cleanForSpeech(sentence);
    if (!cleaned) return;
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

  private async handleApproval(turnId: string, approvalId: number, decision: 'approve' | 'deny'): Promise<void> {
    nativeVoiceSetApproval(null);
    const mapped = decision === 'approve' ? 'allow' : 'deny';
    try {
      await this.deps.client.answerApproval(turnId, approvalId, mapped);
      nativeVoiceSetState('acting', {
        status: decision === 'approve' ? 'Executando ação aprovada...' : 'Ação cancelada',
      });
    } catch (err) {
      nativeVoiceSetState('error', { status: 'Erro ao responder', error: friendlyError(err) });
    }
  }

  private async handleUserSpeech(text: string): Promise<void> {
    await this.cancelActive();
    nativeVoiceSetConfig({ useCloudStt: this.sttModel !== 'local:ios-speech' });
    this.splitter = new SentenceSplitter(minCharsForTtsModel(this.ttsModel));
    this.spokenAny = false;
    this.announcedTool = false;
    this.notifiedTtsFallback = false;
    nativeVoiceSetState('thinking', { status: 'Pensando...' });

    let sessionId: string;
    try {
      sessionId = await this.ensureSession();
    } catch (err) {
      nativeVoiceSetState('error', { status: 'Sem conexão', error: friendlyError(err) });
      return;
    }

    let started: { turnId: string };
    try {
      started = await this.deps.client.startTurn(sessionId, { text });
    } catch {
      // Se a sessão antiga foi removida no PC, recria e tenta uma vez.
      this.voiceSessionId = null;
      try {
        sessionId = await this.ensureSession();
        started = await this.deps.client.startTurn(sessionId, { text });
      } catch (err2) {
        nativeVoiceSetState('error', { status: 'Erro ao enviar', error: friendlyError(err2) });
        return;
      }
    }

    const turnId = started.turnId;
    this.activeTurnId = turnId;
    let fallbackText = '';

    this.unsubscribeStream = this.deps.client.subscribeTurn(turnId, {
      onEvent: (ev) => {
        if (this.disposed || this.activeTurnId !== turnId) return;
        switch (ev.type) {
          case 'delta': {
            const chunk = typeof ev.data?.text === 'string' ? ev.data.text : '';
            if (!chunk) return;
            fallbackText += chunk;
            const sentences = this.splitter.push(chunk);
            for (const s of sentences) {
              this.spokenAny = true;
              this.enqueueSentence(s);
            }
            break;
          }
          case 'tool_call': {
            const toolName = String(ev.data?.name || ev.data?.tool || 'ferramenta');
            nativeVoiceSetState('acting', { status: `Usando ${toolName}...` });
            if (!this.spokenAny && !this.announcedTool) {
              this.announcedTool = true;
              // Usa voz local para o aviso curto sem gastar cota do TTS na nuvem.
              nativeVoiceSpeak('Verificando isso agora.');
            }
            break;
          }
          case 'approval': {
            const data = (ev.data || {}) as ApprovalEventData;
            if (typeof data.id === 'number') {
              const title = data.tool ? `Aprovar ${data.tool}?` : 'Aprovação necessária';
              const detail = data.summary || 'Confirme para continuar esta ação.';
              const allowVoiceConfirm = canConfirmByVoice(data.tool || '', detail);
              this.enqueueSentence(
                allowVoiceConfirm
                  ? `Preciso da sua confirmação para ${data.tool || 'continuar'}. Diga aprovar ou cancelar.`
                  : `Ação crítica em ${data.tool || 'equipamento'}. Confirme tocando no botão.`,
              );
              nativeVoiceSetApproval({ turnId, approvalId: data.id, title, detail, allowVoiceConfirm });
            }
            break;
          }
          case 'done': {
            const tail = this.splitter.flush();
            if (tail) {
              this.spokenAny = true;
              this.enqueueSentence(tail);
            } else if (!this.spokenAny && typeof ev.data?.text === 'string' && ev.data.text.trim()) {
              this.spokenAny = true;
              this.enqueueSentence(ev.data.text);
            } else if (!this.spokenAny && fallbackText.trim()) {
              this.spokenAny = true;
              this.enqueueSentence(fallbackText);
            } else if (!this.spokenAny) {
              nativeVoiceSetState('idle', { status: 'Toque para falar' });
            }
            nativeVoiceSetApproval(null);
            this.activeTurnId = null;
            this.cleanupStream();
            break;
          }
          case 'failed': {
            const msg = String(ev.data?.message || ev.data?.error || 'Falha ao responder.');
            nativeVoiceSetApproval(null);
            nativeVoiceSetState('error', { status: 'Erro', error: msg });
            this.activeTurnId = null;
            this.cleanupStream();
            break;
          }
          case 'cancelled': {
            nativeVoiceSetApproval(null);
            nativeVoiceSetState('idle', { status: 'Toque para falar' });
            this.activeTurnId = null;
            this.cleanupStream();
            break;
          }
        }
      },
      onStatus: (status) => {
        if (status === 'error' && this.activeTurnId === turnId) {
          nativeVoiceSetState('error', { status: 'Conexão perdida', error: 'Não foi possível acompanhar a resposta.' });
        }
      },
    });
  }
}
