import { useEffect, useState } from 'react';
import { Activity, Check, ChevronRight, Cpu, Infinity as InfinityIcon, Loader2, Mic, Play, Radio, ShieldAlert, ShieldCheck, Volume2 } from 'lucide-react';
import { useApp } from '../app-context';
import { ModelPickerSheet } from './Pickers';
import { BottomSheet } from './Sheet';
import { nativeVoicePlayAudio, nativeVoiceSetConfig, nativeVoiceSpeak, onNativeLifecycle } from '../lib/bridge';
import { getPref, getVoiceTurnMode, PREF_KEYS, setPref } from '../lib/storage';
import { formatVoiceMetrics, loadVoiceDiagnostics } from '../lib/voiceDiagnostics';
import type { ModelInfo, VoiceModelInfo, VoiceModelsResponse } from '../lib/types';
import type { VoiceNarrationMode } from '../lib/voiceNarration';

const GEMINI_LIVE_VOICES: Array<{ id: string; label: string; note: string }> = [
  { id: 'Aoede', label: 'Aoede', note: 'Feminina natural, equilibrada e conversacional (padrão).' },
  { id: 'Kore', label: 'Kore', note: 'Feminina clara e firme, ótima para comandos técnicos.' },
  { id: 'Puck', label: 'Puck', note: 'Masculina ágil e expressiva.' },
  { id: 'Charon', label: 'Charon', note: 'Masculina calma e grave.' },
  { id: 'Fenrir', label: 'Fenrir', note: 'Masculina direta e energética.' },
];

const ORB_STYLES: Array<{ id: string; label: string; note: string }> = [
  { id: 'fluid', label: 'Fluid', note: 'Aurora líquida volumétrica reativa às 3 bandas (padrão).' },
  { id: 'constellation', label: 'Constellation', note: 'Constelação 3D com nós estelares e filamentos luminosos.' },
  { id: 'cubes', label: 'Kinetic Cubes', note: 'Cluster cristalino 3D giratório com pulso de graves e agudos.' },
];

const NARRATION_MODES: Array<{ id: VoiceNarrationMode; label: string; note: string }> = [
  { id: 'quiet', label: 'Só o necessário (padrão)', note: 'Resultado, pergunta, aprovação e falha. Um único aviso se a tarefa demorar.' },
  { id: 'balanced', label: 'Principais etapas', note: 'Também fala quando muda de equipamento, quando uma etapa falha e em espera longa.' },
  { id: 'detailed', label: 'Detalhado', note: 'Inclui os passos do plano e avisos de espera mais frequentes.' },
];

function isRateLimitError(err: unknown): boolean {
  const msg = err instanceof Error ? err.message : String(err ?? '');
  return /\b429\b|rate[\s_-]?limit|too many requests|limite de requisi|quota/i.test(msg);
}

