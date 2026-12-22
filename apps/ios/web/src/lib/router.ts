/**
 * Roteamento mínimo por hash — funciona em WKWebView (file:// ou servidor
 * local) e no preview HTTP. Rotas:
 *   #/onboarding · #/home · #/new · #/chat/<id> · #/settings
 */

export type RouteName = 'onboarding' | 'home' | 'chat' | 'new' | 'settings' | 'inventory' | 'library' | 'usage';

export interface Route {
  name: RouteName;
  sessionId?: string;
}

export function parseHash(hash: string = window.location.hash): Route {
  const raw = (hash || '').replace(/^#/, '').replace(/^\/+/, '');
  const [pathPart, queryPart] = raw.split('?');
  const segments = pathPart.split('/').filter(Boolean).map((s) => {
    try {
      return decodeURIComponent(s);
    } catch {
      return s;
    }
  });
  const head = (segments[0] || '').toLowerCase();
  void queryPart;
  if (head === 'chat' && segments[1]) return { name: 'chat', sessionId: segments[1] };
  if (head === 'new') return { name: 'new' };
  if (head === 'settings') return { name: 'settings' };
  if (head === 'inventory') return { name: 'inventory' };
  if (head === 'library' || head === 'memory') return { name: 'library' };
  if (head === 'usage') return { name: 'usage' };
  if (head === 'onboarding' || head === 'pair') return { name: 'onboarding' };
  if (head === 'home' || head === '') return { name: 'home' };
  return { name: 'home' };
}

export function routeToHash(route: Route): string {
  switch (route.name) {
    case 'onboarding':
      return '#/onboarding';
    case 'new':
      return '#/new';
    case 'settings':
      return '#/settings';
    case 'inventory':
      return '#/inventory';
    case 'library':
      return '#/library';
    case 'usage':
      return '#/usage';
    case 'chat':
      return `#/chat/${encodeURIComponent(route.sessionId || '')}`;
    case 'home':
    default:
      return '#/home';
  }
}

/** Navega para uma rota. `replace` evita empilhar histórico (ex.: redirects). */
export function navigate(path: string, options: { replace?: boolean } = {}): void {
  const target = path.startsWith('#') ? path : `#${path.startsWith('/') ? path : `/${path}`}`;
  if (window.location.hash === target) {
    // mesma rota: dispara hashchange manualmente para quem escuta (ex.: refresh)
    window.dispatchEvent(new HashChangeEvent('hashchange'));
    return;
  }
  if (options.replace) {
    const url = `${window.location.pathname}${window.location.search}${target}`;
    try {
      window.history.replaceState(null, '', url);
      window.dispatchEvent(new HashChangeEvent('hashchange'));
    } catch {
      window.location.replace(target);
    }
  } else {
    window.location.hash = target;
  }
}

export interface LaunchParams {
  demo: boolean;
  forceOnboarding: boolean;
  fresh: boolean;
  noServiceWorker: boolean;
}

/**
 * Parâmetros de lançamento (lidos uma vez no boot):
 *   ?demo=1           → home demo direto (funciona sem backend)
 *   ?demo=0           → força modo real (mesmo no shell com __ZERITH_DEMO__)
 *   ?onboarding=1     → abre no onboarding (inclusive em demo)
 *   ?fresh=1          → ignora credenciais salvas nesta sessão (onboarding)
 *   ?nosw=1           → não registra service worker
 */
export function readLaunchParams(): LaunchParams {
  let params: URLSearchParams;
  try {
    params = new URLSearchParams(window.location.search || '');
  } catch {
    params = new URLSearchParams();
  }
  const w = window as unknown as { __ZERITH_DEMO__?: boolean };
  const demoParam = params.get('demo');
  let demo: boolean;
  if (demoParam === '0' || demoParam === 'false') demo = false;
  else if (demoParam === '1' || demoParam === 'true') demo = true;
  else demo = w.__ZERITH_DEMO__ === true;
  const forceOnboarding = params.get('onboarding') === '1' || params.get('onboarding') === 'true';
  const fresh = params.get('fresh') === '1';
  const noServiceWorker = params.get('nosw') === '1';
  return { demo, forceOnboarding, fresh, noServiceWorker };
}
