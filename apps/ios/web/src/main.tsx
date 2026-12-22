import '@fontsource-variable/inter';
import '@fontsource-variable/jetbrains-mono';
import './styles/tokens.css';
import './styles/base.css';
import './styles/sheets.css';
import './styles/onboarding.css';
import './styles/home.css';
import './styles/chat.css';
import './styles/new.css';
import './styles/settings.css';
import './styles/extensions.css';
import './styles/library.css';

import { createRoot } from 'react-dom/client';
import { App } from './App';
import { installBridgeResolver, installNativeLifecycle } from './lib/bridge';
import { installDeepLinkHandler } from './lib/deepLink';
import { applyTheme, parseThemePref, resolveTheme } from './lib/theme';

// Handlers globais registrados ANTES do primeiro render: o shell nativo pode
// chamar window.__zerithDeepLink / __zerithNativeLifecycle / __zerithBridgeResolve
// a qualquer momento (inclusive antes do React montar).
installBridgeResolver();
installNativeLifecycle();
installDeepLinkHandler();

// Tema antes do primeiro paint para evitar flash claro/escuro.
try {
  applyTheme(resolveTheme(parseThemePref(window.localStorage.getItem('zerith.theme'))));
} catch {
  applyTheme('dark');
}

// PWA: service worker opcional (network-first), apenas em http(s) de produção.
if (import.meta.env.PROD && 'serviceWorker' in navigator && /^https?:$/.test(window.location.protocol)) {
  let noSw = false;
  try {
    noSw = new URLSearchParams(window.location.search).get('nosw') === '1';
  } catch {
    noSw = false;
  }
  if (!noSw) {
    window.addEventListener('load', () => {
      navigator.serviceWorker.register('./sw.js').catch(() => undefined);
    });
  }
}

const container = document.getElementById('root');
if (container) {
  createRoot(container).render(<App />);
}
