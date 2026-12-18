import { useCallback, useEffect, useRef, useState } from 'react';
import { Fingerprint, Loader2, LockKeyhole, TriangleAlert } from 'lucide-react';
import { useApp } from '../app-context';
import { authButtonLabel, hasNativeBridge } from '../lib/bridge';
import { BrandMark, Wordmark } from './Brand';

/**
 * Overlay de bloqueio do app (v1.2). Cobre TODO o conteúdo (inclusive sheets)
 * com o fundo do desktop e a marca Z. Aparece ao abrir com `zerith.appLock=1`
 * e ao voltar do segundo plano (o App monta o lock em inactive/background).
 * No app nativo chama `authenticate` (Face ID / Touch ID / senha do aparelho);
 * sem bridge (navegador/preview) usa liberação local explícita.
 */
export function AppLock() {
  const app = useApp();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const autoPromptedRef = useRef(false);
  const bridge = hasNativeBridge();
  const label = authButtonLabel(app.biometryType);

  // Se o bloqueio for desligado em outro fluxo, garante estado limpo.
  useEffect(() => {
    if (!app.appLockEnabled) setError(null);
  }, [app.appLockEnabled]);

  const attempt = useCallback(
    async () => {
      if (busy) return;
      setBusy(true);
      setError(null);
      try {
        const res = await app.unlock();
        if (!res.ok) {
          if (res.code === 'cancelled') {
            // usuário cancelou o prompt: mantém o bloqueio, sem mensagem de erro
            setError(null);
          } else if (res.code === 'unavailable') {
            setError(
              'Biometria ou senha indisponível neste aparelho. Reative o Face ID, o Touch ID ou a senha nos Ajustes do iPhone e tente novamente.',
            );
          } else if (res.code === 'denied') {
            setError('Não foi possível confirmar sua identidade. Tente novamente.');
          } else {
            setError(res.message || 'Não foi possível desbloquear. Tente novamente.');
          }
        } else {
          app.haptic('success');
        }
      } finally {
        setBusy(false);
      }
    },
    [app, busy],
  );

  // Dispara o prompt nativo de Face ID / Touch ID uma única vez ao montar visível.
  useEffect(() => {
    if (!bridge || autoPromptedRef.current) return;
    if (document.visibilityState !== 'visible') return;
    autoPromptedRef.current = true;
    void attempt();
  }, [attempt, bridge]);

  const disconnect = useCallback(async () => {
    if (busy) return;
    setBusy(true);
    try {
      await app.logout({ notice: 'Você desconectou este iPhone pela tela de bloqueio. Pareie novamente para continuar.' });
    } finally {
      setBusy(false);
    }
  }, [app, busy]);

  return (
    <div className="app-lock" role="dialog" aria-modal="true" aria-labelledby="app-lock-title" data-testid="app-lock">
      <div className="app-lock-panel">
        <div className="app-lock-mark">
          <BrandMark size={44} />
        </div>
        <Wordmark className="app-lock-word" />
        <span className="app-lock-badge">
          <LockKeyhole size={13} strokeWidth={1.75} aria-hidden="true" />
          Bloqueado
        </span>
        <h1 id="app-lock-title" className="app-lock-title">
          Zerith bloqueado
        </h1>
        <p className="app-lock-text">
          Confirme que é você para acessar suas conversas, o inventário e os dados do seu computador.
        </p>

        {error ? (
          <div className="app-lock-error" role="alert">
            <TriangleAlert size={15} strokeWidth={1.75} aria-hidden="true" />
            <span>{error}</span>
          </div>
        ) : null}

        <button
          type="button"
          className="btn btn--primary btn--lg app-lock-unlock"
          onClick={() => void attempt()}
          disabled={busy}
          data-autofocus
        >
          {busy ? <Loader2 size={18} className="spin" aria-hidden="true" /> : <Fingerprint size={18} strokeWidth={1.75} aria-hidden="true" />}
          <span>{busy ? 'Aguardando autenticação…' : label}</span>
        </button>

        {error ? (
          <button type="button" className="btn app-lock-disconnect" onClick={() => void disconnect()} disabled={busy}>
            Desconectar este iPhone
          </button>
        ) : null}

        <p className="app-lock-note">
          <LockKeyhole size={12} strokeWidth={1.75} aria-hidden="true" />
          {bridge ? (
            <span>Protegido por {app.biometryLabel} neste iPhone. O conteúdo só aparece depois da autenticação.</span>
          ) : (
            <span>Biometria e senha do aparelho estão disponíveis no app para iPhone. No navegador, a liberação é local.</span>
          )}
        </p>
      </div>
    </div>
  );
}
