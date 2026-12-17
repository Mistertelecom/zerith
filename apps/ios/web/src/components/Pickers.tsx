import { Check, ChevronRight, FolderClosed, Sparkles } from 'lucide-react';
import { useApp } from '../app-context';
import { MODEL_HINTS } from '../lib/demoData';
import { basename, modelLabelFor, providerLabel } from '../lib/format';
import type { ModelInfo, WorkspaceInfo } from '../lib/types';
import { ProviderDot } from './Brand';
import { BottomSheet } from './Sheet';

interface PickerBaseProps {
  onClose: () => void;
}

export function WorkspacePickerSheet({
  workspaces,
  selected,
  onSelect,
  onClose,
}: PickerBaseProps & {
  workspaces: WorkspaceInfo[];
  selected: string | null;
  onSelect: (path: string) => void;
}) {
  const app = useApp();
  return (
    <BottomSheet
      dismissible
      onDismiss={onClose}
      ariaLabel="Escolher workspace"
      initialFocus=".picker-item.is-selected, .picker-item"
      className="sheet--picker"
      layerClassName="sheet-layer--picker"
    >
      <div className="picker-head">
        <span className="eyebrow">Contexto de trabalho</span>
        <h2 className="picker-title">Escolher workspace</h2>
        <p className="picker-desc">O agente lê e altera arquivos apenas dentro da pasta escolhida.</p>
      </div>
      <div className="picker-list" role="listbox" aria-label="Workspaces disponíveis">
        {workspaces.length === 0 ? (
          <p className="picker-empty">Nenhum workspace recente foi informado pelo PC. O agente usará o workspace padrão.</p>
        ) : null}
        {workspaces.map((ws) => {
          const active = selected === ws.path;
          return (
            <button
              key={ws.path}
              type="button"
              role="option"
              aria-selected={active}
              className={`picker-item ${active ? 'is-selected' : ''}`}
              onClick={() => {
                app.haptic('selection');
                onSelect(ws.path);
                onClose();
              }}
            >
              <span className="picker-item-icon picker-item-icon--folder" aria-hidden="true">
                <FolderClosed size={18} />
              </span>
              <span className="picker-item-text">
                <strong>{ws.name || basename(ws.path)}</strong>
                <small className="mono">{ws.path}</small>
              </span>
              {active ? (
                <span className="picker-check" aria-hidden="true">
                  <Check size={15} strokeWidth={2.6} />
                </span>
              ) : (
                <ChevronRight size={16} className="picker-chev" aria-hidden="true" />
              )}
            </button>
          );
        })}
      </div>
      <div className="sheet-safe-space" />
    </BottomSheet>
  );
}

export function ModelPickerSheet({
  models,
  selected,
  onSelect,
  onClose,
  title = 'Escolher modelo',
  eyebrow = 'Inteligência',
  description = 'Você pode trocar de modelo a qualquer momento, mesmo no meio de uma conversa.',
}: PickerBaseProps & {
  models: ModelInfo[];
  selected: string | null;
  onSelect: (id: string) => void;
  title?: string;
  eyebrow?: string;
  description?: string;
}) {
  const app = useApp();
  return (
    <BottomSheet
      dismissible
      onDismiss={onClose}
      ariaLabel={title}
      initialFocus=".picker-item.is-selected, .picker-item"
      className="sheet--picker"
      layerClassName="sheet-layer--picker"
    >
      <div className="picker-head">
        <span className="eyebrow">{eyebrow}</span>
        <h2 className="picker-title">{title}</h2>
        <p className="picker-desc">{description}</p>
      </div>
      <div className="picker-list" role="listbox" aria-label="Modelos disponíveis">
        {models.length === 0 ? (
          <p className="picker-empty">O PC não informou modelos disponíveis. O modelo padrão será usado.</p>
        ) : null}
        {models.map((m, index) => {
          const active = selected === m.id;
          const hint = MODEL_HINTS[m.id] || '';
          return (
            <button
              key={`${m.id}-${m.accountId || m.provider}-${index}`}
              type="button"
              role="option"
              aria-selected={active}
              className={`picker-item picker-item--model ${active ? 'is-selected' : ''}`}
              onClick={() => {
                app.haptic('selection');
                onSelect(m.id);
                onClose();
              }}
            >
              <span className="picker-item-icon picker-item-icon--model" aria-hidden="true">
                <Sparkles size={17} />
              </span>
              <span className="picker-item-text">
                <strong>
                  {m.label || modelLabelFor(m.id, models)}
                  {m.isDefault ? <span className="picker-badge">Padrão</span> : null}
                </strong>
                <small>
                  <span className="picker-provider">
                    <ProviderDot provider={m.provider} modelId={m.id} size={6} />
                    {providerLabel(m.provider, m.id)}
                  </span>
                  {hint ? <span className="picker-hint">{hint}</span> : null}
                </small>
              </span>
              {active ? (
                <span className="picker-check" aria-hidden="true">
                  <Check size={15} strokeWidth={2.6} />
                </span>
              ) : (
                <ChevronRight size={16} className="picker-chev" aria-hidden="true" />
              )}
            </button>
          );
        })}
      </div>
      <div className="sheet-safe-space" />
    </BottomSheet>
  );
}