export function VoiceSettingsSection() {
  const app = useApp();
  const client = app.client;
  const [catalog, setCatalog] = useState<VoiceModelsResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [picker, setPicker] = useState<'tts' | 'stt' | 'geminiVoice' | 'orbStyle' | 'narration' | 'agent' | null>(null);
  const [agentModels, setAgentModels] = useState<ModelInfo[]>([]);
  const [agentModel, setAgentModel] = useState<string>(() => getPref(PREF_KEYS.voiceModel) || '');
  const [testing, setTesting] = useState(false);
  const [narrationMode, setNarrationMode] = useState<VoiceNarrationMode>(() => {
    const raw = getPref(PREF_KEYS.voiceNarration);
    return raw === 'balanced' || raw === 'detailed' ? raw : 'quiet';
  });
  const [diagnostics, setDiagnostics] = useState(() => loadVoiceDiagnostics());

  const [geminiVoice, setGeminiVoice] = useState<string>(
    () => getPref(PREF_KEYS.voiceGeminiVoice) || 'Aoede',
  );
  const [orbStyle, setOrbStyle] = useState<string>(
    () => getPref(PREF_KEYS.voiceOrbStyle) || 'fluid',
  );

  const [ttsModelId, setTtsModelId] = useState<string>(
    () => getPref(PREF_KEYS.voiceTtsModel) || 'local:ios-speech',
  );
  const [sttModelId, setSttModelId] = useState<string>(
    () => getPref(PREF_KEYS.voiceSttModel) || 'local:ios-speech',
  );
  const [voiceApproval, setVoiceApproval] = useState<boolean>(
    () => getPref(PREF_KEYS.voiceApproval) !== '0',
  );
  const [continuousMode, setContinuousMode] = useState<boolean>(
    () => getPref(PREF_KEYS.voiceContinuous) === '1',
  );
  const [geminiLiveEnabled, setGeminiLiveEnabled] = useState<boolean>(
    () => getPref(PREF_KEYS.voiceGeminiLive) !== '0',
  );
  const [autoSafeEnabled, setAutoSafeEnabled] = useState<boolean>(
    () => getVoiceTurnMode() === 'autoSafe',
  );

  useEffect(() => {
    let alive = true;
    const loadModels = (showSpinner: boolean) => {
      if (showSpinner) setLoading(true);
      setDiagnostics(loadVoiceDiagnostics());
      client
        .getVoiceModels()
        .then((res) => {
          if (!alive) return;
          setCatalog(res);
          // Se o usuário ainda não escolheu uma voz e o PC tem Edge Neural grátis, seleciona automaticamente.
          if (!getPref(PREF_KEYS.voiceTtsModel) && res.edgeTtsAvailable) {
            setTtsModelId('edge:pt-BR-FranciscaNeural');
          }
        })
        .catch(() => {
          if (!alive) return;
          if (showSpinner) setCatalog(null);
        })
        .finally(() => {
          if (alive && showSpinner) setLoading(false);
        });
    };
    loadModels(true);
    client
      .bootstrap()
      .then((b) => {
        if (alive) setAgentModels(b.models || []);
      })
      .catch(() => undefined);
    const off = onNativeLifecycle((state) => {
      if (state === 'active') loadModels(false);
    });
    return () => {
      alive = false;
      off();
    };
  }, [client]);

  const ttsList = catalog?.ttsModels ?? [];
  const sttList = catalog?.sttModels ?? [];
  const currentTts = ttsList.find((m) => m.id === ttsModelId) ?? ttsList[0] ?? null;
  const currentStt = sttList.find((m) => m.id === sttModelId) ?? sttList[0] ?? null;

  const chooseTts = (m: VoiceModelInfo) => {
    setTtsModelId(m.id);
    setPref(PREF_KEYS.voiceTtsModel, m.id);
    app.haptic('selection');
    setPicker(null);
    app.toast(`Voz: ${m.label}${m.isLocal ? ' (Sem limite)' : m.isFree ? ' (Grátis)' : ''}`, 'success');
  };

  const chooseStt = (m: VoiceModelInfo) => {
    setSttModelId(m.id);
    setPref(PREF_KEYS.voiceSttModel, m.id);
    nativeVoiceSetConfig({ useCloudStt: m.id !== 'local:ios-speech' });
    app.haptic('selection');
    setPicker(null);
    app.toast(`Transcrição: ${m.label}${m.isLocal ? ' (Sem limite)' : m.isFree ? ' (Grátis)' : ''}`, 'success');
  };

  const toggleVoiceApproval = () => {
    const next = !voiceApproval;
    setVoiceApproval(next);
    setPref(PREF_KEYS.voiceApproval, next ? '1' : '0');
    app.haptic('selection');
  };

  const toggleContinuousMode = () => {
    const next = !continuousMode;
    setContinuousMode(next);
    setPref(PREF_KEYS.voiceContinuous, next ? '1' : '0');
    nativeVoiceSetConfig({ continuousMode: next });
    app.haptic('selection');
  };

  const toggleGeminiLive = () => {
    const next = !geminiLiveEnabled;
    setGeminiLiveEnabled(next);
    setPref(PREF_KEYS.voiceGeminiLive, next ? '1' : '0');
    nativeVoiceSetConfig({
      preferGeminiLive: next && Boolean(catalog?.geminiLiveAvailable),
    });
    app.haptic('selection');
  };

  const toggleAutoSafe = () => {
    const next = !autoSafeEnabled;
    setAutoSafeEnabled(next);
    const nextMode = next ? 'autoSafe' : 'default';
    setPref(PREF_KEYS.turnMode, nextMode);
    nativeVoiceSetConfig({ turnMode: nextMode });
    app.haptic('selection');
    app.toast(
      next
        ? 'Modo Autônomo (com travas) ativado para voz e chat.'
        : 'Modo Padrão restaurado — ações pedem confirmação.',
      'info',
    );
  };

  const chooseGeminiVoice = (voiceId: string) => {
    setGeminiVoice(voiceId);
    setPref(PREF_KEYS.voiceGeminiVoice, voiceId);
    app.haptic('selection');
    setPicker(null);
    app.toast(`Voz Gemini 4 Live: ${voiceId}`, 'success');
  };

  const chooseOrbStyle = (styleId: string) => {
    setOrbStyle(styleId);
    setPref(PREF_KEYS.voiceOrbStyle, styleId);
    nativeVoiceSetConfig({ orbStyle: styleId });
    app.haptic('selection');
    setPicker(null);
    const label = ORB_STYLES.find((s) => s.id === styleId)?.label || styleId;
    app.toast(`Estilo do Orb: ${label}`, 'success');
  };

  const chooseAgentModel = (id: string) => {
    setAgentModel(id);
    setPref(PREF_KEYS.voiceModel, id);
    app.haptic('selection');
    setPicker(null);
  };

  const chooseNarrationMode = (mode: VoiceNarrationMode) => {
    setNarrationMode(mode);
    setPref(PREF_KEYS.voiceNarration, mode);
    nativeVoiceSetConfig({ narrationMode: mode });
    app.haptic('selection');
    setPicker(null);
    const label = NARRATION_MODES.find((m) => m.id === mode)?.label || mode;
    app.toast(`Narração da voz: ${label}`, 'success');
  };

  const testVoice = async () => {
    if (testing) return;
    setTesting(true);
    const sample = 'Olá! Este é o modo de voz do Zerith pronto para ajudar na sua rede.';
    try {
      if (ttsModelId === 'local:ios-speech') {
        nativeVoiceSpeak(sample);
        app.toast('Testando voz nativa do iPhone', 'info');
      } else {
        const res = await client.voiceTts({ text: sample, model: ttsModelId });
        if (res.audioBase64) {
          nativeVoicePlayAudio(res.audioBase64, sample);
          app.toast(`Reproduzindo ${currentTts?.label || ttsModelId}`, 'success');
        } else {
          nativeVoiceSpeak(sample);
          app.toast('Áudio vazio — usando voz nativa do iPhone', 'warning');
        }
      }
    } catch (err) {
      nativeVoiceSpeak(sample);
      if (isRateLimitError(err)) {
        app.toast('Limite de requisições atingido neste modelo — usando voz nativa do iPhone', 'warning');
      } else if (ttsModelId.startsWith('edge:')) {
        app.toast('Instale "pip install edge-tts" no PC para usar voz neural grátis — usando iPhone', 'warning');
      } else {
        app.toast('OpenRouter indisponível — usando voz nativa do iPhone', 'warning');
      }
    } finally {
      setTesting(false);
    }
  };

  const listForPicker = picker === 'tts' ? ttsList : picker === 'stt' ? sttList : [];

  const renderBadges = (m: VoiceModelInfo | null) => {
    if (!m) return null;
    return (
      <>
        {m.isFree ? <span style={freeBadgeStyle}>GRÁTIS</span> : <span style={paidBadgeStyle}>PAGO</span>}
        {m.isLocal ? <span style={localBadgeStyle}>SEM LIMITE</span> : null}
      </>
    );
  };

  return (
    <section className="settings-section" aria-labelledby="sec-voice">
      <div className="settings-section-head">
        <h2 id="sec-voice" className="settings-section-title">
          Modo de Voz
        </h2>
        <span
          style={{
            fontSize: 11,
            fontWeight: 500,
            color: loading
              ? 'var(--label-tertiary)'
              : catalog?.edgeTtsAvailable || catalog?.configured
                ? 'var(--ok-text)'
                : 'var(--label-secondary)',
          }}
        >
          {loading
            ? 'Carregando…'
            : catalog?.geminiLiveAvailable && geminiLiveEnabled
              ? 'Gemini Live pronto'
              : catalog?.conciergeProvider
                ? `Concierge (${catalog.conciergeProvider})`
                : catalog?.edgeTtsAvailable
                  ? 'Neural PC pronto'
                  : catalog?.configured
                    ? 'OpenRouter pronto'
                    : 'Voz local'}
        </span>
      </div>

      <div className="settings-card glass">
        <div className="setting-row">
          <span className="setting-label-icon" aria-hidden="true">
            <Radio size={16} />
          </span>
          <div className="setting-row-text">
            <strong className="setting-label" id="voice-gemini-live-label" style={labelWithBadgesStyle}>
              <span>Gemini Live (Full-Duplex ~300 ms)</span>
              <span style={catalog?.geminiLiveAvailable ? freeBadgeStyle : localBadgeStyle}>
                {catalog?.geminiLiveAvailable ? 'PRONTA' : 'CHAVE NO PC'}
              </span>
            </strong>
            <p className="setting-desc">
              {catalog?.geminiLiveAvailable
                ? geminiLiveEnabled
                  ? 'Conversa natural em tempo real via token efêmero; ações técnicas vão ao Zerith.'
                  : 'Desativado — usando modo Concierge + voz neural / iPhone.'
                : 'Configure GEMINI_API_KEY no PC para ativar voz Full-Duplex (fallback automático ativo).'}
            </p>
          </div>
          <button
            type="button"
            role="switch"
            aria-checked={geminiLiveEnabled}
            aria-labelledby="voice-gemini-live-label"
            className={`switch ${geminiLiveEnabled ? 'is-on' : ''}`}
            onClick={toggleGeminiLive}
          >
            <span className="switch-thumb" />
          </button>
        </div>

        <div className="setting-divider" role="separator" />

        <button
          type="button"
          className="setting-row setting-row--link"
          style={linkRowStyle}
          onClick={() => setPicker('geminiVoice')}
        >
          <span className="setting-label-icon" aria-hidden="true">
            <Radio size={16} />
          </span>
          <span className="setting-row-text">
            <span className="setting-label">Voz do Gemini 4 Live</span>
            <span className="setting-desc" style={{ display: 'block' }}>
              {GEMINI_LIVE_VOICES.find((v) => v.id === geminiVoice)?.label || geminiVoice} · usada na sessão Full-Duplex
            </span>
          </span>
          <ChevronRight size={16} className="picker-chev" aria-hidden="true" />
        </button>

        <div className="setting-divider" role="separator" />

        <button
          type="button"
          className="setting-row setting-row--link"
          style={linkRowStyle}
          onClick={() => setPicker('orbStyle')}
        >
          <span className="setting-label-icon" aria-hidden="true">
            <Radio size={16} />
          </span>
          <span className="setting-row-text">
            <span className="setting-label">Estilo do Orb (Metal)</span>
            <span className="setting-desc" style={{ display: 'block' }}>
              {ORB_STYLES.find((s) => s.id === orbStyle)?.label || orbStyle} · toque no título do orb para alternar
            </span>
          </span>
          <ChevronRight size={16} className="picker-chev" aria-hidden="true" />
        </button>

        <div className="setting-divider" role="separator" />

        <button
          type="button"
          className="setting-row setting-row--link"
          style={linkRowStyle}
          onClick={() => setPicker('agent')}
          disabled={!agentModels.length}
        >
          <span className="setting-label-icon" aria-hidden="true">
            <Cpu size={16} />
          </span>
          <span className="setting-row-text">
            <span className="setting-label">Modelo das tarefas por voz</span>
            <span className="setting-desc" style={{ display: 'block' }}>
              {agentModel ? agentModels.find((m) => m.id === agentModel)?.label || agentModel : 'O mesmo do computador'}
            </span>
          </span>
          <ChevronRight size={16} className="picker-chev" aria-hidden="true" />
        </button>

        <div className="setting-divider" role="separator" />

        <button
          type="button"
          className="setting-row setting-row--link"
          style={linkRowStyle}
          onClick={() => setPicker('narration')}
        >
          <span className="setting-label-icon" aria-hidden="true">
            <Activity size={16} />
          </span>
          <span className="setting-row-text">
            <span className="setting-label">Narração da voz</span>
            <span className="setting-desc" style={{ display: 'block' }}>
              {NARRATION_MODES.find((m) => m.id === narrationMode)?.label || narrationMode}
            </span>
          </span>
          <ChevronRight size={16} className="picker-chev" aria-hidden="true" />
        </button>

        <div className="setting-divider" role="separator" />

        <button
          type="button"
          className="setting-row setting-row--link"
          style={linkRowStyle}
          onClick={() => setPicker('tts')}
          disabled={!ttsList.length}
        >
          <span className="setting-label-icon" aria-hidden="true">
            <Volume2 size={16} />
          </span>
          <span className="setting-row-text">
            <span className="setting-label" style={labelWithBadgesStyle}>
              <span>Voz (TTS)</span>
              {renderBadges(currentTts)}
            </span>
            <span className="setting-desc" style={{ display: 'block' }}>
              {currentTts ? `${currentTts.label} · ${currentTts.priceLabel}` : ttsModelId === 'local:ios-speech' ? 'Voz nativa do iPhone · Sem limite' : ttsModelId}
            </span>
          </span>
          <ChevronRight size={16} className="picker-chev" aria-hidden="true" />
        </button>

        <div className="setting-divider" role="separator" />

        <button
          type="button"
          className="setting-row setting-row--link"
          style={linkRowStyle}
          onClick={() => setPicker('stt')}
          disabled={!sttList.length}
        >
          <span className="setting-label-icon" aria-hidden="true">
            <Mic size={16} />
          </span>
          <span className="setting-row-text">
            <span className="setting-label" style={labelWithBadgesStyle}>
              <span>Transcrição (STT)</span>
              {renderBadges(currentStt)}
            </span>
            <span className="setting-desc" style={{ display: 'block' }}>
              {currentStt ? `${currentStt.label} · ${currentStt.priceLabel}` : sttModelId === 'local:ios-speech' ? 'Apple Speech pt-BR · Sem limite' : sttModelId}
            </span>
          </span>
          <ChevronRight size={16} className="picker-chev" aria-hidden="true" />
        </button>

        <div className="setting-divider" role="separator" />

        <div className="setting-row">
          <span className="setting-label-icon" aria-hidden="true">
            <InfinityIcon size={16} />
          </span>
          <div className="setting-row-text">
            <strong className="setting-label" id="voice-continuous-label">
              Mãos livres
            </strong>
            <p className="setting-desc">
              {continuousMode
                ? 'Sempre em escuta enquanto a voz estiver aberta: em silêncio, espera você dizer "Zerith". Funciona com a tela bloqueada.'
                : 'Liga sozinho com fone de ouvido. No alto-falante, a voz pausa depois de 45 s em silêncio.'}
            </p>
          </div>
          <button
            type="button"
            role="switch"
            aria-checked={continuousMode}
            aria-labelledby="voice-continuous-label"
            className={`switch ${continuousMode ? 'is-on' : ''}`}
            onClick={toggleContinuousMode}
          >
            <span className="switch-thumb" />
          </button>
        </div>

        <div className="setting-divider" role="separator" />

        <div className="setting-row">
          <span className="setting-label-icon" aria-hidden="true">
            <ShieldCheck size={16} />
          </span>
          <div className="setting-row-text">
            <strong className="setting-label" id="voice-autosafe-label" style={labelWithBadgesStyle}>
              <span>Modo Autônomo (com travas)</span>
              <span style={autoSafeEnabled ? freeBadgeStyle : localBadgeStyle}>
                {autoSafeEnabled ? 'ATIVO' : 'PADRÃO'}
              </span>
            </strong>
            <p className="setting-desc">
              {autoSafeEnabled
                ? 'SSH/OLT rotineiros (inclusive login com senha do cofre em terminal de rede), edições e MCP rodam direto; reboot, reset, delete, rm -rf, credenciais locais e configs críticas ainda pedem a sua aprovação.'
                : 'Ative para evitar aprovações repetitivas em voz e chat mantendo travas de segurança contra comandos destrutivos.'}
            </p>
          </div>
          <button
            type="button"
            role="switch"
            aria-checked={autoSafeEnabled}
            aria-labelledby="voice-autosafe-label"
            className={`switch ${autoSafeEnabled ? 'is-on' : ''}`}
            onClick={toggleAutoSafe}
          >
            <span className="switch-thumb" />
          </button>
        </div>

        <div className="setting-divider" role="separator" />

        <div className="setting-row">
          <span className="setting-label-icon" aria-hidden="true">
            <ShieldAlert size={16} />
          </span>
          <div className="setting-row-text">
            <strong className="setting-label" id="voice-approval-label">
              Aprovação por voz
            </strong>
            <p className="setting-desc">
              {voiceApproval
                ? 'Diga "aprovar" ou "cancelar". Ação crítica só roda com a palavra "confirmo".'
                : 'Desativada — toda aprovação exige toque no botão.'}
            </p>
          </div>
          <button
            type="button"
            role="switch"
            aria-checked={voiceApproval}
            aria-labelledby="voice-approval-label"
            className={`switch ${voiceApproval ? 'is-on' : ''}`}
            onClick={toggleVoiceApproval}
          >
            <span className="switch-thumb" />
          </button>
        </div>

        <div className="setting-divider" role="separator" />

        <button
          type="button"
          className="setting-row setting-row--link"
          style={linkRowStyle}
          onClick={testVoice}
          disabled={testing}
        >
          <span className="setting-label-icon" aria-hidden="true">
            {testing ? <Loader2 size={16} className="spin" /> : <Play size={15} />}
          </span>
          <span className="setting-row-text">
            <span className="setting-label">Testar voz selecionada</span>
            <span className="setting-desc" style={{ display: 'block' }}>
              {catalog?.configured
                ? 'Chave OpenRouter protegida no PC, com fallback automático para o iPhone.'
                : 'Fallback local ativo; configure a OpenRouter no PC para usar vozes neurais.'}
            </span>
          </span>
          <ChevronRight size={16} className="picker-chev" aria-hidden="true" />
        </button>

        <div className="setting-divider" role="separator" />

        <button
          type="button"
          className="setting-row setting-row--link"
          style={linkRowStyle}
          onClick={() => setDiagnostics(loadVoiceDiagnostics())}
        >
          <span className="setting-label-icon" aria-hidden="true">
            <Activity size={16} />
          </span>
          <span className="setting-row-text">
            <span className="setting-label">Diagnóstico de latência (local)</span>
            <span className="setting-desc" style={{ display: 'block' }}>
              {formatVoiceMetrics(diagnostics)}
            </span>
            <span className="setting-desc" style={{ display: 'block', fontSize: 11 }}>
              Marcos falados {diagnostics.narrationSent} · toque para atualizar
            </span>
          </span>
          <ChevronRight size={16} className="picker-chev" aria-hidden="true" />
        </button>
      </div>

      {picker === 'agent' ? (
        <ModelPickerSheet
          models={[{ id: '', label: 'O mesmo do computador', provider: 'Padrão' }, ...agentModels]}
          selected={agentModel}
          onSelect={chooseAgentModel}
          onClose={() => setPicker(null)}
          title="Modelo das tarefas por voz"
          eyebrow="Voz"
          description="Consultas rápidas de rede funcionam bem no Modo Rede, se você já o configurou no computador."
        />
      ) : picker === 'narration' ? (
        <BottomSheet
          dismissible
          ariaLabel="Narração da voz"
          initialFocus=".picker-item.is-selected, .picker-item"
          className="sheet--picker"
          layerClassName="sheet-layer--picker"
          onDismiss={() => setPicker(null)}
        >
          <div className="picker-head">
            <span className="eyebrow">Fala durante a tarefa</span>
            <h2 className="picker-title">O que o Zerith fala</h2>
            <p className="picker-desc">
              O andamento aparece sempre na tela. Para ouvir, pergunte “como está?”.
            </p>
          </div>
          <div className="picker-list" role="listbox" aria-label="Modos de narração">
            {NARRATION_MODES.map((m) => {
              const active = narrationMode === m.id;
              return (
                <button
                  key={m.id}
                  type="button"
                  role="option"
                  aria-selected={active}
                  className={`picker-item picker-item--model ${active ? 'is-selected' : ''}`}
                  onClick={() => chooseNarrationMode(m.id)}
                >
                  <span className="picker-item-icon picker-item-icon--model" aria-hidden="true">
                    <Activity size={16} />
                  </span>
                  <span className="picker-item-text">
                    <strong>{m.label}</strong>
                    <small>{m.note}</small>
                  </span>
                  {active ? (
                    <span className="picker-check" aria-hidden="true">
                      <Check size={15} strokeWidth={2.6} />
                    </span>
                  ) : (
                    <ChevronRight size={16} className="picker-chev" aria-hidden="true" />
                  )}
                </button>
              );
            })}
          </div>
          <div className="sheet-safe-space" />
        </BottomSheet>
      ) : picker === 'orbStyle' ? (
        <BottomSheet
          dismissible
          ariaLabel="Estilo do Orb (Metal)"
          initialFocus=".picker-item.is-selected, .picker-item"
          className="sheet--picker"
          layerClassName="sheet-layer--picker"
          onDismiss={() => setPicker(null)}
        >
          <div className="picker-head">
            <span className="eyebrow">AIOrb · Metal 60–120 fps</span>
            <h2 className="picker-title">Escolha o estilo visual do orb</h2>
            <p className="picker-desc">
              Você também pode tocar no título no topo da tela de voz para alternar na hora.
            </p>
          </div>
          <div className="picker-list" role="listbox" aria-label="Estilos do orb">
            {ORB_STYLES.map((s) => {
              const active = orbStyle === s.id;
              return (
                <button
                  key={s.id}
                  type="button"
                  role="option"
                  aria-selected={active}
                  className={`picker-item picker-item--model ${active ? 'is-selected' : ''}`}
                  onClick={() => chooseOrbStyle(s.id)}
                >
                  <span className="picker-item-icon picker-item-icon--model" aria-hidden="true">
                    <Radio size={16} />
                  </span>
                  <span className="picker-item-text">
                    <strong>{s.label}</strong>
                    <small>{s.note}</small>
                  </span>
                  {active ? (
                    <span className="picker-check" aria-hidden="true">
                      <Check size={15} strokeWidth={2.6} />
                    </span>
                  ) : (
                    <ChevronRight size={16} className="picker-chev" aria-hidden="true" />
                  )}
                </button>
              );
            })}
          </div>
          <div className="sheet-safe-space" />
        </BottomSheet>
      ) : picker === 'geminiVoice' ? (
        <BottomSheet
          dismissible
          ariaLabel="Voz do Gemini 4 Live"
          initialFocus=".picker-item.is-selected, .picker-item"
          className="sheet--picker"
          layerClassName="sheet-layer--picker"
          onDismiss={() => setPicker(null)}
        >
          <div className="picker-head">
            <span className="eyebrow">Gemini 4 Live · Full-Duplex</span>
            <h2 className="picker-title">Escolha a voz ao vivo</h2>
            <p className="picker-desc">
              Aplicada na próxima conexão Live. Todas as vozes falam português brasileiro naturalmente.
            </p>
          </div>
          <div className="picker-list" role="listbox" aria-label="Vozes do Gemini 4 Live">
            {GEMINI_LIVE_VOICES.map((v) => {
              const active = geminiVoice === v.id;
              return (
                <button
                  key={v.id}
                  type="button"
                  role="option"
                  aria-selected={active}
                  className={`picker-item picker-item--model ${active ? 'is-selected' : ''}`}
                  onClick={() => chooseGeminiVoice(v.id)}
                >
                  <span className="picker-item-icon picker-item-icon--model" aria-hidden="true">
                    <Radio size={16} />
                  </span>
                  <span className="picker-item-text">
                    <strong>{v.label}</strong>
                    <small>{v.note}</small>
                  </span>
                  {active ? (
                    <span className="picker-check" aria-hidden="true">
                      <Check size={15} strokeWidth={2.6} />
                    </span>
                  ) : (
                    <ChevronRight size={16} className="picker-chev" aria-hidden="true" />
                  )}
                </button>
              );
            })}
          </div>
          <div className="sheet-safe-space" />
        </BottomSheet>
      ) : picker !== null ? (
        <BottomSheet
          dismissible
          ariaLabel={picker === 'tts' ? 'Modelos de Voz (TTS)' : 'Modelos de Transcrição (STT)'}
          initialFocus=".picker-item.is-selected, .picker-item"
          className="sheet--picker"
          layerClassName="sheet-layer--picker"
          onDismiss={() => setPicker(null)}
        >
          <div className="picker-head">
            <span className="eyebrow">{picker === 'tts' ? 'Saída de áudio' : 'Entrada de áudio'}</span>
            <h2 className="picker-title">
              {picker === 'tts' ? 'Modelos de Voz (TTS)' : 'Modelos de Transcrição (STT)'}
            </h2>
            <p className="picker-desc">
              {picker === 'stt' && catalog?.sttNote
                ? catalog.sttNote
                : picker === 'tts'
                  ? 'A voz nativa do iPhone não tem limite de requisições. Modelos OpenRouter grátis podem sofrer limite por minuto.'
                  : 'Escolha entre o reconhecimento nativo do iOS ou modelos de transcrição na nuvem.'}
            </p>
          </div>
          <div className="picker-list" role="listbox" aria-label={picker === 'tts' ? 'Modelos de voz disponíveis' : 'Modelos de transcrição disponíveis'}>
            {listForPicker.map((m) => {
              const active = (picker === 'tts' ? ttsModelId : sttModelId) === m.id;
              return (
                <button
                  key={m.id}
                  type="button"
                  role="option"
                  aria-selected={active}
                  className={`picker-item picker-item--model ${active ? 'is-selected' : ''}`}
                  onClick={() => (picker === 'tts' ? chooseTts(m) : chooseStt(m))}
                >
                  <span className="picker-item-icon picker-item-icon--model" aria-hidden="true">
                    {picker === 'tts' ? <Volume2 size={16} /> : <Mic size={16} />}
                  </span>
                  <span className="picker-item-text">
                    <strong style={{ flexWrap: 'wrap' }}>
                      <span>{m.label}</span>
                      {renderBadges(m)}
                    </strong>
                    <small style={{ color: m.isFree ? 'var(--ok-text)' : 'var(--warn-text)', fontWeight: 550 }}>
                      {m.priceLabel}
                    </small>
                    <small>{m.note}</small>
                    <small className="mono">{m.id}</small>
                  </span>
                  {active ? (
                    <span className="picker-check" aria-hidden="true">
                      <Check size={15} strokeWidth={2.6} />
                    </span>
                  ) : (
                    <ChevronRight size={16} className="picker-chev" aria-hidden="true" />
                  )}
                </button>
              );
            })}
          </div>
          <div className="sheet-safe-space" />
        </BottomSheet>
      ) : null}
    </section>
  );
}

