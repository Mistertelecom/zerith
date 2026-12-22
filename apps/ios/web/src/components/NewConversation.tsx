import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from 'react';
import {
  ArrowLeft,
  ArrowRight,
  ChevronLeft,
  ChevronRight,
  Cpu,
  FolderClosed,
  Info,
  Loader2,
  RefreshCw,
  TriangleAlert,
  WifiOff,
} from 'lucide-react';
import { useApp } from '../app-context';
import { BrandMark, ProviderDot } from './Brand';
import { ModelPickerSheet, WorkspacePickerSheet } from './Pickers';
import { friendlyError, GatewayError } from '../lib/errors';
import { MODEL_HINTS } from '../lib/demoData';
import { basename, formatNumber, modelLabelFor, providerLabel } from '../lib/format';
import { getTurnMode } from '../lib/storage';
import { startTurnOnce } from '../lib/startTurnOnce';
import type { Bootstrap, ModelInfo, SessionSummary, StartTurnInput, StartTurnResponse, WorkspaceInfo } from '../lib/types';

const SUGGESTIONS: Array<{ label: string; prompt: string }> = [
  {
    label: 'Autorizar ONT disponível',
    prompt: 'Verifique as ONTs disponíveis na OLT e me diga qual está pronta para autorizar.',
  },
  {
    label: 'Ver sinal óptico',
    prompt: 'Consulte o sinal óptico (Rx/Tx) das ONTs mais críticas ou do último cliente que mexemos.',
  },
  {
    label: 'Checar quedas PPPoE',
    prompt: 'Verifique sessões PPPoE caídas ou com reconexões recentes no concentrador.',
  },
  {
    label: 'Status Zabbix / OLT',
    prompt: 'Me traga um resumo rápido de alertas ativos no Zabbix e saúde das OLTs.',
  },
];

