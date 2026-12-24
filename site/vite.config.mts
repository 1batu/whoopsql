import { readFileSync } from 'node:fs';
import { fill } from './numbers.ts';

// Run with the tools of ui/, so the site needs no packages of its own:
// ../ui/node_modules/.bin/vite build
export default {
  // Relative addresses, because the site is published in a subfolder.
  base: './',
  build: { rolldownOptions: { input: ['index.html', 'demo/index.html'] } },
  preview: { host: '127.0.0.1', port: 8320, strictPort: true },
  plugins: [{
    name: 'words',
    transformIndexHtml: (html: string) => fill(html, 'en').replace('<!--logo-->', () => readFileSync(new URL('../ui/src/assets/whoopsql.svg', import.meta.url), 'utf8')),
    generateBundle() {
      this.emitFile({ type: 'asset', fileName: 'THIRD-PARTY.txt', source: readFileSync(new URL('../THIRD-PARTY.txt', import.meta.url)) });
    },
  }],
};
