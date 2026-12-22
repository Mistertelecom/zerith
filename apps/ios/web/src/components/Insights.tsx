import { useEffect, useState } from 'react';
import { useApp } from '../app-context';
import type { SessionInsights } from '../lib/types';
import { friendlyError } from '../lib/errors';
import { BottomSheet } from './Sheet';
import { modelLabelFor, shortModelLabel } from '../lib/format';

export function compactNumber(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toLocaleString('pt-BR', { maximumFractionDigits: 1 })} mi`;
  if (n >= 1_000) return `${(n / 1_000).toLocaleString('pt-BR', { maximumFractionDigits: 1 })} mil`;
  return n.toLocaleString('pt-BR');
}

export function contextPercent(used: number, window: number | null | undefined): number | null {
  if (!window || used <= 0) return null;
  return Math.min(100, Math.round((100 * used) / window));
}

function usd(n: number): string {
  return `US$ ${n.toLocaleString('pt-BR', { minimumFractionDigits: 2, maximumFractionDigits: n >= 1 ? 2 : 4 })}`;
}

/** Os mesmos números da conversa que o desktop mostra: contexto, tokens e custo. */
export function InsightsSheet({ sessionId, onClose }: { sessionId: string; onClose: () => void }) {
  const app = useApp();
  const [data, setData] = useState<SessionInsights | null>(null);
  const [error, setError] = useState('');

  useEffect(() => {
    let cancelled = false;
    app.client
      .getInsights(sessionId)
      .then((d) => !cancelled && setData(d))
      .catch((e) => !cancelled && setError(friendlyError(e, 'home')));
    return () => {
      cancelled = true;
    };
  }, [app.client, sessionId]);

  const pct = data ? contextPercent(data.context.used, data.context.window) : null;
  const rows: Array<[string, string]> = data
    ? [
        ['Modelo', data.session.model ? shortModelLabel(modelLabelFor(data.session.model, [])) : 'padrão'],
        ['Provedor', data.session.provider || '—'],
        ['Workspace', data.session.workspace || '—'],
        ['Mensagens', data.session.messageCount.toLocaleString('pt-BR')],
        ['Tokens de entrada', compactNumber(data.usage.promptTokens)],
        ['Tokens de saída', compactNumber(data.usage.completionTokens)],
        ['Vindos do cache', compactNumber(data.usage.cacheReadTokens)],
        ['Economizados', compactNumber(data.usage.savedTokens)],
        ['Chamadas ao modelo', data.usage.requests.toLocaleString('pt-BR')],
      ]
    : [];
  if (data?.cost) {
    if (data.cost.billed > 0) rows.push(['Custo', usd(data.cost.billed)]);
    if (data.cost.subscription > 0) rows.push(['Equivalente na API (assinatura)', `~${usd(data.cost.subscription)}`]);
  }

  return (
    <BottomSheet dismissible onDismiss={onClose} ariaLabel="Informações da conversa" className="sheet--insights">
      <h2 className="lib-sheet-title">Informações da conversa</h2>
      {error ? (
        <p className="lib-sheet-desc">{error}</p>
      ) : !data ? (
        <div className="skeleton skeleton--line" style={{ width: '100%', height: 220, borderRadius: 12 }} />
      ) : (
        <>
          {data.context.used > 0 ? (
            <div className="ctx-card">
              <div className="ctx-head">
                <span>Contexto em uso</span>
                <strong>{pct === null ? compactNumber(data.context.used) : `${pct}%`}</strong>
              </div>
              {pct === null ? null : (
                <>
                  <div className={`ctx-bar ${pct >= 85 ? 'is-full' : pct >= 70 ? 'is-high' : ''}`}>
                    <span style={{ width: `${pct}%` }} />
                  </div>
                  <span className="ctx-foot">
                    {compactNumber(data.context.used)} de {compactNumber(data.context.window ?? 0)} tokens
                  </span>
                </>
              )}
            </div>
          ) : null}
          <dl className="insight-rows">
            {rows.map(([k, v]) => (
              <div key={k}>
                <dt>{k}</dt>
                <dd>{v}</dd>
              </div>
            ))}
          </dl>
        </>
      )}
    </BottomSheet>
  );
}
