import { memo } from 'react';
import { providerKey } from '../lib/format';

/** Marca Z do Zerith em versão móvel: tile safira com o traço Z obsidiana. */
export const BrandMark = memo(function BrandMark({
  size = 32,
  glow = false,
  className = '',
}: {
  size?: number;
  glow?: boolean;
  className?: string;
}) {
  return (
    <span
      className={`brand-mark ${glow ? 'brand-mark--glow' : ''} ${className}`}
      style={{ width: size, height: size, borderRadius: Math.round(size * 0.3) }}
      aria-hidden="true"
    >
      <svg viewBox="0 0 32 32" width={size} height={size} focusable="false">
        <defs>
          <linearGradient id="zm-grad" x1="0" y1="0" x2="32" y2="32" gradientUnits="userSpaceOnUse">
            <stop offset="0" stopColor="#e4edff" />
            <stop offset="0.42" stopColor="#a7c2fb" />
            <stop offset="1" stopColor="#6289ec" />
          </linearGradient>
          <linearGradient id="zm-sheen" x1="0" y1="0" x2="0" y2="32" gradientUnits="userSpaceOnUse">
            <stop offset="0" stopColor="#ffffff" stopOpacity="0.55" />
            <stop offset="0.5" stopColor="#ffffff" stopOpacity="0" />
          </linearGradient>
        </defs>
        <rect x="0.5" y="0.5" width="31" height="31" rx="9" fill="url(#zm-grad)" />
        <rect x="0.5" y="0.5" width="31" height="31" rx="9" fill="url(#zm-sheen)" />
        <rect x="0.75" y="0.75" width="30.5" height="30.5" rx="8.75" fill="none" stroke="rgba(255,255,255,0.38)" strokeWidth="0.9" />
        <path
          d="M10 10.6h12L10 21.4h12"
          fill="none"
          stroke="#061022"
          strokeWidth="2.75"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
      </svg>
    </span>
  );
});

export function Wordmark({ className = '' }: { className?: string }) {
  return (
    <span className={`wordmark ${className}`}>
      Zerith<span className="wordmark-dot">.</span>
    </span>
  );
}

export function BrandLockup({ size = 30, compact = false }: { size?: number; compact?: boolean }) {
  return (
    <span className={`brand-lockup ${compact ? 'brand-lockup--compact' : ''}`}>
      <BrandMark size={size} />
      <Wordmark />
    </span>
  );
}

export function ProviderDot({ provider, modelId, size = 7 }: { provider?: string | null; modelId?: string | null; size?: number }) {
  const key = providerKey(provider, modelId);
  return <span className={`provider-dot provider-dot--${key}`} style={{ width: size, height: size }} aria-hidden="true" />;
}
