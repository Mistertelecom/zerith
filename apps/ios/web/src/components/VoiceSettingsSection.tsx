import { useEffect, useState } from 'react';
import { Check, ChevronRight, Loader2, Mic, ShieldAlert, Volume2 } from 'lucide-react';
import { useApp } from '../app-context';
import { BottomSheet } from './Sheet';
import { nativeVoicePlayAudio, nativeVoiceSetConfig, nativeVoiceSpeak } from '../lib/bridge';
import { getPref, PREF_KEYS, setPref } from '../lib/storage';
import type { VoiceModelInfo, VoiceModelsResponse } from '../lib/types';

export function VoiceSettingsSection() {
  const app = useApp();
  const client = app.client;
  const [catalog, setCatalog] = useState<VoiceModelsResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [picker, setPicker] = useState<'tts' | 'stt' | null>(null);
  const [testing, setTesting] = useState(false);

  const [ttsModelId, setTtsModelId] = useState<string>(
    () => getPref(PREF_KEYS.voiceTtsModel) || 'fish-audio/s3-pro:free',
  );
  const [sttModelId, setSttModelId] = useState<string>(
    () => getPref(PREF_KEYS.voiceSttModel) || 'local:ios-speech',
  );
  const [voiceApproval, setVoiceApproval] = useState<boolean>(
    () => getPref(PREF_KEYS.voiceApproval) !== '0',
  );

  useEffect(() => {
    let alive = true;
    setLoading(true);
    client
      .getVoiceModels()
      .then((res) => {
        if (!alive) return;
        setCatalog(res);
      })
      .catch(() => {
        if (!alive) return;
        setCatalog(null);
      })
      .finally(() => {
        if (alive) setLoading(false);
      });
    return () => {
      alive = false;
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
    app.toast(`Voz: ${m.label}${m.isFree ? ' (Grátis)' : ''}`, 'success');
  };

  const chooseStt = (m: VoiceModelInfo) => {
    setSttModelId(m.id);
    setPref(PREF_KEYS.voiceSttModel, m.id);
    nativeVoiceSetConfig({ useCloudStt: m.id !== 'local:ios-speech' });
    app.haptic('selection');
    setPicker(null);
    app.toast(`Transcrição: ${m.label}${m.isFree ? ' (Grátis)' : ''}`, 'success');
  };

  const toggleVoiceApproval = () => {
    const next = !voiceApproval;
    setVoiceApproval(next);
    setPref(PREF_KEYS.voiceApproval, next ? '1' : '0');
    app.haptic('selection');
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
        }
      }
    } catch {
      nativeVoiceSpeak(sample);
      app.toast('OpenRouter indisponível — usando voz nativa do iPhone', 'warning');
    } finally {
      setTesting(false);
    }
  };

  const listForPicker = picker === 'tts' ? ttsList : picker === 'stt' ? sttList : [];

  return (
    <section className="settings-section" aria-labelledby="sec-voice">
      <div className="settings-section-head">
        <h2 id="sec-voice" className="settings-section-title">
          Modo de Voz
        </h2>
        <span className="settings-section-meta">
          {loading ? 'Carregando…' : catalog?.configured ? 'OpenRouter ok' : 'Voz local'}
        </span>
      </div>

      <div className="settings-card">
        <button
          type="button"
          className="settings-row settings-row--button"
          onClick={() => setPicker('tts')}
          disabled={!ttsList.length}
        >
          <span className="settings-row-icon" aria-hidden="true">
            <Volume2 size={17} strokeWidth={1.75} />
          </span>
          <span className="settings-row-body">
            <span className="settings-row-title" style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
              <span>Voz (TTS)</span>
              {currentTts?.isFree ? (
                <span style={freeBadgeStyle}>GRÁTIS</span>
              ) : null}
            </span>
            <span className="settings-row-sub">
              {currentTts ? `${currentTts.label} · ${currentTts.priceLabel}` : ttsModelId}
            </span>
          </span>
          <ChevronRight size={16} className="settings-row-chev" aria-hidden="true" />
        </button>

        <button
          type="button"
          className="settings-row settings-row--button"
          onClick={() => setPicker('stt')}
          disabled={!sttList.length}
        >
          <span className="settings-row-icon" aria-hidden="true">
            <Mic size={17} strokeWidth={1.75} />
          </span>
          <span className="settings-row-body">
            <span className="settings-row-title" style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
              <span>Transcrição (STT)</span>
              {currentStt?.isFree ? (
                <span style={freeBadgeStyle}>GRÁTIS</span>
              ) : null}
            </span>
            <span className="settings-row-sub">
              {currentStt ? `${currentStt.label} · ${currentStt.priceLabel}` : sttModelId}
            </span>
          </span>
          <ChevronRight size={16} className="settings-row-chev" aria-hidden="true" />
        </button>

        <button
          type="button"
          className="settings-row settings-row--button"
          onClick={toggleVoiceApproval}
        >
          <span className="settings-row-icon" aria-hidden="true">
            <ShieldAlert size={17} strokeWidth={1.75} />
          </span>
          <span className="settings-row-body">
            <span className="settings-row-title">Aprovação por voz</span>
            <span className="settings-row-sub">
              {voiceApproval
                ? 'Ativa para ações simples (ex.: "aprovar"/"cancelar"). Críticas pedem toque.'
                : 'Desativada — toda aprovação exige toque no botão.'}
            </span>
          </span>
          <span
            aria-hidden="true"
            style={{
              fontSize: 12,
              fontWeight: 600,
              color: voiceApproval ? 'var(--ok-text)' : 'var(--label-tertiary)',
            }}
          >
            {voiceApproval ? 'ON' : 'OFF'}
          </span>
        </button>

        <button
          type="button"
          className="settings-row settings-row--button"
          onClick={testVoice}
          disabled={testing}
        >
          <span className="settings-row-icon" aria-hidden="true">
            {testing ? <Loader2 size={16} className="spin" /> : <Volume2 size={16} strokeWidth={1.75} />}
          </span>
          <span className="settings-row-body">
            <span className="settings-row-title">Testar voz selecionada</span>
            <span className="settings-row-sub">
              {catalog?.configured
                ? 'A chave OpenRouter fica só no seu PC (fallback automático para o iPhone).'
                : 'Configure a OpenRouter no PC para usar as vozes neurais; fallback local ativo.'}
            </span>
          </span>
        </button>
      </div>

      {picker !== null ? (
        <BottomSheet
          dismissible
          ariaLabel={picker === 'tts' ? 'Modelos de Voz (TTS)' : 'Modelos de Transcrição (STT)'}
          onDismiss={() => setPicker(null)}
        >
          <div style={{ display: 'flex', flexDirection: 'column', gap: 8, paddingBottom: 8 }}>
            <h3 style={{ margin: '0 0 4px', fontSize: 16, fontWeight: 600 }}>
              {picker === 'tts' ? 'Modelos de Voz (TTS)' : 'Modelos de Transcrição (STT)'}
            </h3>
            {picker === 'stt' && catalog?.sttNote ? (
              <p style={{ margin: '0 0 6px', fontSize: 12.5, lineHeight: 1.45, color: 'var(--label-secondary)' }}>
                {catalog.sttNote}
              </p>
            ) : null}
            {listForPicker.map((m) => {
              const active = (picker === 'tts' ? ttsModelId : sttModelId) === m.id;
              return (
                <button
                  key={m.id}
                  type="button"
                  onClick={() => (picker === 'tts' ? chooseTts(m) : chooseStt(m))}
                  style={{
                    textAlign: 'left',
                    padding: '12px 14px',
                    borderRadius: 12,
                    background: active ? 'rgba(255,255,255,0.09)' : 'rgba(255,255,255,0.035)',
                    border: active ? '1px solid rgba(255,255,255,0.28)' : '1px solid var(--line)',
                    color: 'var(--label-primary)',
                    display: 'flex',
                    alignItems: 'flex-start',
                    gap: 10,
                  }}
                >
                  <div style={{ flex: 1, minWidth: 0 }}>
                    <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                      <span style={{ fontSize: 14, fontWeight: 600 }}>{m.label}</span>
                      {m.isFree ? <span style={freeBadgeStyle}>GRÁTIS</span> : <span style={paidBadgeStyle}>PAGO</span>}
                      {m.isLocal ? <span style={localBadgeStyle}>OFFLINE</span> : null}
                    </div>
                    <div style={{ fontSize: 12, color: m.isFree ? 'var(--ok-text)' : 'var(--warn-text)', marginTop: 3, fontWeight: 600 }}>
                      {m.priceLabel}
                    </div>
                    <div style={{ fontSize: 12, color: 'var(--label-secondary)', marginTop: 2, lineHeight: 1.35 }}>
                      {m.note}
                    </div>
                    <div style={{ fontSize: 11, color: 'var(--label-tertiary)', marginTop: 3, fontFamily: 'var(--mono)' }}>
                      {m.id}
                    </div>
                  </div>
                  {active ? <Check size={17} style={{ flexShrink: 0, marginTop: 2 }} /> : null}
                </button>
              );
            })}
          </div>
        </BottomSheet>
      ) : null}
    </section>
  );
}

const freeBadgeStyle = {
  fontSize: 10,
  fontWeight: 700,
  letterSpacing: 0.4,
  padding: '2px 6px',
  borderRadius: 999,
  background: 'var(--ok-soft)',
  color: 'var(--ok-text)',
} as const;

const paidBadgeStyle = {
  fontSize: 10,
  fontWeight: 700,
  letterSpacing: 0.4,
  padding: '2px 6px',
  borderRadius: 999,
  background: 'var(--warn-soft)',
  color: 'var(--warn-text)',
} as const;

const localBadgeStyle = {
  fontSize: 10,
  fontWeight: 700,
  letterSpacing: 0.4,
  padding: '2px 6px',
  borderRadius: 999,
  background: 'rgba(255,255,255,0.08)',
  color: 'var(--label-secondary)',
} as const;
