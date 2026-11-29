// e2e entry: the real app entry (src/main.ts) plus one test handle. vite.config.ts swaps it in for the e2e build
// only, so the app itself has no test hook. Tests read the viewer through `window.__miref`.
import '../../src/app/app.css';
import { startViewer, type Viewer } from '../../src/app/viewer';

declare global {
  interface Window { __miref?: { viewer: Viewer | null; started: number } }
}

const started = performance.now();
void startViewer().then((viewer) => { window.__miref = { viewer, started }; });
