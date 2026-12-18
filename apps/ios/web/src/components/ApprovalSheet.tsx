import { useEffect, useRef, useState } from 'react';
import {
  CheckCircle2,
  Clock3,
  Fingerprint,
  FolderCheck,
  Loader2,
  ShieldAlert,
  ShieldCheck,
  ShieldX,
  TriangleAlert,
  Wrench,
} from 'lucide-react';
import { useApp } from '../app-context';
import {
  alwaysScopeLabel,
  approvalRisk,
  approvalToolLabel,
  type PendingApproval,
} from '../lib/chatModel';
import type { ApprovalDecision } from '../lib/types';
import { BottomSheet, SheetHeader } from './Sheet';

export type DecideResult = 'ok' | 'expired' | 'cancelled' | 'error';

interface ApprovalSheetProps {
  pending: PendingApproval;
  onDecide: (decision: ApprovalDecision) => Promise<DecideResult>;
  /** Chamado depois do feedback visual (ok/expired) para o Chat consolidar o estado. */
  onDone: (result: 'ok' | 'expired', decision: ApprovalDecision) => void;
  onCancelTurn: () => Promise<boolean>;
}

const DECISION_HINT: Record<ApprovalDecision, string> = {
  allow: 'Só desta vez, apenas para esta ação.',
  allow_session: 'Vale para ações iguais enquanto esta conversa estiver aberta.',
  allow_project: 'Não pergunta de novo para este tipo de ação neste projeto.',
  deny: 'O agente segue sem executar. Nada será alterado.',
};