const linkRowStyle = {
  width: '100%',
  textAlign: 'left',
} as const;

const labelWithBadgesStyle = {
  display: 'inline-flex',
  alignItems: 'center',
  gap: 6,
  flexWrap: 'wrap',
} as const;

const freeBadgeStyle = {
  display: 'inline-flex',
  alignItems: 'center',
  height: 17,
  fontSize: 10,
  fontWeight: 700,
  letterSpacing: '0.04em',
  padding: '0 6px',
  borderRadius: 999,
  background: 'var(--ok-soft)',
  color: 'var(--ok-text)',
} as const;

const paidBadgeStyle = {
  display: 'inline-flex',
  alignItems: 'center',
  height: 17,
  fontSize: 10,
  fontWeight: 700,
  letterSpacing: '0.04em',
  padding: '0 6px',
  borderRadius: 999,
  background: 'var(--warn-soft)',
  color: 'var(--warn-text)',
} as const;

const localBadgeStyle = {
  display: 'inline-flex',
  alignItems: 'center',
  height: 17,
  fontSize: 10,
  fontWeight: 700,
  letterSpacing: '0.04em',
  padding: '0 6px',
  borderRadius: 999,
  background: 'var(--layer-2)',
  border: '1px solid var(--line)',
  color: 'var(--label-secondary)',
} as const;
