import { memo } from 'react';
import { providerKey } from '../lib/format';

/**
 * Marca do Zerith — MESMO mark do desktop (crates/zerith-desktop/icons/logo-white.svg):
 * quadrado arredondado com o traço Z. No dark: quadrado branco, Z preto.
 * No light: quadrado preto, Z branco. Sem tile azul, sem gradiente, sem glow.
 */
export const BrandMark = memo(function BrandMark({
  size = 28,
  className = '',
}: {
  size?: number;
  /** compatibilidade com chamadas antigas; não aplica brilho (contrato desktop) */
  glow?: boolean;
  className?: string;
}) {
  return (
    <span
      className={`brand-mark ${className}`}
      style={{ width: size, height: size, borderRadius: Math.max(6, Math.round(size * 0.28)) }}
      aria-hidden="true"
    >
      <svg viewBox="0 0 32 32" width={size} height={size} focusable="false">
        <rect width="32" height="32" rx="9" fill="var(--mark-bg)" />
        <path
          d="M10 10.6h12L10 21.4h12"
          fill="none"
          stroke="var(--mark-fg)"
          strokeWidth="2.7"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
      </svg>
    </span>
  );
});

export function Wordmark({ className = '' }: { className?: string }) {
  return <span className={`wordmark ${className}`}>Zerith</span>;
}

export function BrandLockup({ size = 28, compact = false }: { size?: number; compact?: boolean }) {
  return (
    <span className={`brand-lockup ${compact ? 'brand-lockup--compact' : ''}`}>
      <BrandMark size={size} />
      <Wordmark />
    </span>
  );
}

export function ProviderDot({ provider, modelId, size = 6 }: { provider?: string | null; modelId?: string | null; size?: number }) {
  const key = providerKey(provider, modelId);
  return <span className={`provider-dot provider-dot--${key}`} style={{ width: size, height: size }} aria-hidden="true" />;
}
