import { memo, useEffect, useMemo, useRef } from 'react';
import { renderMarkdown } from '../lib/markdown';
import { copyText } from '../lib/clipboard';
import { isNative, nativeOpenTerminal } from '../lib/bridge';

interface MarkdownProps {
  text: string;
  className?: string;
  onNotice?: (message: string, tone?: 'default' | 'success' | 'warning' | 'error' | 'info') => void;
  onOpenLink?: (url: string) => void;
  onCopyCode?: () => void;
}

/**
 * Markdown seguro (marked + DOMPurify) com blocos de código enriquecidos:
 * cabeçalho com linguagem, realce de sintaxe e botão copiar. Links externos
 * são abertos pelo app (bridge nativo / navegador), nunca dentro do WebView.
 */
export const Markdown = memo(function Markdown({ text, className = '', onNotice, onOpenLink, onCopyCode }: MarkdownProps) {
  const html = useMemo(() => renderMarkdown(text), [text]);
  const ref = useRef<HTMLDivElement>(null);
  const cbRef = useRef({ onNotice, onOpenLink, onCopyCode });
  cbRef.current = { onNotice, onOpenLink, onCopyCode };

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const handleClick = (event: MouseEvent) => {
      const target = event.target as HTMLElement | null;
      if (!target) return;
      const termBtn = target.closest('[data-open-terminal]') as HTMLButtonElement | null;
      if (termBtn && el.contains(termBtn)) {
        event.preventDefault();
        const card = termBtn.closest('.code-card');
        const code = card?.querySelector('code')?.textContent ?? '';
        const lang = card?.querySelector('.code-lang')?.textContent?.trim() || 'Terminal';
        if (isNative()) {
          nativeOpenTerminal(lang, code);
        } else {
          void copyText(code);
          cbRef.current.onNotice?.('Terminal nativo disponível no app iOS (conteúdo copiado).', 'info');
        }
        return;
      }
      const copyBtn = target.closest('[data-copy-code]') as HTMLButtonElement | null;
      if (copyBtn && el.contains(copyBtn)) {
        event.preventDefault();
        const card = copyBtn.closest('.code-card');
        const code = card?.querySelector('code')?.textContent ?? '';
        void copyText(code).then((ok) => {
          copyBtn.classList.toggle('is-copied', ok);
          const label = copyBtn.querySelector('.code-copy-label');
          if (label) label.textContent = ok ? 'Copiado' : 'Falhou';
          cbRef.current.onCopyCode?.();
          cbRef.current.onNotice?.(ok ? 'Código copiado' : 'Não foi possível copiar o código', ok ? 'success' : 'warning');
          window.setTimeout(() => {
            copyBtn.classList.remove('is-copied');
            const l = copyBtn.querySelector('.code-copy-label');
            if (l) l.textContent = 'Copiar';
          }, 1600);
        });
        return;
      }
      const anchor = target.closest('a') as HTMLAnchorElement | null;
      if (anchor && el.contains(anchor)) {
        const href = anchor.getAttribute('href') || '';
        if (/^(https?:|mailto:)/i.test(href)) {
          event.preventDefault();
          cbRef.current.onOpenLink?.(href);
        } else {
          event.preventDefault();
        }
      }
    };
    el.addEventListener('click', handleClick);
    return () => el.removeEventListener('click', handleClick);
  }, [html]);

  return <div ref={ref} className={`md ${className}`} dangerouslySetInnerHTML={{ __html: html }} />;
});
