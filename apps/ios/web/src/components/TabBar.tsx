import { BarChart3, Boxes, Library, MessageSquare, Settings } from 'lucide-react';
import { useApp } from '../app-context';

export type TabKey = 'home' | 'inventory' | 'library' | 'usage' | 'settings';

const TABS: Array<{ key: TabKey; label: string; path: string; icon: typeof MessageSquare; aria: string }> = [
  { key: 'home', label: 'Conversas', path: '/home', icon: MessageSquare, aria: 'Conversas' },
  { key: 'inventory', label: 'Inventário', path: '/inventory', icon: Boxes, aria: 'Inventário' },
  { key: 'library', label: 'Biblioteca', path: '/library', icon: Library, aria: 'Biblioteca' },
  { key: 'usage', label: 'Uso', path: '/usage', icon: BarChart3, aria: 'Uso' },
  { key: 'settings', label: 'Ajustes', path: '/settings', icon: Settings, aria: 'Ajustes' },
];

/**
 * Tab bar inferior fixa (v1.2) — hairline superior, fundo --bg-chrome, acento
 * monocromático. Visível apenas nas telas raiz; chat/onboarding ocupam a tela.
 */
export function TabBar({ active }: { active: TabKey }) {
  const app = useApp();
  return (
    <nav className="tabbar" aria-label="Navegação principal">
      {TABS.map((tab) => {
        const Icon = tab.icon;
        const on = active === tab.key;
        return (
          <button
            key={tab.key}
            type="button"
            className={`tabbar-item ${on ? 'is-active' : ''}`}
            aria-current={on ? 'page' : undefined}
            aria-label={tab.aria}
            onClick={() => {
              if (!on) app.haptic('selection');
              app.navigate(tab.path);
            }}
          >
            <span className="tabbar-indicator" aria-hidden="true" />
            <Icon size={22} strokeWidth={1.75} aria-hidden="true" />
            <span className="tabbar-label">{tab.label}</span>
          </button>
        );
      })}
    </nav>
  );
}
