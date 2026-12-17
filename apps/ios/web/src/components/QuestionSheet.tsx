import { useEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowLeft,
  ArrowRight,
  Check,
  CheckCircle2,
  Clock3,
  CornerDownLeft,
  Loader2,
  MessageCircle,
  Square,
  TriangleAlert,
} from 'lucide-react';
import { useApp } from '../app-context';
import type { PendingQuestion } from '../lib/chatModel';
import { BottomSheet, SheetHeader } from './Sheet';

export type SubmitResult = 'ok' | 'expired' | 'error';

interface QuestionSheetProps {
  pending: PendingQuestion;
  onSubmit: (answers: string[]) => Promise<SubmitResult>;
  onDone: (result: 'ok' | 'expired', answers: string[]) => void;
  onCancelTurn: () => Promise<boolean>;
}

export function QuestionSheet({ pending, onSubmit, onDone, onCancelTurn }: QuestionSheetProps) {
  const app = useApp();
  const questions = pending.questions.length ? pending.questions : [{ question: 'Pode me contar mais?', options: [], multiSelect: false }];
  const total = questions.length;
  const [step, setStep] = useState(0);
  const [selections, setSelections] = useState<string[][]>(() => questions.map(() => []));
  const [freeTexts, setFreeTexts] = useState<string[]>(() => questions.map(() => ''));
  const [hint, setHint] = useState<string | null>(null);
  const [inlineError, setInlineError] = useState<string | null>(null);
  const [phase, setPhase] = useState<'idle' | 'sending' | 'sent' | 'expired'>('idle');
  const [cancelling, setCancelling] = useState(false);
  const aliveRef = useRef(true);
  const timersRef = useRef<number[]>([]);
  const sentTimerRef = useRef<number | null>(null);
  const expiredTimerRef = useRef<number | null>(null);
  const current = questions[Math.min(step, total - 1)];
  const selected = selections[step] || [];
  const multi = Boolean(current.multiSelect);
  const hasOptions = Array.isArray(current.options) && current.options.length > 0;
  const freeValue = freeTexts[step] || '';

  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
      timersRef.current.forEach((t) => window.clearTimeout(t));
      if (sentTimerRef.current) window.clearTimeout(sentTimerRef.current);
      if (expiredTimerRef.current) window.clearTimeout(expiredTimerRef.current);
    };
  }, []);

  const answersFor = (index: number): string[] => {
    const q = questions[index];
    const sel = selections[index] || [];
    const free = (freeTexts[index] || '').trim();
    if (!q) return [];
    if (q.multiSelect) return [...sel, ...(free ? [free] : [])];
    return free ? [free] : [...sel];
  };

  const currentValid = answersFor(step).length > 0;

  const toggleOption = (label: string) => {
    if (phase !== 'idle') return;
    app.haptic('selection');
    setHint(null);
    setSelections((prev) => {
      const next = prev.map((arr) => arr.slice());
      const arr = next[step] || [];
      if (multi) {
        next[step] = arr.includes(label) ? arr.filter((l) => l !== label) : [...arr, label];
      } else {
        next[step] = arr.includes(label) ? [] : [label];
        // resposta livre e opção são exclusivas no single-select
        setFreeTexts((ft) => {
          const copy = ft.slice();
          copy[step] = '';
          return copy;
        });
      }
      return next;
    });
  };

  const changeFree = (value: string) => {
    setHint(null);
    setFreeTexts((prev) => {
      const next = prev.slice();
      next[step] = value;
      return next;
    });
    if (!multi) {
      setSelections((prev) => {
        const next = prev.map((arr) => arr.slice());
        next[step] = [];
        return next;
      });
    }
  };

  const goNext = () => {
    if (phase !== 'idle') return;
    if (!currentValid) {
      setHint(hasOptions ? 'Escolha uma opção ou escreva uma resposta para continuar.' : 'Escreva uma resposta para continuar.');
      app.haptic('warning');
      return;
    }
    setHint(null);
    setInlineError(null);
    app.haptic('light');
    if (step < total - 1) {
      setStep(step + 1);
    } else {
      void submit();
    }
  };

  const goBack = () => {
    if (phase !== 'idle' || step === 0) return;
    setHint(null);
    setInlineError(null);
    app.haptic('light');
    setStep(step - 1);
  };

  const submit = async () => {
    if (phase !== 'idle') return;
    // valida todas as etapas (o usuário pode ter voltado e esvaziado uma anterior)
    for (let i = 0; i < total; i += 1) {
      if (answersFor(i).length === 0) {
        setStep(i);
        setHint('Responda esta pergunta para continuar.');
        app.haptic('warning');
        return;
      }
    }
    const answers = questions.flatMap((_, i) => answersFor(i));
    setInlineError(null);
    setPhase('sending');
    app.haptic('light');
    const result = await onSubmit(answers);
    if (!aliveRef.current) return;
    if (result === 'ok') {
      setPhase('sent');
      app.haptic('success');
      sentTimerRef.current = window.setTimeout(() => {
        if (aliveRef.current) onDone('ok', answers);
      }, 850);
    } else if (result === 'expired') {
      setPhase('expired');
      app.haptic('warning');
      expiredTimerRef.current = window.setTimeout(() => {
        if (aliveRef.current) onDone('expired', answers);
      }, 1900);
    } else {
      setPhase('idle');
      setInlineError('Não foi possível enviar suas respostas. Verifique a conexão e tente novamente.');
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
    if (!ok) setInlineError('Não foi possível interromper o turno agora. Tente novamente.');
  };

  const onSubmitForm = (event: React.FormEvent) => {
    event.preventDefault();
    goNext();
  };

  const answeredPreview = useMemo(() => {
    if (phase !== 'sent') return '';
    return questions
      .map((q, i) => ({ header: q.header || `Pergunta ${i + 1}`, answers: answersFor(i) }))
      .map((x) => `${x.header}: ${x.answers.join(', ')}`)
      .join(' · ');
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [phase]);

  const disabled = phase !== 'idle' || cancelling;

  return (
    <BottomSheet
      dismissible={false}
      role="alertdialog"
      labelledBy="question-title"
      describedBy="question-desc"
      initialFocus=".q-option, .q-free-input, [data-autofocus]"
      layerClassName="sheet-layer--blocking sheet-layer--question"
      className="sheet--question"
    >
      <SheetHeader
        icon={<MessageCircle size={22} />}
        tone="sapphire"
        eyebrow={phase === 'idle' || phase === 'sending' ? `Pergunta ${Math.min(step + 1, total)} de ${total}${multi ? ' · múltipla escolha' : ''}` : 'O Zerith perguntou'}
        title={current.header || 'O Zerith precisa da sua resposta'}
        id="question-title"
        description={<span id="question-desc">O turno está pausado até você responder. Leva menos de um minuto.</span>}
      />

      {phase === 'sent' ? (
        <div className="sheet-result sheet-result--ok" role="status" aria-live="assertive">
          <span className="sheet-result-icon" aria-hidden="true">
            <CheckCircle2 size={24} />
          </span>
          <div>
            <strong>Respostas enviadas</strong>
            <p>O Zerith já pode continuar com as suas escolhas.</p>
          </div>
        </div>
      ) : phase === 'expired' ? (
        <div className="sheet-result sheet-result--warn" role="alert" aria-live="assertive">
          <span className="sheet-result-icon" aria-hidden="true">
            <Clock3 size={24} />
          </span>
          <div>
            <strong>Esta pergunta expirou</strong>
            <p>O turno já seguiu sem a sua resposta. Confira a conversa para ver o que o Zerith decidiu.</p>
          </div>
        </div>
      ) : (
        <form className="q-form" onSubmit={onSubmitForm} noValidate>
          {total > 1 ? (
            <div className="q-progress" aria-hidden="true">
              {questions.map((_, i) => (
                <span key={i} className={`q-progress-seg ${i < step ? 'is-done' : i === step ? 'is-current' : ''}`} />
              ))}
            </div>
          ) : null}

          <h3 className="q-question">{current.question}</h3>
          {multi ? <p className="q-multi-hint">Você pode marcar mais de uma opção.</p> : null}

          {hasOptions ? (
            <div className={`q-options ${multi ? 'q-options--multi' : ''}`} role={multi ? 'group' : 'radiogroup'} aria-label={current.question}>
              {(current.options || []).map((opt, index) => {
                const checked = selected.includes(opt.label);
                return (
                  <button
                    key={`${step}-${opt.label}-${index}`}
                    type="button"
                    role={multi ? 'checkbox' : 'radio'}
                    aria-checked={checked}
                    className={`q-option ${checked ? 'is-checked' : ''}`}
                    onClick={() => toggleOption(opt.label)}
                    disabled={disabled}
                    autoFocus={index === 0}
                  >
                    <span className={`q-control ${multi ? 'q-control--multi' : ''} ${checked ? 'is-checked' : ''}`} aria-hidden="true">
                      {checked ? <Check size={13} strokeWidth={3} /> : null}
                    </span>
                    <span className="q-option-text">
                      <strong>{opt.label}</strong>
                      {opt.description ? <small>{opt.description}</small> : null}
                    </span>
                  </button>
                );
              })}
            </div>
          ) : null}

          <div className="q-free">
            <label className="q-free-label" htmlFor={`q-free-${step}`}>
              {hasOptions ? (multi ? 'Outra resposta (opcional)' : 'Ou escreva outra resposta') : 'Sua resposta'}
            </label>
            <div className="q-free-control">
              <textarea
                id={`q-free-${step}`}
                className="q-free-input"
                rows={hasOptions ? 1 : 3}
                placeholder={hasOptions ? 'Digite aqui se nenhuma opção serve…' : 'Escreva sua resposta…'}
                value={freeValue}
                onChange={(e) => changeFree(e.target.value)}
                maxLength={800}
                disabled={disabled}
                autoFocus={!hasOptions && step === 0}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !e.shiftKey && hasOptions && !multi) {
                    e.preventDefault();
                    if (currentValid) goNext();
                  }
                }}
              />
            </div>
            <span className="q-free-count" aria-hidden="true">{freeValue.length > 0 ? `${freeValue.length}/800` : ''}</span>
          </div>

          {hint ? (
            <div className="q-hint" role="alert">
              <TriangleAlert size={14} aria-hidden="true" /> {hint}
            </div>
          ) : null}
          {inlineError ? (
            <div className="sheet-inline-error" role="alert">
              <TriangleAlert size={15} aria-hidden="true" />
              <span>{inlineError}</span>
            </div>
          ) : null}

          <div className="q-actions">
            {step > 0 ? (
              <button type="button" className="btn btn--ghost q-back" onClick={goBack} disabled={disabled}>
                <ArrowLeft size={16} aria-hidden="true" /> Voltar
              </button>
            ) : null}
            <button type="submit" className="btn btn--primary q-next" disabled={disabled}>
              {phase === 'sending' ? (
                <>
                  <Loader2 size={17} className="spin" aria-hidden="true" />
                  <span>Enviando…</span>
                </>
              ) : step < total - 1 ? (
                <>
                  <span>Continuar</span>
                  <ArrowRight size={17} aria-hidden="true" />
                </>
              ) : (
                <>
                  <span>Enviar respostas</span>
                  <CornerDownLeft size={16} aria-hidden="true" />
                </>
              )}
            </button>
          </div>

          <div className="q-foot">
            <span className="sheet-foot-note">
              {step === total - 1 ? 'Suas respostas vão direto para o agente.' : 'Você pode voltar e revisar antes de enviar.'}
            </span>
            <button type="button" className="sheet-quiet-btn" onClick={() => void cancelTurn()} disabled={disabled && !cancelling}>
              {cancelling ? <Loader2 size={13} className="spin" aria-hidden="true" /> : <Square size={11} fill="currentColor" aria-hidden="true" />}
              {cancelling ? 'Interrompendo…' : 'Interromper o turno'}
            </button>
          </div>
          <span className="sr-only" aria-live="polite">
            {answeredPreview}
          </span>
        </form>
      )}
    </BottomSheet>
  );
}
