import { useEffect, useRef, useState } from 'react';
import {
  CheckCircle2,
  Clock3,
  FolderCheck,
  Hand,
  Loader2,
  ShieldAlert,
  ShieldCheck,
  ShieldX,
  Square,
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

export type DecideResult = 'ok' | 'expired' | 'error';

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

      <div className="approval-card">
        <div className="approval-card-top">
          <span className="approval-tool">
            <span className="approval-tool-icon" aria-hidden="true">
              <Wrench size={13} />
            </span>
            {toolLabel}
            <span className="approval-tool-name mono-inline">{pending.tool}</span>
          </span>
          <span className={`risk-badge risk-badge--${risk.tone}`}>
            <span className="risk-badge-dot" aria-hidden="true" />
            {risk.tone === 'warn' ? 'Atenção' : 'Informativo'}
          </span>
        </div>
        <p className="approval-summary">{pending.summary}</p>
        <div className={`approval-risk approval-risk--${risk.tone}`}>
          {risk.tone === 'warn' ? <TriangleAlert size={15} aria-hidden="true" /> : <ShieldAlert size={15} aria-hidden="true" />}
          <span>
            <strong>{risk.title}.</strong> {risk.detail}
          </span>
        </div>
      </div>

      {phase === 'sent' ? (
        <div className="sheet-result sheet-result--ok" role="status" aria-live="assertive">
          <span className="sheet-result-icon" aria-hidden="true">
            <CheckCircle2 size={24} />
          </span>
          <div>
            <strong>Decisão enviada</strong>
            <p>{selected ? DECISION_HINT[selected] : 'O Zerith já pode continuar.'} Acompanhe a execução na conversa.</p>
          </div>
        </div>
      ) : phase === 'expired' ? (
        <div className="sheet-result sheet-result--warn" role="alert" aria-live="assertive">
          <span className="sheet-result-icon" aria-hidden="true">
            <Clock3 size={24} />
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
              <span className="approval-option-icon" aria-hidden="true">
                {phase === 'sending' && selected === 'allow' ? <Loader2 size={18} className="spin" /> : <Hand size={18} />}
              </span>
              <span className="approval-option-text">
                <strong>Permitir uma vez</strong>
                <small>{phase === 'sending' && selected === 'allow' ? 'Enviando decisão…' : DECISION_HINT.allow}</small>
              </span>
              <span className="approval-option-key" aria-hidden="true">1</span>
            </button>

            <button
              type="button"
              className={`approval-option ${selected === 'allow_session' && phase === 'sending' ? 'is-selected' : ''}`}
              onClick={() => void decide('allow_session')}
              disabled={disabled}
            >
              <span className="approval-option-icon" aria-hidden="true">
                {phase === 'sending' && selected === 'allow_session' ? <Loader2 size={18} className="spin" /> : <Clock3 size={18} />}
              </span>
              <span className="approval-option-text">
                <strong>Permitir nesta sessão</strong>
                <small>{phase === 'sending' && selected === 'allow_session' ? 'Enviando decisão…' : DECISION_HINT.allow_session}</small>
              </span>
              <span className="approval-option-key" aria-hidden="true">2</span>
            </button>

            {pending.always ? (
              <button
                type="button"
                className={`approval-option ${selected === 'allow_project' && phase === 'sending' ? 'is-selected' : ''}`}
                onClick={() => void decide('allow_project')}
                disabled={disabled}
              >
                <span className="approval-option-icon" aria-hidden="true">
                  {phase === 'sending' && selected === 'allow_project' ? <Loader2 size={18} className="spin" /> : <FolderCheck size={18} />}
                </span>
                <span className="approval-option-text">
                  <strong>{alwaysScopeLabel(pending.always)}</strong>
                  <small>{phase === 'sending' && selected === 'allow_project' ? 'Enviando decisão…' : DECISION_HINT.allow_project}</small>
                </span>
                <span className="approval-option-key" aria-hidden="true">3</span>
              </button>
            ) : null}

            <button
              type="button"
              className={`approval-option approval-option--deny ${selected === 'deny' && phase === 'sending' ? 'is-selected' : ''}`}
              onClick={() => void decide('deny')}
              disabled={disabled}
            >
              <span className="approval-option-icon" aria-hidden="true">
                {phase === 'sending' && selected === 'deny' ? <Loader2 size={18} className="spin" /> : <ShieldX size={18} />}
              </span>
              <span className="approval-option-text">
                <strong>Negar</strong>
                <small>{phase === 'sending' && selected === 'deny' ? 'Enviando decisão…' : DECISION_HINT.deny}</small>
              </span>
              <span className="approval-option-key" aria-hidden="true">4</span>
            </button>
          </div>

          <div className="sheet-foot-row">
            <span className="sheet-foot-note">
              <ShieldCheck size={13} aria-hidden="true" />
              Você decide. O agente só age depois da sua resposta.
            </span>
            <button type="button" className="sheet-quiet-btn" onClick={() => void cancelTurn()} disabled={disabled && !cancelling}>
              {cancelling ? <Loader2 size={13} className="spin" aria-hidden="true" /> : <Square size={11} fill="currentColor" aria-hidden="true" />}
              {cancelling ? 'Interrompendo…' : 'Interromper o turno'}
            </button>
          </div>
        </>
      )}
    </BottomSheet>
  );
}
