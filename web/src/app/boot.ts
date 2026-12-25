// The contract with the /b/<id> page (boot.js of the website). Without that page (vite dev and preview) the viewer
// starts at once with the stored name or the default.

export interface BootCard {
  /** Where the build lives, for example `/web/<build>/`; icons and fonts sit under it. */
  base: string;
  build: string;
  /** Bytes of the core once unpacked; 0 when the page does not know. */
  size?: number;
  askGuestName: boolean;
  askName(fallback: string): Promise<string>;
  /** How much of MiRef itself is here (0 to 1). */
  progress?(done: number): void;
  hide(): void;
  fail(): void;
}

declare global {
  interface Window { mirefBoot?: BootCard }
}

export const DEFAULT_NAME = 'Guest';

export function bootCard(win: Window = window): BootCard | null {
  return win.mirefBoot ?? null;
}

/** Folder of the build's static files (icons, fonts). */
export function assetBase(card: BootCard | null): string {
  return card?.base || '/';
}
