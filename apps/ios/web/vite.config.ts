import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

// base './' mantém todos os assets relativos: o bundle funciona tanto no
// preview HTTP quanto dentro do bundle local carregado pelo WKWebView.
export default defineConfig({
  base: './',
  plugins: [react()],
  server: {
    host: '127.0.0.1',
    port: 5173,
    strictPort: false,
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
