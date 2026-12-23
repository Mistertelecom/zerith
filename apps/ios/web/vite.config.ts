import { defineConfig, type Plugin } from 'vite';
import react from '@vitejs/plugin-react';

// CSP do bundle de produção (o app nativo carrega este HTML no WKWebView e o
// PWA o serve pelo preview). Fica só no build: o servidor de dev precisa de
// scripts inline do HMR/React Refresh.
// - script-src 'self': nenhum script inline nem eval; o Markdown do chat passa
//   por DOMPurify antes de renderizar (Markdown.tsx).
// - connect-src libera http/https/ws/wss porque o usuário informa o endereço
//   do gateway (https em produção; http://127.0.0.1 ou LAN em dev/testes).
// - frame-ancestors não entra em <meta> (o navegador ignora e loga aviso);
//   o app nativo já não é emoldurado em site algum.
const CSP = [
  "default-src 'self'",
  "script-src 'self'",
  "style-src 'self' 'unsafe-inline'",
  "img-src 'self' data: blob: https:",
  "font-src 'self' data:",
  "media-src 'self' blob:",
  "connect-src 'self' http: https: ws: wss:",
  "worker-src 'self' blob:",
  "manifest-src 'self'",
  "object-src 'none'",
  "base-uri 'self'",
  "form-action 'none'",
].join('; ');

function cspMeta(): Plugin {
  return {
    name: 'zerith-csp-meta',
    apply: 'build',
    transformIndexHtml(html) {
      return html.replace(
        '<meta charset="UTF-8" />',
        `<meta charset="UTF-8" />\n    <meta http-equiv="Content-Security-Policy" content="${CSP}" />`,
      );
    },
  };
}

// base './' mantém todos os assets relativos: o bundle funciona tanto no
// preview HTTP quanto dentro do bundle local carregado pelo WKWebView.
export default defineConfig({
  base: './',
  plugins: [react(), cspMeta()],
  server: {
    host: '127.0.0.1',
    port: 5173,
    strictPort: false,
    // The chat shares its command reader and vendor marks with the desktop.
    fs: { allow: ['../../..'] },
  },
  preview: {
    host: '127.0.0.1',
    port: 8795,
    strictPort: true,
  },
  build: {
    outDir: 'dist',
    assetsDir: 'assets',
    sourcemap: false,
    target: 'es2020',
    cssCodeSplit: false,
    chunkSizeWarningLimit: 1200,
  },
});