export function ApprovalSheet({ pending, onDecide, onDone, onCancelTurn }: ApprovalSheetProps) {
  const app = useApp();
  const [phase, setPhase] = useState<'idle' | 'sending' | 'sent' | 'expired'>('idle');
  const [selected, setSelected] = useState<ApprovalDecision | null>(null);
  const [inlineError, setInlineError] = useState<string | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const timersRef = useRef<number[]>([]);
  const aliveRef = useRef(true);
  const risk = approvalRisk(pending.tool, pending.always);
  const toolLabel = approvalToolLabel(pending.tool);
  const expireTimerRef = useRef<number | null>(null);
  const sentTimerRef = useRef<number | null>(null);
  const [remaining, setRemaining] = useState(120);

  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
      timersRef.current.forEach((t) => window.clearTimeout(t));
      if (expireTimerRef.current) window.clearTimeout(expireTimerRef.current);
      if (sentTimerRef.current) window.clearTimeout(sentTimerRef.current);
    };
  }, []);

  // Aviso visual de tempo: a solicitação vale enquanto o turno estiver esperando.
  useEffect(() => {
    if (phase !== 'idle') return;
    const iv = window.setInterval(() => setRemaining((r) => Math.max(0, r - 1)), 1000);
    return () => window.clearInterval(iv);
  }, [phase]);

  const decide = async (decision: ApprovalDecision) => {
    if (phase !== 'idle') return;
    setSelected(decision);
    setInlineError(null);
    setPhase('sending');
    app.haptic('light');
    const result = await onDecide(decision);
    if (!aliveRef.current) return;
    if (result === 'ok') {
      setPhase('sent');
      app.haptic('success');
      sentTimerRef.current = window.setTimeout(() => {
        if (aliveRef.current) onDone('ok', decision);
      }, 900);
    } else if (result === 'expired') {
      setPhase('expired');
      app.haptic('warning');
      expireTimerRef.current = window.setTimeout(() => {
        if (aliveRef.current) onDone('expired', decision);
      }, 1800);
    } else if (result === 'cancelled') {
      setPhase('idle');
      setSelected(null);
    } else {
      setPhase('idle');
      setInlineError('Não foi possível enviar sua decisão. Verifique a conexão e tente novamente.');
      app.haptic('error');
    }
  };

  const cancelTurn = async () => {
    if (cancelling || phase !== 'idle') return;
    setCancelling(true);
    setInlineError(null);
    const ok = await onCancelTurn();
    if (!aliveRef.current) return;
    setCancelling(false);
    if (!ok) {
      setInlineError('Não foi possível interromper o turno agora. Tente novamente.');
    }
  };

  const disabled = phase !== 'idle' || cancelling;
  const requiresBiometry = app.appLockEnabled && app.native;

  return (
    <BottomSheet
      dismissible={false}
      role="alertdialog"
      labelledBy="approval-title"
      describedBy="approval-desc"
      initialFocus="[data-autofocus]"
      layerClassName="sheet-layer--blocking sheet-layer--approval"
      className="sheet--approval"
    >
      <SheetHeader
        icon={<ShieldAlert size={22} />}
        tone="amber"
        eyebrow="Aprovação necessária"
        title="O Zerith quer executar uma ação"
        id="approval-title"
        description={<span id="approval-desc">O turno está pausado esperando a sua decisão. Revise com calma.</span>}
      />

      <div className="ask-panel">
        <div className="ask-meta">
          <span className="ask-tool">
            <Wrench size={13} aria-hidden="true" />
            {toolLabel}
            <span className="approval-tool-name mono">{pending.tool}</span>
          </span>
          <span className={`risk-badge risk-badge--${risk.tone}`}>
            <span className="risk-badge-dot" aria-hidden="true" />
            {risk.tone === 'warn' ? 'Atenção' : 'Informativo'}
          </span>
        </div>
        <pre className="ask-body" tabIndex={0}>{pending.summary}</pre>
        <div className={`approval-risk approval-risk--${risk.tone}`}>
          {risk.tone === 'warn' ? <TriangleAlert size={15} aria-hidden="true" /> : <ShieldAlert size={15} aria-hidden="true" />}
          <span>
            <strong>{risk.title}.</strong> {risk.detail}
          </span>
        </div>
        {phase === 'idle' ? (
          <p className="approval-hint-line">
            <Clock3 size={12} aria-hidden="true" /> {remaining}s restantes · o turno fica pausado até você decidir.
          </p>
        ) : null}
      </div>

      {phase === 'sent' ? (
        <div className="sheet-result sheet-result--ok" role="status" aria-live="assertive">
          <span className="sheet-result-icon" aria-hidden="true">
            <CheckCircle2 size={20} />
          </span>
          <div>
            <strong>Decisão enviada</strong>
            <p>{selected ? DECISION_HINT[selected] : 'O Zerith já pode continuar.'} Acompanhe a execução na conversa.</p>
          </div>
        </div>
      ) : phase === 'expired' ? (
        <div className="sheet-result sheet-result--warn" role="alert" aria-live="assertive">
          <span className="sheet-result-icon" aria-hidden="true">
            <Clock3 size={20} />
          </span>
          <div>
            <strong>Esta solicitação expirou</strong>
            <p>O turno já seguiu sem essa ação. Nada foi executado — confira a conversa para ver o que aconteceu.</p>
          </div>
        </div>
      ) : (
        <>
          {inlineError ? (
            <div className="sheet-inline-error" role="alert">
              <TriangleAlert size={15} aria-hidden="true" />
              <span>{inlineError}</span>
            </div>
          ) : null}

          <div className="approval-options" role="group" aria-label="Escolha uma decisão para esta ação">
            <button
              type="button"
              className={`approval-option approval-option--primary ${selected === 'allow' && phase === 'sending' ? 'is-selected' : ''}`}
              onClick={() => void decide('allow')}
              disabled={disabled}
              data-autofocus
            >
              {phase === 'sending' && selected === 'allow' ? (
                <Loader2 size={16} className="spin" aria-hidden="true" />
              ) : (
                <ShieldCheck size={16} aria-hidden="true" />
              )}
              <span className="approval-option-label">Permitir uma vez</span>
              {requiresBiometry ? (
                <span className="approval-auth-pill" aria-label={`Exige ${app.biometryLabel}`}>
                  <Fingerprint size={12} aria-hidden="true" />
                </span>
              ) : null}
            </button>

            <button
              type="button"
              className={`approval-option ${selected === 'allow_session' && phase === 'sending' ? 'is-selected' : ''}`}
              onClick={() => void decide('allow_session')}
              disabled={disabled}
            >
              {phase === 'sending' && selected === 'allow_session' ? (
                <Loader2 size={16} className="spin" aria-hidden="true" />
              ) : (
                <Clock3 size={16} aria-hidden="true" />
              )}
              <span className="approval-option-label">Permitir nesta sessão</span>
            </button>

            {pending.always ? (
              <button
                type="button"
                className={`approval-option ${selected === 'allow_project' && phase === 'sending' ? 'is-selected' : ''}`}
                onClick={() => void decide('allow_project')}
                disabled={disabled}
              >
                {phase === 'sending' && selected === 'allow_project' ? (
                  <Loader2 size={16} className="spin" aria-hidden="true" />
                ) : (
                  <FolderCheck size={16} aria-hidden="true" />
                )}
                <span className="approval-option-label">{alwaysScopeLabel(pending.always)}</span>
              </button>
            ) : null}

            <button
              type="button"
              className={`approval-option approval-option--deny ${selected === 'deny' && phase === 'sending' ? 'is-selected' : ''}`}
              onClick={() => void decide('deny')}
              disabled={disabled}
            >
              {phase === 'sending' && selected === 'deny' ? (
                <Loader2 size={14} className="spin" aria-hidden="true" />
              ) : (
                <ShieldX size={14} aria-hidden="true" />
              )}
              <span className="approval-option-label">Negar</span>
            </button>
          </div>

          <div className="sheet-foot-row">
            <span className="sheet-foot-note">
              {requiresBiometry ? <Fingerprint size={13} aria-hidden="true" /> : <ShieldCheck size={13} aria-hidden="true" />}
              {requiresBiometry
                ? `Permitir exige ${app.biometryLabel}. Negar não exige autenticação.`
                : 'Você decide. O agente só age depois da sua resposta.'}
            </span>
            <button type="button" className="sheet-quiet-btn" onClick={() => void cancelTurn()} disabled={disabled && !cancelling}>
              {cancelling ? <Loader2 size={13} className="spin" aria-hidden="true" /> : null}
              {cancelling ? 'Interrompendo…' : 'Interromper o turno'}
            </button>
          </div>
        </>
      )}
    </BottomSheet>
  );
}
