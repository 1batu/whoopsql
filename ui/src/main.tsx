import { createRoot } from 'react-dom/client';
import { App } from './App';
import { isNarrow } from './narrow';
import './style.css';

// Browsers also show the keyboard focus on things a script focused after a click. Only keys should bring it out.
addEventListener('pointerdown', () => { document.documentElement.dataset.mouse = ''; }, true);
addEventListener('keydown', (e) => { if (!e.metaKey && !e.ctrlKey && !e.altKey) delete document.documentElement.dataset.mouse; }, true);

// The keyboard of a phone makes the window shorter, and the field being typed in could end up behind its edge.
addEventListener('resize', () => { if (isNarrow()) document.querySelector(':is(input, textarea):focus')?.scrollIntoView({ block: 'center' }); });

createRoot(document.getElementById('root')!).render(<App />);
