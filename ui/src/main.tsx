import { createRoot } from 'react-dom/client';
import { App } from './App';
import './style.css';

// Browsers also show the keyboard focus on things a script focused after a click. Only keys should bring it out.
addEventListener('pointerdown', () => { document.documentElement.dataset.mouse = ''; }, true);
addEventListener('keydown', (e) => { if (!e.metaKey && !e.ctrlKey && !e.altKey) delete document.documentElement.dataset.mouse; }, true);

createRoot(document.getElementById('root')!).render(<App />);
