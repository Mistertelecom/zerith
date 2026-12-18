import { useCallback, useEffect, useRef, useState, type FormEvent } from 'react';
import {
  ArrowRight,
  Camera,
  Check,
  ClipboardPaste,
  Info,
  KeyRound,
  Link2,
  Loader2,
  Lock,
  MonitorPlay,
  ShieldCheck,
  SquareTerminal,
  TriangleAlert,
} from 'lucide-react';
import { useApp, type PairPrefill } from '../app-context';
import { hasNativeBridge, nativeDeviceName, nativeScanQR } from '../lib/bridge';
import { readClipboardText } from '../lib/clipboard';
import { isCompleteCode, parsePairingInput, type ParsedDeepLink } from '../lib/deepLink';
import { friendlyError, GatewayError } from '../lib/errors';
import {
  formatPairCode,
  GatewayClient,
  normalizeBaseUrl,
  validatePairCode,
} from '../lib/gatewayClient';
import { getPref, PREF_KEYS } from '../lib/storage';
import { BrandMark, Wordmark } from './Brand';

interface OnboardingProps {
  prefill: PairPrefill | null;
  notice: string | null;
}

type Busy = 'pair' | 'scan' | null;

/**
 * Onboarding (padrão Zerith Desktop): finito e direto — "Conectar ao seu
 * computador". Sem hero de marketing, sem eyebrow, sem gradiente: marca,
 * status discreto, cartão hairline com os dois campos, CTA branco/preto.
 */