export function NewConversation() {
  const app = useApp();
  const client = app.client;
  const [boot, setBoot] = useState<Bootstrap | null>(null);
  const [loading, setLoading] = useState(true);
  const [bootError, setBootError] = useState<unknown>(null);
  const [workspace, setWorkspace] = useState('');
  const [model, setModel] = useState('');
  const [title, setTitle] = useState('');
  const [text, setText] = useState('');
  const [picker, setPicker] = useState<'workspace' | 'model' | null>(null);
  const [sending, setSending] = useState(false);
  const [sendError, setSendError] = useState<string | null>(null);
  const aliveRef = useRef(true);
  const createdRef = useRef<SessionSummary | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);

  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
    };
  }, []);

  const load = useCallback(async () => {
    setLoading(true);
    setBootError(null);
    try {
      const b = await client.bootstrap();
      if (!aliveRef.current) return;
      setBoot(b);
      const ws = b.defaultWorkspace || b.workspaces?.[0]?.path || '';
      setWorkspace(ws);
      setModel(b.defaultModel || b.models?.find((m) => m.isDefault)?.id || b.models?.[0]?.id || '');
      createdRef.current = null;
    } catch (err) {
      if (!aliveRef.current) return;
      setBootError(err);
    } finally {
      if (aliveRef.current) setLoading(false);
    }
  }, [client]);

  useEffect(() => {
    void load();
  }, [load]);

  useEffect(() => {
    const draft = app.consumeNewChatDraft();
    if (!draft) return;
    if (draft.title) setTitle(draft.title);
    setText(draft.prompt);
    window.requestAnimationFrame(() => textareaRef.current?.focus());
  }, [app]);

  const wsList: WorkspaceInfo[] = useMemo(() => {
    const list = [...(boot?.workspaces || [])];
    if (boot?.defaultWorkspace && !list.some((w) => w.path === boot.defaultWorkspace)) {
      list.unshift({ path: boot.defaultWorkspace, name: basename(boot.defaultWorkspace) || 'workspace' });
    }
    return list;
  }, [boot]);

  const wsLabel = basename(workspace) || 'Padrão do PC';
  const models: ModelInfo[] = boot?.models || [];
  const modelLabel = model ? modelLabelFor(model, models) : 'Modelo padrão';
  const modelInfo = models.find((m) => m.id === model);
  const providerTxt = providerLabel(modelInfo?.provider, model);

  const goHome = () => {
    app.haptic('light');
    app.navigate('/home');
  };

  const handleStart = async (event?: FormEvent) => {
    if (event) event.preventDefault();
    const cleanText = text.trim();
    if (!cleanText || sending) return;
    if (cleanText.length > 100_000) {
      setSendError('A mensagem é longa demais (limite de 100.000 caracteres).');
      return;
    }
    setSendError(null);
    setSending(true);
    app.haptic('medium');
    try {
      let session = createdRef.current;
      if (!session) {
        const res = await client.createSession({
          title: title.trim() || undefined,
          workspace: workspace || undefined,
          model: model || undefined,
        });
        session = res.session;
        createdRef.current = session;
      } else if (title.trim() && title.trim() !== session.title) {
        try {
          const patched = await client.updateSession(session.id, { title: title.trim() });
          session = patched.session;
          createdRef.current = session;
        } catch {
          /* segue com o título atual da sessão */
        }
      }
      if (!aliveRef.current) return;
      const payload: StartTurnInput = { text: cleanText, mode: getTurnMode() };
      if (model) payload.model = model;
      let turn: StartTurnResponse;
      try {
        turn = await startTurnOnce((id, body) => client.startTurn(id, body), session.id, payload);
      } catch (err) {
        if (err instanceof GatewayError && err.code === 'turn_in_progress' && err.activeTurnId) {
          turn = { turnId: err.activeTurnId, sessionId: session.id, userMessageId: null };
        } else {
          throw err;
        }
      }
      if (!aliveRef.current) return;
      app.openChat(session.id, { sessionId: session.id, turnId: turn.turnId, text: cleanText, session });
    } catch (err) {
      if (!aliveRef.current) return;
      setSendError(friendlyError(err, 'send'));
      app.haptic('error');
    } finally {
      if (aliveRef.current) setSending(false);
    }
  };

  const errCode = bootError instanceof GatewayError ? bootError.code : bootError ? 'network_error' : null;
  const canSend = Boolean(text.trim()) && !sending && !loading && !bootError;

  return (
    <div className="screen new-screen">
      <header className="new-header">
        <button type="button" className="icon-btn icon-btn--glass" onClick={goHome} aria-label="Voltar para conversas">
          <ChevronLeft size={23} />
        </button>
        <div className="new-header-title">
          <BrandMark size={20} />
          <span>Nova conversa</span>
        </div>
        <span className="new-header-spacer" aria-hidden="true" />
      </header>

      {loading ? (
        <div className="scroll new-scroll" aria-busy="true" aria-label="Carregando opções de conversa">
          <div className="new-loading" aria-hidden="true">
            <div className="skeleton skeleton--line" style={{ width: 96, height: 11 }} />
            <div className="skeleton skeleton--line" style={{ width: '78%', height: 34, marginTop: 16, borderRadius: 10 }} />
            <div className="skeleton skeleton--line" style={{ width: '56%', height: 34, marginTop: 10, borderRadius: 10 }} />
            <div className="skeleton skeleton--line" style={{ width: '92%', height: 13, marginTop: 20 }} />
            <div className="skeleton skeleton--line" style={{ width: '70%', height: 13, marginTop: 8 }} />
            <div className="skeleton" style={{ width: '100%', height: 54, borderRadius: 16, marginTop: 34 }} />
            <div className="skeleton" style={{ width: '100%', height: 190, borderRadius: 24, marginTop: 18 }} />
            <div className="skeleton" style={{ width: '100%', height: 72, borderRadius: 18, marginTop: 18 }} />
            <div className="skeleton" style={{ width: '100%', height: 72, borderRadius: 18, marginTop: 10 }} />
          </div>
        </div>
      ) : bootError ? (
        <div className="new-error-wrap">
          <div className="state-card glass" role="alert">
            <div className={`state-icon ${errCode === 'agent_offline' ? 'state-icon--amber' : 'state-icon--sapphire'}`} aria-hidden="true">
              {errCode === 'agent_offline' ? <WifiOff size={28} /> : <TriangleAlert size={28} />}
            </div>
            <h3 className="state-title">{errCode === 'agent_offline' ? 'Seu PC está offline' : 'Não foi possível preparar a conversa'}</h3>
            <p className="state-desc">
              {errCode === 'agent_offline'
                ? 'Para começar uma nova conversa, o Zerith precisa estar rodando no computador. Verifique o `zerith mobile serve` e tente de novo.'
                : friendlyError(bootError, 'general')}
            </p>
            <div className="state-actions">
              <button type="button" className="btn btn--primary" onClick={() => void load()}>
                <RefreshCw size={16} aria-hidden="true" /> Tentar novamente
              </button>
              <button type="button" className="btn btn--ghost" onClick={goHome}>
                <ArrowLeft size={16} aria-hidden="true" /> Voltar
              </button>
            </div>
          </div>
        </div>
      ) : (
        <form className="new-form-wrap" onSubmit={(e) => void handleStart(e)} noValidate>
          <div className="scroll new-scroll">
            <section className="new-hero" aria-labelledby="new-title-heading">
              <p className="eyebrow new-eyebrow">
                <span className="eyebrow-line" aria-hidden="true" />
                Nova conversa
              </p>
              <h1 id="new-title-heading" className="new-title">
                O que vamos <span className="new-title-accent">resolver</span> hoje?
              </h1>
              <p className="new-lede">
                Descreva o objetivo com suas palavras. O Zerith escolhe as ferramentas certas e pede sua aprovação antes de agir no PC.
              </p>
            </section>

            <div className="new-form">
              <div className="new-field">
                <div className="new-label-row">
                  <label className="field-label" htmlFor="new-conv-title">
                    Título <span className="field-optional">opcional</span>
                  </label>
                  <span className="field-count">{title.length}/120</span>
                </div>
                <div className="field-control field-control--plain">
                  <input
                    id="new-conv-title"
                    className="field-input new-title-input"
                    type="text"
                    placeholder="Ex.: Diagnóstico do enlace SP–RJ"
                    value={title}
                    onChange={(e) => setTitle(e.target.value.slice(0, 120))}
                    maxLength={120}
                    autoComplete="off"
                    autoCapitalize="sentences"
                    enterKeyHint="next"
                    disabled={sending}
                  />
                </div>
                <p className="field-hint">Em branco, usamos o início da sua mensagem como título.</p>
              </div>

              <div className="new-message-card">
                <label className="sr-only" htmlFor="new-conv-message">
                  Sua mensagem
                </label>
                <textarea
                  ref={textareaRef}
                  id="new-conv-message"
                  className="new-message-input"
                  placeholder="Ex.: A sessão BGP do PoP Norte caiu depois das 14h. Investigue os peers e aplique o hold-time de 90 s se fizer sentido."
                  value={text}
                  onChange={(e) => {
                    setText(e.target.value);
                    if (sendError) setSendError(null);
                  }}
                  rows={5}
                  maxLength={100000}
                  autoCapitalize="sentences"
                  autoCorrect="on"
                  spellCheck
                  disabled={sending}
                  aria-describedby="new-message-hint"
                />
                <div className="new-message-foot">
                  <span id="new-message-hint" className="new-message-hint">
                    <Info size={12} aria-hidden="true" /> Pode pedir análise, alteração no código ou automação.
                  </span>
                  <span className="field-count">{text.length > 0 ? formatNumber(text.length) : ''}</span>
                </div>
              </div>

              <div className="suggestion-row" role="group" aria-label="Sugestões de conversa">
                {SUGGESTIONS.map((s) => (
                  <button
                    key={s.label}
                    type="button"
                    className={`suggestion-chip ${text === s.prompt ? 'is-active' : ''}`}
                    onClick={() => {
                      app.haptic('selection');
                      setText(s.prompt);
                      setSendError(null);
                      if (!title.trim()) setTitle('');
                      textareaRef.current?.focus();
                    }}
                    disabled={sending}
                  >
                    {s.label}
                  </button>
                ))}
              </div>

              <div className="new-context" aria-label="Contexto da conversa">
                <button
                  type="button"
                  className="context-row"
                  onClick={() => {
                    app.haptic('light');
                    setPicker('workspace');
                  }}
                  disabled={sending}
                  aria-label={`Workspace: ${wsLabel}. Toque para trocar.`}
                >
                  <span className="context-icon context-icon--folder" aria-hidden="true">
                    <FolderClosed size={18} />
                  </span>
                  <span className="context-text">
                    <span className="context-label">Workspace</span>
                    <strong className="context-value">{wsLabel}</strong>
                    <small className="context-path mono">{workspace || 'Padrão do PC'}</small>
                  </span>
                  <ChevronRight size={17} className="context-chev" aria-hidden="true" />
                </button>

                <button
                  type="button"
                  className="context-row"
                  onClick={() => {
                    app.haptic('light');
                    setPicker('model');
                  }}
                  disabled={sending}
                  aria-label={`Modelo: ${modelLabel}. Toque para trocar.`}
                >
                  <span className="context-icon context-icon--model" aria-hidden="true">
                    <Cpu size={18} />
                  </span>
                  <span className="context-text">
                    <span className="context-label">Modelo</span>
                    <strong className="context-value">{modelLabel}</strong>
                    <small className="context-sub">
                      <ProviderDot provider={modelInfo?.provider} modelId={model} size={6} />
                      {providerTxt}
                    </small>
                  </span>
                  <ChevronRight size={17} className="context-chev" aria-hidden="true" />
                </button>
              </div>
            </div>
            <div className="new-bottom-space" aria-hidden="true" />
          </div>

          <div className="new-footer">
            {sendError ? (
              <div className="new-send-error" role="alert">
                <TriangleAlert size={15} aria-hidden="true" />
                <span>{sendError}</span>
              </div>
            ) : null}
            <button type="submit" className="btn btn--primary btn--lg new-submit" disabled={!canSend}>
              {sending ? (
                <>
                  <Loader2 size={19} className="spin" aria-hidden="true" />
                  <span>Preparando a conversa…</span>
                </>
              ) : (
                <>
                  <span>Iniciar conversa</span>
                  <ArrowRight size={19} aria-hidden="true" />
                </>
              )}
            </button>
            <p className="new-foot-note">
              {text.trim() ? 'Você acompanha cada passo e pode interromper a qualquer momento.' : 'Escreva uma mensagem para começar.'}
            </p>
          </div>
        </form>
      )}

      {picker === 'workspace' && boot ? (
        <WorkspacePickerSheet
          workspaces={wsList}
          selected={workspace}
          onSelect={(path) => {
            setWorkspace(path);
            createdRef.current = null;
          }}
          onClose={() => setPicker(null)}
        />
      ) : null}
      {picker === 'model' && boot ? (
        <ModelPickerSheet
          models={models}
          selected={model}
          onSelect={(id) => {
            setModel(id);
            createdRef.current = null;
          }}
          onClose={() => setPicker(null)}
          title="Escolher modelo"
          eyebrow="Inteligência"
          description="Você pode trocar de modelo depois, a qualquer momento. Para começar, escolha o que combina com a tarefa."
        />
      ) : null}
      {bootError ? null : (
        <span className="sr-only" role="status">
          {loading ? 'Carregando opções…' : `${wsList.length} workspaces e ${models.length} modelos disponíveis.`}
        </span>
      )}
    </div>
  );
}
