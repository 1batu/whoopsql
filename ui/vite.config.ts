import react from '@vitejs/plugin-react';
import { defineConfig } from 'vite';

export default defineConfig(({ mode }) => ({
  plugins: [react()],
  // The server replaces this placeholder with a fresh nonce on every page load.
  html: { cspNonce: '__CSP_NONCE__' },
  server: {
    host: '127.0.0.1',
    port: 5230,
    strictPort: true,
    proxy: mode === 'api' ? { '/api': { target: 'http://127.0.0.1:8306', changeOrigin: true } } : undefined,
  },
}));