export function Onboarding({ prefill, notice }: OnboardingProps) {
  const app = useApp();
  const [url, setUrl] = useState<string>(() => getPref(PREF_KEYS.lastGateway) || '');
  const [code, setCode] = useState('');
  const [fieldErrors, setFieldErrors] = useState<{ url?: string; code?: string }>({});
  const [error, setError] = useState<string | null>(null);
  const [info, setInfo] = useState<string | null>(null);
  const [busy, setBusy] = useState<Busy>(null);
  const [scannedOk, setScannedOk] = useState(false);
  const urlRef = useRef<HTMLInputElement>(null);
  const codeRef = useRef<HTMLInputElement>(null);
  const lastNonceRef = useRef<number>(0);
  const urlValueRef = useRef(url);
  const codeValueRef = useRef(code);
  const busyRef = useRef<Busy>(null);
  urlValueRef.current = url;
  codeValueRef.current = code;
  busyRef.current = busy;

  const clearFeedback = () => {
    setError(null);
    setInfo(null);
    setScannedOk(false);
  };

  const validate = useCallback((rawUrl: string, rawCode: string) => {
    const errs: { url?: string; code?: string } = {};
    const trimmedUrl = rawUrl.trim();
    const normalized = normalizeBaseUrl(trimmedUrl);
    if (!trimmedUrl) errs.url = 'Informe a URL do gateway.';
    else if (!normalized) errs.url = 'URL inválida. Use algo como https://zerith.seudominio.com.';
    const codeCheck = validatePairCode(rawCode);
    if (codeCheck.reason === 'incomplete') errs.code = 'Digite os 8 caracteres do código.';
    else if (codeCheck.reason === 'alphabet') errs.code = 'O código não usa as letras I, O nem os números 0 e 1. Confira no PC.';
    setFieldErrors(errs);
    return { ok: !errs.url && !errs.code, url: normalized, code: codeCheck.ok ? codeCheck.code : '' };
  }, []);

  const connect = useCallback(
    async (overrides?: { url?: string; code?: string; auto?: boolean }) => {
      if (busyRef.current) return;
      const rawUrl = overrides?.url ?? urlValueRef.current;
      const rawCode = overrides?.code ?? codeValueRef.current;
      const result = validate(rawUrl, rawCode);
      if (!result.ok) {
        if (overrides?.auto) setInfo('Deep link recebido. Confira os campos e toque em “Conectar e parear”.');
        else if (fieldErrors.url === undefined) {
          const firstInvalid = rawUrl.trim() && normalizeBaseUrl(rawUrl) ? codeRef.current : urlRef.current;
          firstInvalid?.focus();
        }
        return;
      }
      if (app.demo) {
        setError(null);
        setInfo('Você está explorando a demonstração. Toque em “Explorar demonstração” para entrar sem parear.');
        return;
      }
      clearFeedback();
      setBusy('pair');
      app.haptic('light');
      try {
        const temp = new GatewayClient({ baseUrl: result.url });
        const deviceName = await nativeDeviceName();
        const res = await temp.pair({ code: result.code, deviceName, platform: 'ios' });
        app.haptic('success');
        await app.completePair({
          baseUrl: normalizeBaseUrl(res.gateway?.url || result.url) || result.url,
          deviceToken: res.deviceToken,
          device: res.device,
          gatewayUrl: res.gateway?.url,
        });
      } catch (err) {
        setError(friendlyError(err, 'pair'));
        app.haptic('error');
        if (err instanceof GatewayError && (err.code === 'pair_invalid' || err.code === 'pair_expired')) {
          setCode('');
          window.setTimeout(() => codeRef.current?.focus(), 60);
        }
      } finally {
        setBusy(null);
      }
    },
    [app, fieldErrors.url, validate],
  );

  const applyParsed = useCallback(
    (parsed: ParsedDeepLink, opts: { auto?: boolean } = {}) => {
      void opts;
      if (parsed.error) {
        setError(parsed.error);
        return false;
      }
      let nextUrl = urlValueRef.current;
      let nextCode = codeValueRef.current;
      if (parsed.url) {
        nextUrl = parsed.url;
        setUrl(parsed.url);
      }
      if (parsed.code) {
        nextCode = parsed.code;
        setCode(formatPairCode(parsed.code));
      }
      setFieldErrors({});
      setError(null);
      if (parsed.kind === 'deeplink') {
        if (nextUrl && isCompleteCode(nextCode)) {
          setInfo('Link reconhecido. Conectando ao seu computador…');
          void connect({ url: nextUrl, code: nextCode, auto: true });
        } else {
          setInfo(nextUrl ? 'Link reconhecido. Confira o código e toque em “Conectar e parear”.' : 'Código preenchido. Informe também a URL do gateway.');
          window.setTimeout(() => (nextUrl ? codeRef : urlRef).current?.focus(), 60);
        }
      } else if (parsed.kind === 'code') {
        setInfo('Código preenchido. Confira a URL do gateway e toque em “Conectar e parear”.');
        window.setTimeout(() => urlRef.current?.focus(), 60);
      }
      return true;
    },
    [connect],
  );

  useEffect(() => {
    if (!prefill) return;
    if (prefill.nonce === lastNonceRef.current) return;
    lastNonceRef.current = prefill.nonce;
    const nextUrl = prefill.url || urlValueRef.current;
    const nextCode = prefill.code || codeValueRef.current;
    if (prefill.url) setUrl(prefill.url);
    if (prefill.code) setCode(formatPairCode(prefill.code));
    setFieldErrors({});
    setError(null);
    if (prefill.autoConnect && nextUrl && isCompleteCode(nextCode)) {
      setInfo('Link reconhecido. Conectando ao seu computador…');
      void connect({ url: nextUrl, code: nextCode, auto: true });
    } else {
      setInfo('Link reconhecido. Confira os dados e toque em “Conectar e parear”.');
      window.setTimeout(() => (nextUrl ? codeRef : urlRef).current?.focus(), 80);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [prefill]);

  const onUrlChange = (value: string) => {
    clearFeedback();
    if (/zerith:\/\//i.test(value)) {
      const parsed = parsePairingInput(value);
      if (applyParsed(parsed, { auto: true })) return;
    }
    if (/^https?:\/\/\S+[?&](d|code)=/i.test(value)) {
      const parsed = parsePairingInput(value);
      if (parsed.kind === 'deeplink') {
        applyParsed(parsed, { auto: true });
        return;
      }
    }
    setUrl(value);
    if (fieldErrors.url) setFieldErrors((prev) => ({ ...prev, url: undefined }));
  };

  const onCodeChange = (value: string) => {
    clearFeedback();
    if (/zerith:\/\//i.test(value) || /^https?:\/\//i.test(value)) {
      const parsed = parsePairingInput(value);
      applyParsed(parsed, { auto: true });
      return;
    }
    setCode(formatPairCode(value));
    if (fieldErrors.code) setFieldErrors((prev) => ({ ...prev, code: undefined }));
  };

  const handleScan = async () => {
    if (busyRef.current) return;
    clearFeedback();
    if (app.demo) {
      setInfo('O leitor de QR está disponível no app para iPhone. No modo demonstração, toque em “Explorar demonstração”.');
      return;
    }
    if (!hasNativeBridge()) {
      setInfo('A câmera está disponível apenas no app para iPhone. Cole o link ou digite o código.');
      return;
    }
    setBusy('scan');
    app.haptic('light');
    const res = await nativeScanQR();
    setBusy(null);
    if (res.ok && res.value) {
      const parsed = parsePairingInput(res.value);
      if (parsed.error) {
        setError(parsed.error);
        return;
      }
      setScannedOk(true);
      applyParsed(parsed, { auto: true });
      return;
    }
    switch (res.code) {
      case 'cancelled':
        return;
      case 'permission_denied':
        setError('Permissão de câmera negada. Ative em Ajustes › Zerith › Câmera ou digite o código manualmente.');
        break;
      case 'unavailable':
        setInfo('O leitor de QR não está disponível neste aparelho. Digite o código ou cole o link.');
        break;
      default:
        setError('Não foi possível ler o QR. Tente novamente ou digite o código.');
    }
  };

  const handlePaste = async () => {
    if (busyRef.current) return;
    clearFeedback();
    const text = await readClipboardText();
    if (text === null) {
      setInfo('Não foi possível ler a área de transferência. Toque e segure no campo de código para colar.');
      return;
    }
    if (!text.trim()) {
      setInfo('A área de transferência está vazia. Copie o código ou o link gerado no PC.');
      return;
    }
    const parsed = parsePairingInput(text);
    if (parsed.kind === 'unknown') {
      setError(parsed.error || 'A área de transferência não contém um código ou link do Zerith.');
      return;
    }
    if (parsed.kind === 'code' && !isCompleteCode(parsed.code)) {
      setCode(formatPairCode(parsed.code || ''));
      setInfo('Código copiado. Complete os caracteres que faltam.');
      codeRef.current?.focus();
      return;
    }
    setInfo(parsed.kind === 'code' ? 'Código colado. Confira a URL do gateway.' : 'Link colado. Conferindo…');
    applyParsed(parsed, { auto: true });
  };

  const onSubmit = (event: FormEvent) => {
    event.preventDefault();
    void connect();
  };

  const busyPair = busy === 'pair';
  const busyScan = busy === 'scan';
  const alertMessage = error;
  const infoMessage = info || notice;

  return (
    <div className="screen onboarding-screen">
      <div className="onboarding-scroll scroll">
        <header className="ob-top">
          <div className="ob-brand">
            <BrandMark size={28} />
            <Wordmark />
          </div>
          <span className="ob-top-badge">
            {app.demo ? <MonitorPlay size={13} aria-hidden="true" /> : <ShieldCheck size={13} aria-hidden="true" />}
            {app.demo ? 'Demonstração' : 'Conexão protegida'}
          </span>
        </header>

        <main className="ob-main">
          <div className="ob-intro">
            <h1 className="ob-title">Conectar ao seu computador</h1>
            <p className="ob-lede">
              Informe o endereço do gateway e o código de pareamento gerado no PC. Leva menos de um minuto — e só precisa ser feito uma vez.
            </p>
          </div>

          <section className="pair-card" aria-label="Pareamento">
            <form className="pair-form" onSubmit={onSubmit} noValidate>
              <div className={`field ${fieldErrors.url ? 'field--error' : ''}`}>
                <label className="field-label" htmlFor="pair-url">
                  URL do gateway
                </label>
                <div className="field-control">
                  <span className="field-icon" aria-hidden="true">
                    <Link2 size={16} strokeWidth={1.75} />
                  </span>
                  <input
                    ref={urlRef}
                    id="pair-url"
                    name="gateway-url"
                    className="field-input"
                    type="url"
                    inputMode="url"
                    autoCapitalize="none"
                    autoCorrect="off"
                    autoComplete="url"
                    spellCheck={false}
                    enterKeyHint="next"
                    placeholder="https://zerith.seudominio.com"
                    value={url}
                    onChange={(e) => onUrlChange(e.target.value)}
                    aria-invalid={fieldErrors.url ? true : undefined}
                    aria-describedby={fieldErrors.url ? 'pair-url-error' : 'pair-url-hint'}
                    disabled={busyPair}
                  />
                </div>
                {fieldErrors.url ? (
                  <p className="field-error" id="pair-url-error" role="alert">
                    <TriangleAlert size={13} aria-hidden="true" /> {fieldErrors.url}
                  </p>
                ) : (
                  <p className="field-hint" id="pair-url-hint">
                    O endereço público do seu gateway Zerith.
                  </p>
                )}
              </div>

              <div className={`field ${fieldErrors.code ? 'field--error' : ''}`}>
                <div className="field-label-row">
                  <label className="field-label" htmlFor="pair-code">
                    Código de pareamento
                  </label>
                  <span className="field-label-aside">
                    <KeyRound size={12} strokeWidth={1.75} aria-hidden="true" /> expira em 5 min
                  </span>
                </div>
                <div className="field-control field-control--code">
                  <span className="field-icon" aria-hidden="true">
                    <KeyRound size={16} strokeWidth={1.75} />
                  </span>
                  <input
                    ref={codeRef}
                    id="pair-code"
                    name="pair-code"
                    className="field-input field-input--code"
                    type="text"
                    inputMode="text"
                    autoCapitalize="characters"
                    autoCorrect="off"
                    autoComplete="one-time-code"
                    spellCheck={false}
                    enterKeyHint="go"
                    maxLength={9}
                    placeholder="ABCD-EFGH"
                    value={code}
                    onChange={(e) => onCodeChange(e.target.value)}
                    aria-invalid={fieldErrors.code ? true : undefined}
                    aria-describedby={fieldErrors.code ? 'pair-code-error' : 'pair-code-hint'}
                    disabled={busyPair}
                  />
                  {scannedOk && !fieldErrors.code ? (
                    <span className="field-ok" aria-label="QR lido">
                      <Check size={15} strokeWidth={2} />
                    </span>
                  ) : null}
                </div>
                {fieldErrors.code ? (
                  <p className="field-error" id="pair-code-error" role="alert">
                    <TriangleAlert size={13} aria-hidden="true" /> {fieldErrors.code}
                  </p>
                ) : (
                  <p className="field-hint" id="pair-code-hint">
                    Também funciona colar o link <span className="mono-inline">zerith://pair?…</span>.
                  </p>
                )}
              </div>

              {alertMessage ? (
                <div className="ob-alert ob-alert--error" role="alert">
                  <TriangleAlert size={16} strokeWidth={1.75} aria-hidden="true" />
                  <div>
                    <strong>Não foi possível conectar</strong>
                    <p>{alertMessage}</p>
                  </div>
                </div>
              ) : null}
              {!alertMessage && infoMessage ? (
                <div className="ob-alert ob-alert--info" role="status">
                  <Info size={16} strokeWidth={1.75} aria-hidden="true" />
                  <div>
                    <p>{infoMessage}</p>
                  </div>
                </div>
              ) : null}

              <button type="submit" className="btn btn--primary btn--lg pair-submit" disabled={busyPair || busyScan}>
                {busyPair ? (
                  <>
                    <Loader2 size={16} className="spin" aria-hidden="true" />
                    <span>Pareando com o PC…</span>
                  </>
                ) : (
                  <>
                    <span>Conectar e parear</span>
                    <ArrowRight size={16} strokeWidth={1.75} aria-hidden="true" />
                  </>
                )}
              </button>

              <div className="pair-secondary">
                <button type="button" className="btn btn--ghost" onClick={handleScan} disabled={busyPair || busyScan}>
                  {busyScan ? <Loader2 size={16} className="spin" aria-hidden="true" /> : <Camera size={16} strokeWidth={1.75} aria-hidden="true" />}
                  <span>{busyScan ? 'Abrindo câmera…' : 'Escanear QR'}</span>
                </button>
                <button type="button" className="btn btn--ghost" onClick={handlePaste} disabled={busyPair || busyScan}>
                  <ClipboardPaste size={16} strokeWidth={1.75} aria-hidden="true" />
                  <span>Colar código</span>
                </button>
              </div>
            </form>
          </section>

          <button
            type="button"
            className="demo-entry"
            onClick={() => {
              app.haptic('medium');
              app.enterDemo();
            }}
          >
            <MonitorPlay size={16} strokeWidth={1.75} aria-hidden="true" />
            <span className="demo-entry-text">
              <strong>Explorar demonstração</strong>
              <small>Ver o app com dados de exemplo, sem conectar</small>
            </span>
            <ArrowRight size={16} strokeWidth={1.75} className="demo-entry-arrow" aria-hidden="true" />
          </button>

          <p className="ob-hint">
            <SquareTerminal size={14} strokeWidth={1.75} aria-hidden="true" />
            <span>
              No PC, rode <code>zerith mobile pair</code> para gerar o código e o QR.
            </span>
          </p>

          <footer className="ob-foot">
            <Lock size={12} strokeWidth={1.75} aria-hidden="true" />
            <span>O token fica guardado neste iPhone e nunca é enviado ao PC.</span>
          </footer>
        </main>
      </div>
    </div>
  );
}
