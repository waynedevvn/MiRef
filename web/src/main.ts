// Entry of the web viewer. On the /b/<id> page boot.js loads this module when the board opens in the browser;
// under vite dev or preview it starts at once.
import './app/app.css';
import { startViewer } from './app/viewer';

void startViewer();
