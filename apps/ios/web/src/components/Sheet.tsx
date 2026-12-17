import { useEffect, useRef, type ReactNode, type RefObject } from 'react';

interface BottomSheetProps {
  children: ReactNode;
  /** Chamado ao tocar no backdrop ou pressionar Esc (quando dismissible). */
  onDismiss?: () => void;
  dismissible?: boolean;
  ariaLabel?: string;
  labelledBy?: string;
  describedBy?: string;
  className?: string;
  /** Elemento que deve receber o foco inicial (seletor CSS dentro do sheet). */
  initialFocus?: string;
  role?: 'dialog' | 'alertdialog';
  layerClassName?: string;
}

const FOCUSABLE =
  'a[href], button:not([disabled]), textarea:not([disabled]), input:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])';

/**
 * Bottom sheet acessível: backdrop, foco preso no diálogo, Esc quando
 * dispensável, retorno de foco ao fechar, safe area e rolagem interna.
 * Fica em posição absoluta dentro do app-shell (que acompanha o visualViewport
 * quando o teclado abre).
 */
export function BottomSheet({
  children,
  onDismiss,
  dismissible = false,
  ariaLabel,
  labelledBy,
  describedBy,
  className = '',
  initialFocus,
  role = 'dialog',
  layerClassName = '',
}: BottomSheetProps) {
  const sheetRef = useRef<HTMLDivElement>(null);
  const dismissRef = useRef(onDismiss);
  dismissRef.current = onDismiss;
  const dismissibleRef = useRef(dismissible);
  dismissibleRef.current = dismissible;

  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null;
    const sheet = sheetRef.current;
    if (!sheet) return;
    const focusFirst = () => {
      const explicit = initialFocus ? (sheet.querySelector(initialFocus) as HTMLElement | null) : null;
      const target = explicit || (sheet.querySelector(FOCUSABLE) as HTMLElement | null) || sheet;
      try {
        target.focus({ preventScroll: true });
      } catch {
        target.focus();
      }
    };
    const raf = window.requestAnimationFrame(focusFirst);

    const onKeyDown = (event: KeyboardEvent) => {
      const currentSheet = sheetRef.current;
      if (!currentSheet) return;
      if (event.key === 'Escape') {
        if (dismissibleRef.current) {
          event.preventDefault();
          dismissRef.current?.();
        }
        return;
      }
      if (event.key !== 'Tab') return;
      const nodes = Array.from(currentSheet.querySelectorAll<HTMLElement>(FOCUSABLE)).filter(
        (el) => !el.hasAttribute('disabled') && el.getAttribute('aria-hidden') !== 'true' && el.offsetParent !== null,
      );
      if (!nodes.length) {
        event.preventDefault();
        currentSheet.focus();
        return;
      }
      const first = nodes[0];
      const last = nodes[nodes.length - 1];
      const active = document.activeElement as HTMLElement | null;
      if (event.shiftKey) {
        if (active === first || !currentSheet.contains(active)) {
          event.preventDefault();
          last.focus();
        }
      } else if (active === last) {
        event.preventDefault();
        first.focus();
      }
    };
    document.addEventListener('keydown', onKeyDown, true);
    return () => {
      window.cancelAnimationFrame(raf);
      document.removeEventListener('keydown', onKeyDown, true);
      if (previous && typeof previous.focus === 'function' && document.contains(previous)) {
        try {
          previous.focus({ preventScroll: true });
        } catch {
          /* noop */
        }
      }
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  return (
    <div className={`sheet-layer ${layerClassName}`}>
      <div
        className="sheet-backdrop"
        aria-hidden="true"
        onPointerDown={(e) => {
          if (e.target === e.currentTarget && dismissibleRef.current) dismissRef.current?.();
        }}
      />
      <div
        ref={sheetRef}
        className={`sheet ${className}`}
        role={role}
        aria-modal="true"
        aria-label={ariaLabel}
        aria-labelledby={labelledBy}
        aria-describedby={describedBy}
        tabIndex={-1}
      >
        <div className="sheet-grabber" aria-hidden="true">
          <span />
        </div>
        {children}
      </div>
    </div>
  );
}

/** Cabeçalho padrão de bottom sheet com ícone, eyebrow, título e subtítulo. */
export function SheetHeader({
  icon,
  eyebrow,
  title,
  description,
  id,
  tone = 'sapphire',
}: {
  icon: ReactNode;
  eyebrow?: string;
  title: string;
  description?: ReactNode;
  id?: string;
  tone?: 'sapphire' | 'amber' | 'violet' | 'green' | 'red';
}) {
  return (
    <div className="sheet-head">
      <div className={`sheet-icon sheet-icon--${tone}`} aria-hidden="true">
        {icon}
      </div>
      <div className="sheet-head-text">
        {eyebrow ? <span className="eyebrow sheet-eyebrow">{eyebrow}</span> : null}
        <h2 id={id} className="sheet-title">
          {title}
        </h2>
        {description ? <div className="sheet-desc">{description}</div> : null}
      </div>
    </div>
  );
}

export type { RefObject };
